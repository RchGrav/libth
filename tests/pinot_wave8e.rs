//! Wave 8E regression & resource tests (`libth_gaps_and_opportunities.md`):
//! G5 overflow paste draining, G6 varint & streaming SGR parser, G7 wall-clock
//! idle beats, G19 held MP4 frames & distinct spatial search hits, G10 final PTY
//! drain on exit 7, G12 dirty-gen seal-coalesced spooling, Res #1 final-snapshot
//! assembly, Res #3 zero-clone live `CTRL_SEEK` w/ sub-ticks, and G16 resize bounds.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use th::pinot::archive::PinotArchive;
use th::pinot::attach::{StdinEvent, StdinSplitParser};
use th::pinot::block::BeatRecord;
use th::pinot::color::encode_indexed;
use th::pinot::export::write_mp4_frames;
use th::pinot::holder::{run_holder, HolderConfig, HolderCore, HolderReady, SpoolTracker};
use th::pinot::live_seek::seek_recorder_tick;
use th::pinot::logical::{LineRecord, StyleSpan};
use th::pinot::mouse::{MouseButton, MouseKind};
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::search_pinot::{cat_archive, search_archive};
use th::pinot::spool::SpoolDir;
use th::pinot::vt::PinotVt;
use th::pinot::web_server::render_live_player_html;
use th::pinot::wire::{caps, encode_handshake, DnEvent, WireFrame};
use th::pinot::{Codec, Tick};

#[test]
fn paste_65536_bytes_bracketed_drains_all_65548_bytes_over_partial_pollout() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    core.on_pty_output(b"\x1b[?2004h");

    let payload: Vec<u8> = (0..65_536).map(|i| b'a' + (i % 26) as u8).collect();
    let mut scroll_up = 0usize;
    let out = core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpPaste(payload.clone()));
    assert!(out.backpressure.is_some(), "expected backpressure warning above 64 KiB");
    assert_eq!(core.input_ring.total_pending(), 65_548);

    let mut received = Vec::with_capacity(65_548);
    let mut stalls = 0usize;
    while !core.input_ring.is_empty() {
        let wrote = core.input_ring.flush_with(|chunk| {
            let take = chunk.len().min(4096);
            received.extend_from_slice(&chunk[..take]);
            take as isize
        });
        assert!(wrote > 0);
        stalls += 1;
    }
    assert!(stalls >= 16);
    assert_eq!(received.len(), 65_548);
    assert!(received.starts_with(b"\x1b[200~"));
    assert!(received.ends_with(b"\x1b[201~"));
    assert_eq!(&received[6..65_542], payload.as_slice());
}

#[test]
fn web_server_inline_html_encodes_127_and_128_byte_up_text_varint() {
    let html = render_live_player_html("k", true);
    let marker = "const packed='";
    let start = html.find(marker).expect("missing packed bundle in unified HTML") + marker.len();
    let end = html[start..].find('\'').unwrap() + start;
    let packed = &html[start..end];
    let script = format!(
        "const fzstd=require('./web/fzstd.js');\n\
const vm=require('node:vm');\n\
const js=new TextDecoder().decode(fzstd.decompress(Uint8Array.from(atob('{packed}'),c=>c.charCodeAt(0))));\n\
const ctx={{TextDecoder,TextEncoder,Uint8Array,BigInt,DataView,ArrayBuffer,console,WebSocket:function(){{}}}};\n\
ctx.globalThis=ctx;ctx.window=ctx;\n\
vm.runInNewContext(js.split('// Unified live')[0],ctx);\n\
const a=ctx.thPinotWire.encodeUpText('x'.repeat(127)), b=ctx.thPinotWire.encodeUpText('y'.repeat(128));\n\
console.log(JSON.stringify({{a:[a[0],a[1],a.length], b:[b[0],b[1],b[2],b.length]}}));"
    );
    use std::io::Write;
    let mut child = std::process::Command::new("node")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("node required to verify bundled thPinotWire.encodeUpText");
    child.stdin.as_mut().unwrap().write_all(script.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let txt = String::from_utf8(out.stdout).unwrap();
    assert!(txt.contains("\"a\":[32,127,129]"), "127B varint mismatch: {txt}");
    assert!(txt.contains("\"b\":[32,128,1,131]"), "128B varint mismatch: {txt}");
}

#[test]
fn attach_stdin_split_parser_handles_split_sgr_combined_reports_and_text() {
    let mut p = StdinSplitParser::default();
    assert!(p.feed(b"\x1b[<0;11").is_empty());
    assert!(p.has_pending());
    let evs = p.feed(b";7M\x1b[<0;11;7mhello");
    assert!(!p.has_pending());
    assert_eq!(evs.len(), 3);
    match &evs[0] {
        StdinEvent::Mouse(m) => {
            assert_eq!(m.kind, MouseKind::Press);
            assert_eq!(m.button, MouseButton::Left);
            assert_eq!((m.col, m.row), (10, 6));
        }
        other => panic!("expected mouse press, got {other:?}"),
    }
    match &evs[1] {
        StdinEvent::Mouse(m) => assert_eq!(m.kind, MouseKind::Release),
        other => panic!("expected mouse release, got {other:?}"),
    }
    assert_eq!(evs[2], StdinEvent::Text(b"hello".to_vec()));

    // Non-SGR CSI passes through immediately without stalling.
    assert_eq!(p.feed(b"\x1b[A"), vec![StdinEvent::Text(b"\x1b[A".to_vec())]);
    // Bare ESC buffers until timeout flush.
    assert!(p.feed(b"\x1b").is_empty());
    assert_eq!(p.flush_pending(), Some(StdinEvent::Text(b"\x1b".to_vec())));
    // Ctrl-] detaches cleanly.
    assert_eq!(p.feed(b"ok\x1d"), vec![StdinEvent::Text(b"ok".to_vec()), StdinEvent::Detach]);
}

#[test]
fn wall_clock_elapsed_beats_preserve_60s_gap_and_mp4_holds_frames() {
    let mut core = HolderCore::new(6, 20, Codec::Stored, ());
    core.on_pty_output(b"tick0\r\n");
    let r0 = core.try_commit_beat_at(0).expect("beat 0");
    assert_eq!(r0.beat_in_block, 0);

    core.on_pty_output(b"tick960\r\n");
    let r1 = core.try_commit_beat_at(60_000_000_000).expect("beat 960");
    assert_eq!(core.beat_seq, 961);
    assert_eq!(r1.beat_in_block, 0); // 960 % 240

    let arch = core.rec.finish();
    assert_eq!(arch.total_beats, 961);
    let active_records: usize = arch.blocks.iter().map(|b| b.records.len()).sum();
    assert_eq!(active_records, 2, "must emit 0 empty filler records across 60s silence");

    struct FrameSink {
        frame_bytes: usize,
        buf: Vec<u8>,
        first: Option<Vec<u8>>,
        count: u64,
    }
    impl Write for FrameSink {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.buf.extend_from_slice(data);
            while self.buf.len() >= self.frame_bytes {
                let f: Vec<u8> = self.buf.drain(..self.frame_bytes).collect();
                if self.first.is_none() {
                    self.first = Some(f);
                }
                self.count += 1;
            }
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let (w, h) = th::pinot::raster::frame_pixel_size(6, 20);
    let mut sink = FrameSink { frame_bytes: (w * h * 3) as usize, buf: Vec::new(), first: None, count: 0 };
    let written = write_mp4_frames(&arch, &mut sink).unwrap();
    assert_eq!(written, 961);
    assert_eq!(sink.count, 961);
}

#[test]
fn search_pinot_reports_recurring_spatial_hits_at_distinct_beats() {
    let mut rec = PinotRecorder::new(6, 30, Codec::Stored);
    let mut vt = PinotVt::new(6, 30);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HALERT");
    rec.commit_beat(0).unwrap();
    // Held unchanged at beat 1 (forced via cursor move only) -> deduplicated.
    vt.feed(&mut rec, b"\x1b[2;1H");
    rec.commit_beat(1).unwrap();
    // Disappears at beat 2.
    vt.feed(&mut rec, b"\x1b[2J\x1b[1;1Hclear");
    vt.release_clear_hold(&mut rec);
    rec.commit_beat(2).unwrap();
    // Reappears at beat 5 -> MUST emit second distinct spatial hit at beat 5!
    vt.feed(&mut rec, b"\x1b[1;1HALERT");
    rec.commit_beat(5).unwrap();

    let hits = search_archive(&rec.finish(), "alert").unwrap();
    let beats: Vec<u64> = hits.iter().filter(|h| h.source == "spatial").map(|h| h.beat_or_row).collect();
    assert_eq!(beats, vec![0, 5]);
}

#[test]
fn holder_drains_final_pty_output_on_immediate_exit_7() {
    let base = std::env::temp_dir().join(format!("pinot_w8e_exit7_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let sock = base.join("h.sock");
    let spool = base.join("spool");
    let gate = base.join("go");
    let (tx, rx) = mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        command: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("while [ ! -f '{}' ]; do :; done; printf 'FINAL\\n'; exit 7", gate.display()),
        ],
        rows: 10,
        cols: 40,
        socket_path: Some(sock.clone()),
        spool_dir: Some(spool.clone()),
        ready_notify: Some(tx),
        codec: Codec::Stored,
        ..HolderConfig::default()
    };
    let handle = std::thread::spawn(move || run_holder(&cfg, ()));
    let _ready = rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let mut s = UnixStream::connect(&sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(&encode_handshake(caps::ROLE_CONTROL)).unwrap();
    let mut rx_buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut exit_code = None;
    let mut released = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while exit_code.is_none() && Instant::now() < deadline {
        match s.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                rx_buf.extend_from_slice(&tmp[..n]);
                while let Ok(Some((f, used))) = WireFrame::decode(&rx_buf) {
                    rx_buf.drain(..used);
                    if matches!(f, WireFrame::Welcome(_)) && !released {
                        std::fs::write(&gate, b"1").unwrap();
                        released = true;
                    }
                    if let WireFrame::Event(DnEvent::ChildExit(c)) = f {
                        exit_code = Some(c);
                    }
                }
            }
            Err(_) => break,
        }
    }
    let (code, rec) = handle.join().unwrap().unwrap();
    assert_eq!(code, 7);
    assert_eq!(exit_code, Some(7));
    let arch_txt = cat_archive(&PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap()).unwrap();
    assert!(arch_txt.contains("FINAL"), "finished archive missing FINAL: {arch_txt:?}");
    let sp = SpoolDir::open_or_create(&spool, 10, 40, Codec::Stored).unwrap();
    let sp_txt = cat_archive(&sp.assemble_archive().unwrap()).unwrap();
    assert!(sp_txt.contains("FINAL"), "spool archive missing FINAL: {sp_txt:?}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn dirty_gen_spool_captures_same_line_span_edits_and_skips_dup_final_snapshot() {
    let base = std::env::temp_dir().join(format!("pinot_w8e_gen_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let mut core = HolderCore::new(6, 40, Codec::Stored, ());
    let mut tr = SpoolTracker::open(&base, 6, 40, Codec::Stored).unwrap();

    core.rec.logical_append(LineRecord::plain("prompt> ", false));
    let g1 = core.rec.logical_generation();
    core.rec.commit_beat(0);
    assert_eq!(tr.sync(&core, true).len(), 1);

    // Same line count (1), span-only edit (no text length change).
    let mut styled = LineRecord::plain("prompt> ", false);
    styled.spans.push(StyleSpan {
        offset: 0,
        byte_len: 8,
        fg: encode_indexed(2),
        bg: 0,
        attrs: 1,
        ul_color: 0,
        link_id: 0,
    });
    core.rec.logical_patch(0, styled);
    assert_ne!(core.rec.logical_generation(), g1);
    assert_eq!(core.rec.logical.len(), 1);
    core.rec.commit_beat(1);
    assert_eq!(tr.sync(&core, true).len(), 1);

    // Unchanged final sync emits ZERO duplicate snapshots.
    assert!(tr.sync(&core, true).is_empty());

    let reopened = tr.dir.assemble_archive().unwrap();
    assert_eq!(reopened.logical.lines.len(), 1);
    assert_eq!(reopened.logical.lines[0].spans.len(), 1);
    assert_eq!(reopened.logical.lines[0].spans[0].attrs, 1);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn zero_clone_live_seek_matches_player_and_applies_subbeats() {
    let mut rec = PinotRecorder::new(6, 20, Codec::Stored);
    let mut vt = PinotVt::new(6, 20);
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[1;1HA");
    rec.commit_beat(0).unwrap();

    vt.feed(&mut rec, b"\x1b[1;1HB");
    assert!(rec.capture_subbeat().is_some());
    vt.feed(&mut rec, b"\x1b[1;1HC");
    assert!(rec.capture_subbeat().is_some());
    rec.commit_beat(1).unwrap();

    let cell_char = |sf: th::pinot::live_seek::LiveSeekFrame| -> String {
        let (r, _) = BeatRecord::decode(&sf.frame_bytes, 0).unwrap();
        let mut p = PinotPlayer::from_archive(PinotArchive::new(6, 20, Codec::Stored));
        p.apply_forward(&r).unwrap();
        let g = p.spatial.grid.get_cell(0, 0)[0];
        p.glyphs.resolve(g).to_owned()
    };

    assert_eq!(cell_char(seek_recorder_tick(&rec, Tick::new(0, 0)).unwrap()), "A");
    assert_eq!(cell_char(seek_recorder_tick(&rec, Tick::new(1, 0)).unwrap()), "C");
    assert_eq!(cell_char(seek_recorder_tick(&rec, Tick::new(1, 1)).unwrap()), "A");
    assert_eq!(cell_char(seek_recorder_tick(&rec, Tick::new(1, 7)).unwrap()), "B");
    assert_eq!(cell_char(seek_recorder_tick(&rec, Tick::new(1, 12)).unwrap()), "C");
}

#[test]
fn holder_rejects_oversized_resize_matching_vt_bounds() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    let mut scroll = 0usize;
    let bad1 = core.handle_client_frame(
        caps::ROLE_CONTROL,
        &mut scroll,
        WireFrame::CtrlResize { rows: 1025, cols: 80, xpx: 0, ypx: 0 },
    );
    assert!(bad1.resize.is_none());
    assert!(!core.beat_dirty);

    let bad2 = core.handle_client_frame(
        caps::ROLE_CONTROL,
        &mut scroll,
        WireFrame::CtrlResize { rows: 600, cols: 600, xpx: 0, ypx: 0 },
    );
    assert!(bad2.resize.is_none());
    assert!(!core.beat_dirty);

    let ok = core.handle_client_frame(
        caps::ROLE_CONTROL,
        &mut scroll,
        WireFrame::CtrlResize { rows: 512, cols: 512, xpx: 0, ypx: 0 },
    );
    assert_eq!(ok.resize, Some((512, 512, 0, 0)));
    assert!(core.beat_dirty);
}

#[test]
fn live_two_way_spatial_rotate_round_trips_inputs_and_ctrl_seek() {
    use th::pinot::block::BeatOp;
    use th::pinot::mouse::MouseEvent;
    let mut core = HolderCore::new(14, 60, Codec::Stored, ());
    // Touch the bottom row before exercising full-height SpatialRotate (0xf4).
    core.on_pty_output(b"\r\x1b[J\x1b[14;1Hfooter\x1b[Hrow-00 alpha beta gamma delta epsilon\r\nrow-01 alpha beta gamma delta epsilon");
    core.vt.release_clear_hold(&mut core.rec);
    let r0 = core.try_commit_beat_at(0).expect("beat 0");
    assert_eq!(core.rec.spatial_curr.h_spatial, 14);
    let mut saw_rotate = false;
    for i in 2..20u64 {
        let mut s = String::new();
        for k in 0..1 {
            let line: String = (0..45).map(|c| (b'a' + (((i as usize + k) * 7 + c * 3) % 26) as u8) as char).collect();
            s.push_str(&format!("\r\n{i:02} {line}"));
        }
        core.on_pty_output(s.as_bytes());
        if let Some(rec) = core.try_commit_beat_at(i * 62_500_000) {
            if rec.ops.iter().any(|o| matches!(o, BeatOp::SpatialRotate { .. })) {
                saw_rotate = true;
            }
        }
    }
    assert!(saw_rotate, "expected live DN_FRAME BeatOp::SpatialRotate (0xf4) on inline top=0 scroll");

    // Two-way DSR/CPR query produces local reply without waiting for child PTY.
    let _ = core.on_pty_output(b"\x1b[6n");
    assert!(!core.input_ring.is_empty(), "DSR/CPR must reply locally into input_ring during SpatialRotate session");

    // Two-way UP_TEXT + UP_MOUSE flow into input ring with ?1000h/?1006h active.
    core.on_pty_output(b"\x1b[?1000h\x1b[?1006h");
    let mut scroll_up = 0usize;
    core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpText(b"ok".to_vec()));
    let ev = MouseEvent { kind: MouseKind::Press, button: MouseButton::Left, mods: 0, col: 5, row: 3, subcell_q4: 0x88 };
    core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpMouse(ev));
    assert!(core.input_ring.total_pending() > 2, "expected UP_TEXT + SGR mouse queued");

    // Live zero-clone CTRL_SEEK across rotated beats decodes cleanly and matches live resume.
    let arch = PinotArchive::decode(&core.rec.finish().encode().unwrap()).unwrap();
    let mut np = PinotPlayer::from_archive(arch);
    for b in [15u64, 19u64] {
        let seek = seek_recorder_tick(&core.rec, Tick::from_beat(b)).expect("live seek across SpatialRotate");
        let (decoded, _) = BeatRecord::decode(&seek.frame_bytes, 0).expect("decode seek keyframe");
        assert!(decoded.is_keyframe());
        let mut lp = PinotPlayer::from_archive(PinotArchive::new(14, 60, Codec::Stored));
        lp.apply_forward(&decoded).unwrap();
        np.seek_beat(b).unwrap();
        assert_eq!(lp.spatial.grid, np.spatial.grid, "live_seek != PinotPlayer on rotated beat {b}");
    }
    let _ = r0;
}

#[test]
fn live_seek_leading_silence_and_multi_picture_sub63() {
    let mut rec = PinotRecorder::new(4, 16, Codec::Stored);
    let mut vt = PinotVt::new(4, 16);
    vt.feed(&mut rec, b"\x1b[?1049hZ");
    rec.commit_beat(241).unwrap();
    // Exact astra repro: leading silence beat 0 must return blank keyframe, not Err(Corrupt).
    let sf0 = seek_recorder_tick(&rec, Tick::from_beat(0)).expect("leading silence seek");
    let (r0, _) = BeatRecord::decode(&sf0.frame_bytes, 0).unwrap();
    assert!(r0.is_keyframe());
    assert_eq!(r0.keyframe.as_ref().unwrap().logical_line_head, 0);

    // Three ED2+home redraws A, B, C in one chunk at beat 242 -> sub 1=A, 32=B, 63=C, 0=C.
    vt.feed(&mut rec, b"\x1b[2J\x1b[HA\x1b[2J\x1b[HB\x1b[2J\x1b[HC");
    vt.on_beat_boundary(&mut rec);
    rec.commit_beat(242).unwrap();
    let ch = |sub: u8| -> String {
        let sf = seek_recorder_tick(&rec, Tick::new(242, sub)).unwrap();
        let (r, _) = BeatRecord::decode(&sf.frame_bytes, 0).unwrap();
        let mut p = PinotPlayer::from_archive(PinotArchive::new(4, 16, Codec::Stored));
        p.apply_forward(&r).unwrap();
        p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]).to_owned()
    };
    assert_eq!(ch(1), "A");
    assert_eq!(ch(8), "B");
    assert_eq!(ch(15), "C");
    assert_eq!(ch(0), "C");
}
