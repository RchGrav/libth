//! Integration tests for persistent `PNK1`/`PNSB` `SpoolDir`, `0x06`/`0x47`/`0x48`
//! wire frames, direct `--stdio` `PNSTRM01` cord, out-of-band kill/tombstone reap,
//! and synchronized Unix attach without socket-unlink races.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use th::pinot::archive::PinotArchive;
use th::pinot::block::BeatRecord;
use th::pinot::holder::{run_holder, HolderConfig, HolderReady};
use th::pinot::player::PinotPlayer;
use th::pinot::recorder::PinotRecorder;
use th::pinot::search_pinot::{cat_archive, dump_screen_text};
use th::pinot::spool::{SpoolDir, SpoolKind};
use th::pinot::vt::PinotVt;
use th::pinot::wire::{caps, decode_handshake, encode_handshake, DnEvent, WireFrame};
use th::pinot::Codec;

#[test]
fn spool_wire_frames_round_trip() {
    let chunk = WireFrame::SpoolChunk {
        offset: 42,
        kind: SpoolKind::BlockPnk1 as u8,
        data: vec![1, 2, 3, 4],
    };
    let enc = chunk.encode();
    let (dec, used) = WireFrame::decode(&enc).unwrap().unwrap();
    assert_eq!(used, enc.len());
    assert_eq!(dec, chunk);

    let ack = WireFrame::CtrlSpoolAck(99);
    let enc = ack.encode();
    let (dec, used) = WireFrame::decode(&enc).unwrap().unwrap();
    assert_eq!(used, enc.len());
    assert_eq!(dec, ack);
    assert!(ack.requires_control());

    let reap = WireFrame::CtrlTombstoneReap(7);
    let enc = reap.encode();
    let (dec, used) = WireFrame::decode(&enc).unwrap().unwrap();
    assert_eq!(used, enc.len());
    assert_eq!(dec, reap);
    assert!(reap.requires_control());
}

#[test]
fn spool_dir_persists_recovers_prunes_on_ack_and_assembles_archive() {
    let base = std::env::temp_dir().join(format!("pinot_spool_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    let mut vt = PinotVt::new(6, 40);
    for i in 0..8 {
        vt.feed(&mut rec, format!("spool-line-{i:02}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();
    let snap = rec.b_prev.clone();
    let arch = rec.finish();

    {
        let mut sp = SpoolDir::open_or_create(&base, 6, 40, Codec::Stored).unwrap();
        let c1 = sp.append_block(&arch.blocks[0]).unwrap();
        let c2 = sp.append_scrollback(&arch.scrollback).unwrap();
        assert_eq!(c1.offset, 1);
        assert_eq!(c2.offset, 2);
        assert_eq!(sp.unacked_count(), 2);
    }

    // Reopen after simulated crash/reboot: both chunks must still be pending.
    let mut sp = SpoolDir::open_or_create(&base, 6, 40, Codec::Stored).unwrap();
    assert_eq!(sp.confirmed_offset(), 0);
    assert_eq!(sp.pending_since(0).unwrap().len(), 2);

    // Ack ONLY offset 1: offset 1 pruned, offset 2 MUST remain.
    assert_eq!(sp.ack_durable(1).unwrap(), 1);
    assert_eq!(sp.confirmed_offset(), 1);
    let rem = sp.pending_since(1).unwrap();
    assert_eq!(rem.len(), 1);
    assert_eq!(rem[0].offset, 2);
    assert_eq!(rem[0].kind, SpoolKind::ScrollbackPnsb);

    // Re-add block at offset 3 to test full assembly from spool.
    let c3 = sp.append_block(&arch.blocks[0]).unwrap();
    assert_eq!(c3.offset, 3);
    let rebuilt = sp.assemble_archive().unwrap();
    assert!(cat_archive(&rebuilt).unwrap().contains("spool-line-07"));
    let mut pl = PinotPlayer::from_archive(rebuilt);
    pl.seek_beat(0).unwrap();
    assert_eq!(pl.frame.screens[0], snap.screens[0]);

    // Controller-side idempotent store_at advances watermark monotonically.
    let dst = base.join("controller");
    let mut dst_sp = SpoolDir::open_or_create(&dst, 6, 40, Codec::Stored).unwrap();
    let w1 = dst_sp.store_at(c3.offset, SpoolKind::BlockPnk1, &c3.data).unwrap();
    assert_eq!(w1, 3);
    let w2 = dst_sp.store_at(1, SpoolKind::BlockPnk1, &c3.data).unwrap();
    assert_eq!(w2, 3); // monotonic!

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn stdio_cord_live_io_spool_ack_and_tombstone_reap() {
    let bin = env!("CARGO_BIN_EXE_pinotcord");
    let spool = std::env::temp_dir().join(format!("pinot_stdio_spool_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&spool);

    let mut child = Command::new(bin)
        .args([
            "record",
            "--stdio",
            "--spool-dir",
            spool.to_str().unwrap(),
            "--codec",
            "stored",
            "--",
            "/bin/sh",
            "-c",
            "echo STDIO_READY; while IFS= read -r line; do echo ECHO:$line; done",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut player = PinotPlayer::from_archive(PinotArchive::new(24, 80, Codec::Stored));
    let mut rx = Vec::new();
    let mut saw_welcome = false;
    let mut saw_ready = false;

    // Send user input immediately after seeing Welcome.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 4096];
    let mut sent_input = false;
    let mut sent_reap = false;
    let mut saw_echo = false;
    let mut saw_exit = false;

    while Instant::now() < deadline && !saw_exit {
        let n = stdout.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        rx.extend_from_slice(&buf[..n]);
        while let Ok(Some((frame, used))) = WireFrame::decode(&rx) {
            rx.drain(..used);
            match frame {
                WireFrame::Welcome(w) => {
                    player = PinotPlayer::from_archive(PinotArchive::new(w.rows, w.cols, Codec::Stored));
                    saw_welcome = true;
                }
                WireFrame::Frame(b) => {
                    if let Ok((rec, _)) = BeatRecord::decode(&b, 0) {
                        let _ = player.apply_forward(&rec);
                        let s = dump_screen_text(&player.frame, &player.glyphs);
                        if s.contains("STDIO_READY") {
                            saw_ready = true;
                        }
                        if s.contains("ECHO:PING7B") {
                            saw_echo = true;
                        }
                    }
                }
                WireFrame::SpoolChunk { offset, .. } => {
                    stdin.write_all(&WireFrame::CtrlSpoolAck(offset).encode()).unwrap();
                    stdin.flush().unwrap();
                }
                WireFrame::Event(DnEvent::ChildExit(_)) => {
                    saw_exit = true;
                }
                _ => {}
            }
        }
        if saw_welcome && !sent_input {
            stdin.write_all(&WireFrame::UpText(b"PING7B\n".to_vec()).encode()).unwrap();
            stdin.flush().unwrap();
            sent_input = true;
        }
        if saw_echo && !sent_reap {
            stdin.write_all(&WireFrame::CtrlTombstoneReap(1).encode()).unwrap();
            stdin.flush().unwrap();
            sent_reap = true;
        }
    }
    let _ = child.wait();
    assert!(saw_welcome, "expected DN_WELCOME on --stdio");
    assert!(saw_ready, "expected STDIO_READY output");
    assert!(saw_echo, "expected echoed UP_TEXT PING7B");
    assert!(saw_exit, "expected ChildExit after CtrlTombstoneReap");
    assert!(!spool.exists(), "tombstone reap should remove spool dir");
}

#[test]
fn synchronized_unix_attach_has_no_exit_unlink_race() {
    for iter in 0..10 {
        let sock = std::env::temp_dir().join(format!(
            "pinot_sync_attach_{}_{}.sock",
            std::process::id(),
            iter
        ));
        let _ = std::fs::remove_file(&sock);
        let (tx, rx) = mpsc::channel::<HolderReady>();
        let sock_c = sock.clone();
        let cfg = HolderConfig {
            command: vec!["/bin/sh".into(), "-c".into(), "echo RACE_OK; sleep 0.15".into()],
            rows: 10,
            cols: 40,
            socket_path: Some(sock_c),
            ready_notify: Some(tx),
            codec: Codec::Stored,
            ..HolderConfig::default()
        };
        let handle = std::thread::spawn(move || run_holder(&cfg, ()));
        let ready = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(ready.socket_ready);

        let mut s = UnixStream::connect(&sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&encode_handshake(caps::ROLE_CONTROL)).unwrap();
        let mut rx_buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut got_exit = false;
        while !got_exit {
            let n = s.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            rx_buf.extend_from_slice(&chunk[..n]);
            while let Ok(Some((f, used))) = WireFrame::decode(&rx_buf) {
                rx_buf.drain(..used);
                if matches!(f, WireFrame::Event(DnEvent::ChildExit(0))) {
                    got_exit = true;
                }
            }
        }
        let _ = decode_handshake(&[]);
        let (code, rec) = handle.join().unwrap().unwrap();
        assert_eq!(code, 0);
        assert!(got_exit, "iter {iter}: missed ChildExit");
        assert!(cat_archive(&PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap())
            .unwrap()
            .contains("RACE_OK"));
    }
}
