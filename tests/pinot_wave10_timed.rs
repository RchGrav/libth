//! Wave 10 Slice 10A tests: `DN_TIMED_FRAME` (`0x08`), `WANT_TIMED_FRAMES`,
//! `HolderCore` timed helpers, `WebServer` WS isolation/resync/detached-live,
//! and shared `write_live_player_section`.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use th::pinot::block::BeatRecord;
use th::pinot::holder::{run_holder, HolderConfig, HolderCore, HolderReady};
use th::pinot::layers::{spatial_flags, SpatialState};
use th::pinot::logical::LogicalArena;
use th::pinot::player::PinotPlayer;
use th::pinot::web_http::{ws_decode_frame, WebKeys};
use th::pinot::web_server::{render_live_player_html, write_live_player_section};
use th::pinot::wire::{caps, tag, TimedFrameKind, WireFrame};
use th::pinot::wire_frag::{WireReassembler, FRAG_HEADER_LEN};
use th::pinot::{Codec, Tick, MAX_WIRE_PAYLOAD};

fn ws_client_mask_binary(pkt: &[u8]) -> Vec<u8> {
    let mask = [0x11u8, 0x22, 0x33, 0x44];
    let mut out = Vec::with_capacity(14 + pkt.len());
    out.push(0x82);
    if pkt.len() <= 125 {
        out.push(0x80 | pkt.len() as u8);
    } else {
        out.push(0x80 | 126);
        out.extend_from_slice(&(pkt.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, b) in pkt.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

fn read_next_wire_frames(ws: &mut TcpStream, raw: &mut Vec<u8>, reasm: &mut WireReassembler) -> Vec<WireFrame> {
    let mut buf = [0u8; 8192];
    let n = ws.read(&mut buf).expect("ws read");
    assert!(n > 0, "unexpected ws EOF");
    raw.extend_from_slice(&buf[..n]);
    let mut out = Vec::new();
    while let Some((op, payload, used)) = ws_decode_frame(raw) {
        raw.drain(..used);
        if op == 0x2 {
            let mut rx = payload;
            while let Some(wf) = reasm.decode_next(&mut rx).expect("wire decode") {
                out.push(wf);
            }
        }
    }
    out
}

#[test]
fn timed_frame_round_trip_and_large_dn_frag_reassembly() {
    for kind in [TimedFrameKind::Live, TimedFrameKind::SeekPreview, TimedFrameKind::LiveResync] {
        let tf = WireFrame::TimedFrame {
            kind,
            abs_tick: Tick::new(42, 63).0,
            snapshot_gen: 7,
            dict_bytes: vec![1, 2, 3],
            frame_bytes: vec![9, 8, 7, 6],
        };
        assert!(!tf.requires_control());
        let enc = tf.encode();
        assert_eq!(enc[0], tag::DN_TIMED_FRAME);
        let (dec, used) = WireFrame::decode(&enc).unwrap().unwrap();
        assert_eq!(used, enc.len());
        assert_eq!(dec, tf);
    }

    // Fragment a >1 MiB TimedFrame via DN_FRAG and reassemble transparently.
    let dim = 512u16;
    let mut spatial = SpatialState::new(dim, dim);
    spatial.resize_spatial(dim, dim, dim, spatial_flags::ALT_SCREEN);
    for (i, cell) in spatial.grid.data.iter_mut().enumerate() {
        for (l, b) in cell.iter_mut().enumerate() {
            let v = ((i.wrapping_mul(17) ^ (l * 41)) & 0xff) as u32;
            *b = if v == 0 { 1 } else { v };
        }
    }
    let kf = HolderCore::<()>::build_frame_keyframe_bytes(
        &spatial,
        &th::pinot::glyphs::GlyphTable::new(),
        &LogicalArena::default(),
        0,
        0,
        0,
    );
    assert!(kf.len() > MAX_WIRE_PAYLOAD);
    let big = WireFrame::TimedFrame {
        kind: TimedFrameKind::LiveResync,
        abs_tick: Tick::from_beat(10).0,
        snapshot_gen: 3,
        dict_bytes: vec![0, 0],
        frame_bytes: kf.clone(),
    };
    let mut tid = 1u32;
    let pkts = big.encode_packets(&mut tid);
    assert!(pkts.len() >= 2);
    for p in &pkts {
        assert!(p.len() <= MAX_WIRE_PAYLOAD + FRAG_HEADER_LEN + 16);
    }
    let mut rx = Vec::new();
    for p in pkts {
        rx.extend_from_slice(&p);
    }
    let mut reasm = WireReassembler::new();
    let got = reasm.decode_next(&mut rx).unwrap().unwrap();
    assert_eq!(got, big);
}

#[test]
fn holder_core_timed_helpers_and_snapshot_gen() {
    let mut core = HolderCore::new(6, 20, Codec::Stored, ());
    assert_eq!(core.snapshot_gen, 1);
    assert_eq!(core.current_abs_tick(), 0);

    core.on_pty_output(b"\x1b[?1049h\x1b[1;1HA");
    let r0 = core.try_commit_beat_at(0).unwrap();
    let gen0 = core.snapshot_gen;
    assert!(gen0 >= 2, "keyframe epoch bump increments snapshot_gen");
    let mut r0_bytes = Vec::new();
    r0.encode(&mut r0_bytes);
    let live = core.timed_live_frame(0, r0_bytes.clone());
    assert!(matches!(
        live,
        WireFrame::TimedFrame { kind: TimedFrameKind::Live, abs_tick: 0, snapshot_gen, .. }
            if snapshot_gen == gen0
    ));

    core.on_pty_output(b"\x1b[2J\x1b[HB\x1b[2J\x1b[HC");
    core.vt.on_beat_boundary(&mut core.rec);
    core.try_commit_beat_at(62_500_000).unwrap();
    assert_eq!(core.current_abs_tick(), Tick::from_beat(1).0);

    let read_cell = |wf: WireFrame| -> String {
        let WireFrame::TimedFrame { frame_bytes, .. } = wf else { panic!("expected TimedFrame") };
        let (rec, _) = BeatRecord::decode(&frame_bytes, 0).unwrap();
        let mut p = PinotPlayer::from_archive(th::pinot::archive::PinotArchive::new(6, 20, Codec::Stored));
        p.apply_forward(&rec).unwrap();
        p.glyphs.resolve(p.spatial.grid.get_cell(0, 0)[0]).to_owned()
    };
    assert_eq!(read_cell(core.timed_seek_frame(Tick::new(1, 0).0).unwrap()), "C");
    assert_eq!(read_cell(core.timed_seek_frame(Tick::new(1, 1).0).unwrap()), "B");
    assert_eq!(read_cell(core.timed_seek_frame(Tick::new(1, 63).0).unwrap()), "C");

    let mut scroll = 0usize;
    let gen_before_resize = core.snapshot_gen;
    core.handle_client_frame(
        caps::ROLE_CONTROL,
        &mut scroll,
        WireFrame::CtrlResize { rows: 8, cols: 24, xpx: 0, ypx: 0 },
    );
    assert_eq!(core.snapshot_gen, gen_before_resize + 1);
    let resync = core.timed_resync_frame(TimedFrameKind::LiveResync);
    assert!(matches!(
        resync,
        WireFrame::TimedFrame { kind: TimedFrameKind::LiveResync, snapshot_gen, .. }
            if snapshot_gen == gen_before_resize + 1
    ));
}

#[test]
fn web_server_ws_bootstraps_timed_resync_ignores_spool_and_streams_while_detached() {
    let spool = std::env::temp_dir().join(format!("pinot_w10_ws_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&spool);
    let (tx, rx) = mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        command: vec![
            "/bin/sh".into(),
            "-c".into(),
            "printf 'BEAT0\\r\\n'; cat".into(),
        ],
        rows: 10,
        cols: 40,
        spool_dir: Some(spool.clone()),
        web_bind: Some("127.0.0.1:0".into()),
        ready_notify: Some(tx),
        codec: Codec::Stored,
        ..HolderConfig::default()
    };
    let handle = std::thread::spawn(move || run_holder(&cfg, ()));
    let ready = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let addr = ready.web_addr.unwrap();
    let keys = ready.web_keys.unwrap();

    // HTTP page serves unified player markup.
    let mut http = TcpStream::connect(addr).unwrap();
    write!(http, "GET /?key={} HTTP/1.1\r\nHost: localhost\r\n\r\n", keys.control_key).unwrap();
    let mut page = String::new();
    http.read_to_string(&mut page).unwrap();
    assert!(page.starts_with("HTTP/1.1 200"));
    assert!(page.contains("<section data-th-recording"));
    assert!(page.contains("\"format\":\"pinot002\""));
    assert!(page.contains("\"live\":true"));

    // WS upgrade must bootstrap [Welcome, TimedFrame(LiveResync)] with zero SpoolChunk.
    let mut ws = TcpStream::connect(addr).unwrap();
    ws.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write!(
        ws,
        "GET /ws?key={} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        keys.control_key
    ).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let n = ws.read(&mut buf).unwrap();
    let hdr_end = buf[..n].windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(String::from_utf8_lossy(&buf[..hdr_end]).contains("101 Switching Protocols"));
    raw.extend_from_slice(&buf[hdr_end..n]);

    let mut reasm = WireReassembler::new();
    let mut initial = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while initial.len() < 2 && Instant::now() < deadline {
        while let Some((op, payload, used)) = ws_decode_frame(&raw) {
            raw.drain(..used);
            if op == 0x2 {
                let mut rx_p = payload;
                while let Some(wf) = reasm.decode_next(&mut rx_p).unwrap() {
                    initial.push(wf);
                }
            }
        }
        if initial.len() < 2 {
            initial.extend(read_next_wire_frames(&mut ws, &mut raw, &mut reasm));
        }
    }
    assert!(matches!(initial[0], WireFrame::Welcome(_)));
    let resync_idx = initial
        .iter()
        .position(|f| matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::LiveResync, .. }))
        .expect("WS bootstrap must include LiveResync");
    assert!(resync_idx >= 1);
    assert!(initial[1..resync_idx].iter().all(|f| matches!(f, WireFrame::History(_))));
    assert!(initial.iter().all(|f| !matches!(f, WireFrame::SpoolChunk { .. })));

    // Browser-sent spool tags (0x06, 0x47, 0x48) must be ignored (no tombstone reap!).
    let bad_spool = WireFrame::SpoolChunk { offset: 0, kind: 1, data: b"x".to_vec() }.encode();
    let bad_ack = WireFrame::CtrlSpoolAck(999).encode();
    let bad_reap = WireFrame::CtrlTombstoneReap(1).encode();
    ws.write_all(&ws_client_mask_binary(&bad_spool)).unwrap();
    ws.write_all(&ws_client_mask_binary(&bad_ack)).unwrap();
    ws.write_all(&ws_client_mask_binary(&bad_reap)).unwrap();

    // Seek detaches and returns TimedFrame(SeekPreview).
    ws.write_all(&ws_client_mask_binary(&WireFrame::CtrlSeek(0).encode())).unwrap();
    let mut saw_preview = false;
    let d1 = Instant::now() + Duration::from_secs(3);
    while !saw_preview && Instant::now() < d1 {
        for f in read_next_wire_frames(&mut ws, &mut raw, &mut reasm) {
            if matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::SeekPreview, .. }) {
                saw_preview = true;
            }
        }
    }
    assert!(saw_preview, "expected TimedFrame(SeekPreview)");

    // Live PTY output while detached MUST still emit TimedFrame(Live) to WS client.
    ws.write_all(&ws_client_mask_binary(&WireFrame::UpText(b"DETACHED_LIVE\r\n".to_vec()).encode())).unwrap();
    let mut saw_live_while_detached = false;
    let d2 = Instant::now() + Duration::from_secs(3);
    while !saw_live_while_detached && Instant::now() < d2 {
        for f in read_next_wire_frames(&mut ws, &mut raw, &mut reasm) {
            if matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::Live, .. }) {
                saw_live_while_detached = true;
            }
        }
    }
    assert!(saw_live_while_detached, "expected TimedFrame(Live) while detached");

    // CtrlLive returns TimedFrame(LiveResync).
    ws.write_all(&ws_client_mask_binary(&WireFrame::CtrlLive.encode())).unwrap();
    let mut saw_resync = false;
    let d3 = Instant::now() + Duration::from_secs(3);
    while !saw_resync && Instant::now() < d3 {
        for f in read_next_wire_frames(&mut ws, &mut raw, &mut reasm) {
            if matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::LiveResync, .. }) {
                saw_resync = true;
            }
        }
    }
    assert!(saw_resync, "expected TimedFrame(LiveResync)");

    // Cleanly terminate child.
    ws.write_all(&ws_client_mask_binary(&WireFrame::CtrlSignal(15).encode())).unwrap();
    let _ = handle.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&spool);
    let _ = (WebKeys::generate(), render_live_player_html("k", false));
    let mut sec = Vec::new();
    write_live_player_section(&mut sec, "/ws?key=k", false, false, false).unwrap();
    assert!(String::from_utf8(sec).unwrap().contains("\"resizeOwner\":false"));
}

#[test]
fn fragmented_up_paste_over_1mib_and_atomic_queue_limit() {
    use th::pinot::pty_ring::{PtyInputRing, PTY_INPUT_OVERFLOW_CAP, PTY_INPUT_RING_CAP};
    use th::pinot::wire_frag::MAX_PASTE_BYTES;

    let n = MAX_WIRE_PAYLOAD + 1;
    let frame = WireFrame::UpPaste(vec![b'a'; n]);
    let mut tid = 7u32;
    let pkts = frame.encode_packets(&mut tid);
    assert_eq!(pkts.len(), 2);
    for p in &pkts {
        assert_eq!(p[0], tag::DN_FRAG);
        let (tag_b, total) = WireFrame::peek_packet_header(p).unwrap().unwrap();
        assert_eq!(tag_b, tag::DN_FRAG);
        assert_eq!(total, p.len());
    }
    let mut rx = Vec::new();
    for p in pkts {
        rx.extend_from_slice(&p);
    }
    let mut reasm = WireReassembler::new();
    let got = reasm.decode_next(&mut rx).unwrap().unwrap();
    assert_eq!(got, frame);

    // Oversized UP_PASTE > MAX_PASTE_BYTES is rejected cleanly.
    let too_big = WireFrame::UpPaste(vec![b'x'; MAX_PASTE_BYTES + 1]);
    let mut rx_big = Vec::new();
    for p in too_big.encode_packets(&mut tid) {
        rx_big.extend_from_slice(&p);
    }
    let mut reasm_big = WireReassembler::new();
    assert!(reasm_big.decode_next(&mut rx_big).is_err());

    // Atomic enqueue_all_or_none never truncates ?2004h closing bracket at queue cliff.
    let mut ring = PtyInputRing::default();
    let fill = vec![b'Z'; PTY_INPUT_RING_CAP + PTY_INPUT_OVERFLOW_CAP - 10];
    let (ok_fill, _) = ring.enqueue_all_or_none(&fill);
    assert!(ok_fill);
    let (ok_paste, warn) = ring.enqueue_all_or_none(b"\x1b[200~hello\x1b[201~");
    assert!(!ok_paste);
    assert!(warn.is_some());
    assert_eq!(ring.total_pending(), fill.len(), "partial paste must not be queued");

    // HolderCore routes 1,048,577 B ?2004h paste into exact 1,048,589 B with brackets intact.
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    core.on_pty_output(b"\x1b[?2004h");
    let res = core.handle_client_frame(caps::ROLE_CONTROL, &mut 0, frame);
    assert!(res.backpressure.is_some());
    let mut out = Vec::new();
    core.input_ring.flush_with(|chunk| {
        out.extend_from_slice(chunk);
        chunk.len() as isize
    });
    assert_eq!(out.len(), n + 12);
    assert!(out.starts_with(b"\x1b[200~"));
    assert!(out.ends_with(b"\x1b[201~"));
}
