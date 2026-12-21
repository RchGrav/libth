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
    for (bytes, deadline) in [(CLEAR, 2), (SYNC, 16)] {
        let mut w = RawBeatWriter::new(4, 16);
        w.write_vt_out(0, START);
        w.write_beat();
        w.write_vt_out(0, bytes);
        for _ in 0..deadline {
            w.write_beat();
        }
        let (archive, last) = replay(w);
        assert_eq!(last, deadline);
        let mut p = PinotPlayer::from_archive(archive);
        for beat in 1..deadline {
            assert!(p.beat_pictures(beat).unwrap().is_empty());
        }
        p.seek_beat(deadline - 1).unwrap();
        assert_eq!(
            p.glyphs.resolve(p.spatial_grid().get_cell(0, 0)[L_GLYPH]),
            "Z"
        );
        p.seek_beat(deadline).unwrap();
        let g = p.spatial_grid().get_cell(0, 0)[L_GLYPH];
        if bytes == CLEAR {
            assert_eq!(g, 0);
        } else {
            assert_eq!(p.glyphs.resolve(g), "A");
        }
    }
}

#[cfg(unix)]
#[test]
fn holder_rearms_until_deadline_without_more_pty_output() {
    use th::pinot::holder::HolderCore;
    for (bytes, deadline) in [(CLEAR, 2), (SYNC, 16)] {
        let mut core = HolderCore::new(4, 16, Codec::Stored, ());
        core.on_pty_output(START);
        core.try_commit_beat().unwrap();
        core.on_pty_output(bytes);
        for beat in 1..deadline {
            assert!(core.try_commit_beat().is_none());
            assert!(core.beat_dirty && core.vt.hold_active());
            assert_eq!(core.beat_seq, beat + 1);
        }
        assert_eq!(
            core.try_commit_beat().unwrap().beat_in_block,
            u16::try_from(deadline).unwrap()
        );
        assert!(!core.beat_dirty && !core.vt.hold_active());
    }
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
fn holder_loop_arms_sync_watchdog_after_idle_with_quiet_client() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use th::pinot::block::BeatRecord;
    use th::pinot::holder::{run_holder, HolderConfig, HolderReady};
    use th::pinot::wire::{caps, encode_handshake, WireFrame};

    let sock = std::env::temp_dir().join(format!("pinot_wd_{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let (tx, rx) = mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        rows: 6,
        cols: 32,
        codec: Codec::Stored,
        socket_path: Some(sock.clone()),
        command: vec!["/bin/sh".into(), "-c".into(), r"sleep 0.25; printf '\033[?2026hWATCHDOG_OK'; sleep 1.6".into()],
        ready_notify: Some(tx),
        ..HolderConfig::default()
    };
    let h = std::thread::spawn(move || run_holder(&cfg, ()));
    let _ready = rx.recv_timeout(Duration::from_secs(3)).expect("holder ready");

    let mut st = UnixStream::connect(&sock).expect("connect");
    st.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    st.write_all(&encode_handshake(caps::ROLE_CONTROL)).unwrap();

    let t0 = Instant::now();
    let mut raw = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut got_watchdog_frame_before_exit = false;
    while t0.elapsed() < Duration::from_millis(1600) {
        match st.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&tmp[..n]);
                while let Ok(Some((frame, used))) = WireFrame::decode(&raw) {
                    raw.drain(..used);
                    if let WireFrame::Frame(fb) = frame {
                        if let Ok((rec, _)) = BeatRecord::decode(&fb, 0) {
                            if !rec.ops.is_empty() && t0.elapsed() >= Duration::from_millis(850) {
                                got_watchdog_frame_before_exit = true;
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
        if got_watchdog_frame_before_exit { break; }
    }
    drop(st);
    let _ = h.join();
    let _ = std::fs::remove_file(&sock);
    assert!(got_watchdog_frame_before_exit, "unclosed ?2026h with quiet client must fire 16-beat watchdog before child exit");
}
