use th::pinot::archive::PinotArchive;
use th::pinot::layers::L_GLYPH;
use th::pinot::player::PinotPlayer;
use th::pinot::raw_beat::{RawBeatStream, RawBeatWriter};
use th::pinot::{Codec, Speed, Tick};

const START: &[u8] = b"\x1b[?1049hZ";
const CLEAR: &[u8] = b"\x1b[2J";
const SYNC: &[u8] = b"\x1b[?2026h\x1b[2J\x1b[HA";

fn replay(mut writer: RawBeatWriter) -> (PinotArchive, u64) {
    writer.write_end(0);
    RawBeatStream::decode(&writer.into_bytes())
        .unwrap()
        .replay_into_pinot(Codec::Stored)
}

#[test]
fn raw_holds_advance_time_without_publishing() {
    // 2-beat clear-coalescing deadline stays intact.
    let mut w = RawBeatWriter::new(4, 16);
    w.write_vt_out(0, START);
    w.write_beat();
    w.write_vt_out(0, CLEAR);
    for _ in 0..2 {
        w.write_beat();
    }
    let (archive, last) = replay(w);
    assert_eq!(last, 2);
    let mut p = PinotPlayer::from_archive(archive);
    assert!(p.beat_pictures(1).unwrap().is_empty());
    p.seek_beat(1).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]), "Z");
    p.seek_beat(2).unwrap();
    assert_eq!(p.spatial_grid().get_cell(0, 0)[L_GLYPH], 0);

    // Unclosed DEC Mode 2026 stays held across 24 beats until EOF (beat 25).
    let mut w = RawBeatWriter::new(4, 16);
    w.write_vt_out(0, START);
    w.write_beat();
    w.write_vt_out(0, SYNC);
    for _ in 0..24 {
        w.write_beat();
    }
    let (archive, last) = replay(w);
    assert_eq!(last, 25);
    let mut p = PinotPlayer::from_archive(archive);
    for beat in 1..25 {
        assert!(p.beat_pictures(beat).unwrap().is_empty());
    }
    p.seek_beat(24).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]), "Z");
    p.seek_beat(25).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]), "A");

    // Open DEC Mode 2026 stays held across 20 beats and publishes immediately on ?2026l.
    let mut w = RawBeatWriter::new(4, 16);
    w.write_vt_out(0, START);
    w.write_beat();
    w.write_vt_out(0, SYNC);
    for _ in 0..19 {
        w.write_beat();
    }
    w.write_vt_out(0, b"\x1b[?2026l");
    w.write_beat();
    let (archive, last) = replay(w);
    assert_eq!(last, 20);
    let mut p = PinotPlayer::from_archive(archive);
    for beat in 1..20 {
        assert!(p.beat_pictures(beat).unwrap().is_empty());
    }
    p.seek_beat(19).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]), "Z");
    p.seek_beat(20).unwrap();
    assert_eq!(p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]), "A");
}

#[cfg(unix)]
#[test]
fn holder_rearms_until_deadline_without_more_pty_output() {
    use th::pinot::holder::HolderCore;
    // CLEAR keeps its 2-beat timer deadline.
    let mut core = HolderCore::new(4, 16, Codec::Stored, ());
    core.on_pty_output(START);
    core.try_commit_beat().unwrap();
    core.on_pty_output(CLEAR);
    assert!(core.needs_beat_timer());
    assert!(core.try_commit_beat().is_none());
    assert!(core.beat_dirty && core.vt.hold_active());
    assert_eq!(core.beat_seq, 2);
    assert_eq!(core.try_commit_beat().unwrap().beat_in_block, 2);
    assert!(!core.beat_dirty && !core.vt.hold_active());

    // Open ?2026h disarms the beat timer and waits for ?2026l instead of expiring.
    let mut core = HolderCore::new(4, 16, Codec::Stored, ());
    core.on_pty_output(START);
    core.try_commit_beat().unwrap();
    core.on_pty_output(SYNC);
    assert!(!core.needs_beat_timer());
    for _ in 0..24 {
        assert!(core.try_commit_beat().is_none());
        assert!(core.beat_dirty && core.vt.sync_held());
        assert!(!core.needs_beat_timer());
    }
    core.on_pty_output(b"\x1b[?2026l");
    assert!(core.needs_beat_timer());
    assert!(core.try_commit_beat().is_some());
    assert!(!core.beat_dirty && !core.vt.hold_active());
}

#[test]
fn native_and_browser_replay_two_barriers_and_return_to_a() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut w = RawBeatWriter::new(4, 16);
    w.write_vt_out(0, START);
    w.write_beat();
    w.write_vt_out(0, b"\x1b[2J\x1b[HA");
    w.write_resize(1, 5, 20);
    w.write_vt_out(2, b"\x1b[2J\x1b[HB");
    w.write_resize(3, 6, 24);
    w.write_vt_out(4, b"\x1b[HC");
    w.write_beat();
    w.write_vt_out(0, b"\x1b[2J\x1b[HA\x1b[2J\x1b[HB\x1b[2J\x1b[HA");
    w.write_beat();
    let bytes = replay(w).0.encode().unwrap();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    p.speed = Speed::from_shift(-7).unwrap();
    let mut expected = String::new();
    for (beat, frames) in [
        (1, [(4, 16, "A"), (5, 20, "B"), (6, 24, "C")]),
        (2, [(6, 24, "A"), (6, 24, "B"), (6, 24, "A")]),
    ] {
        let pictures = p.beat_pictures(beat).unwrap();
        assert_eq!(pictures.len(), 3);
        for ((picture, sub), (r, c, ch)) in pictures.iter().zip([0, 32, 63]).zip(frames) {
            p.step_to(Tick::new(beat, sub)).unwrap();
            for grid in [picture, p.spatial_grid()] {
                assert_eq!(
                    (
                        grid.rows,
                        grid.cols,
                        p.glyphs.resolve(grid.get_cell(0, 0)[L_GLYPH])
                    ),
                    (r, c, ch)
                );
            }
            expected.push_str(&format!("{r}x{c} {ch}\n"));
        }
    }
    let mut child = Command::new("node")
        .args([
            "-e",
            r#"
        const Reader = require('./web/pinot_reader.js')(require('./web/fzstd.js').decompress);
        const p = new Reader(require('fs').readFileSync(0));
        for (const beat of [1,2]) for (const sub of [0,32,63]) {
            p.show((beat * 64 + sub) / 1024);
            console.log(p.grid.rows + 'x' + p.grid.cols, p.glyphs[p.f.s[0][0][0]]);
        }
    "#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

#[cfg(unix)]
#[test]
fn holder_loop_holds_open_sync_until_close_event_or_eof() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use th::pinot::block::BeatRecord;
    use th::pinot::holder::{run_holder, HolderConfig, HolderReady};
    use th::pinot::wire::{caps, encode_handshake, WireFrame};

    let sock = std::env::temp_dir().join(format!("pinot_sync_ev_{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let (tx, rx) = mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        rows: 6,
        cols: 32,
        codec: Codec::Stored,
        socket_path: Some(sock.clone()),
        command: vec!["/bin/sh".into(), "-c".into(), r"sleep 0.05; printf '\033[?2026hHELD_PART'; sleep 0.6; printf '\033[?2026l'; sleep 0.2".into()],
        ready_notify: Some(tx),
        ..HolderConfig::default()
    };
    let h = std::thread::spawn(move || run_holder(&cfg, ()));
    let _ready = rx.recv_timeout(Duration::from_secs(3)).expect("holder ready");

    let mut st = UnixStream::connect(&sock).expect("connect");
    st.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    st.write_all(&encode_handshake(caps::ROLE_CONTROL)).unwrap();

    let t0 = Instant::now();
    let mut raw = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut early_frame = false;
    let mut got_close_frame = false;
    while t0.elapsed() < Duration::from_millis(1500) {
        match st.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&tmp[..n]);
                while let Ok(Some((frame, used))) = WireFrame::decode(&raw) {
                    raw.drain(..used);
                    if let WireFrame::Frame(fb) = frame {
                        if let Ok((rec, _)) = BeatRecord::decode(&fb, 0) {
                            if !rec.ops.is_empty() {
                                if t0.elapsed() < Duration::from_millis(550) {
                                    early_frame = true;
                                } else {
                                    got_close_frame = true;
                                }
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
        if got_close_frame { break; }
    }
    drop(st);
    let _ = h.join();
    let _ = std::fs::remove_file(&sock);
    assert!(!early_frame, "open ?2026h must stay held across > 20 beats without premature emission");
    assert!(got_close_frame, "closing ?2026l must flush the complete held frame");
}
