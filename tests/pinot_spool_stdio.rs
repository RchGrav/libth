//! Integration tests for persistent `PNK2`/`PNLG`/`PNUN` `SpoolDir`,
//! `0x06`/`0x47`/`0x48` wire frames, direct `--stdio` `PNSTRM01` cord, and
//! synchronized Unix attach without socket-unlink races.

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
use th::pinot::search_pinot::{cat_archive, dump_view_text};
use th::pinot::spool::{SpoolDir, SpoolKind};
use th::pinot::vt::PinotVt;
use th::pinot::wire::{caps, decode_handshake, encode_handshake, DnEvent, WireFrame};
use th::pinot::Codec;

#[test]
fn spool_wire_frames_round_trip() {
    let chunk = WireFrame::SpoolChunk {
        offset: 42,
        kind: SpoolKind::BlockPnk2 as u8,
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
    let base = std::env::temp_dir().join(format!("pinot_v2_spool_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    let mut vt = PinotVt::new(6, 40);
    for i in 0..8 {
        vt.feed(&mut rec, format!("spool-line-{i:02}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();
    let arch = rec.finish();

    {
        let mut sp = SpoolDir::open_or_create(&base, 6, 40, Codec::Stored).unwrap();
        let c1 = sp.append_block(&arch.blocks[0]).unwrap();
        let c2 = sp.append_logical(&arch.logical).unwrap();
        let c3 = sp.append_undo(&arch.undo).unwrap();
        assert_eq!(c1.offset, 1);
        assert_eq!(c2.offset, 2);
        assert_eq!(c3.offset, 3);
        assert_eq!(sp.unacked_count(), 3);
    }

    let mut sp = SpoolDir::open_or_create(&base, 6, 40, Codec::Stored).unwrap();
    assert_eq!(sp.confirmed_offset(), 0);
    assert_eq!(sp.pending_since(0).unwrap().len(), 3);

    // Ack ONLY offset 1: offset 1 pruned, offsets 2 & 3 MUST remain.
    assert_eq!(sp.ack_durable(1).unwrap(), 1);
    assert_eq!(sp.confirmed_offset(), 1);
    let rem = sp.pending_since(1).unwrap();
    assert_eq!(rem.len(), 2);
    assert_eq!(rem[0].kind, SpoolKind::LogicalArena);
    assert_eq!(rem[1].kind, SpoolKind::UndoArena);

    let c4 = sp.append_block(&arch.blocks[0]).unwrap();
    let rebuilt = sp.assemble_archive().unwrap();
    assert!(cat_archive(&rebuilt).unwrap().contains("spool-line-07"));

    let dst = base.join("controller");
    let mut dst_sp = SpoolDir::open_or_create(&dst, 6, 40, Codec::Stored).unwrap();
    let w1 = dst_sp.store_at(c4.offset, SpoolKind::BlockPnk2, &c4.data).unwrap();
    assert_eq!(w1, 4);
    let w2 = dst_sp.store_at(1, SpoolKind::BlockPnk2, &c4.data).unwrap();
    assert_eq!(w2, 4);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn stdio_cord_live_io_spool_ack_and_tombstone_reap() {
    let bin = env!("CARGO_BIN_EXE_pinotcord");
    let spool = std::env::temp_dir().join(format!("pinot_v2_stdio_spool_{}", std::process::id()));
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

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = [0u8; 4096];
    let mut sent_input = false;
    let mut sent_reap = false;
    let mut saw_echo = false;
    let mut saw_exit = false;

    while Instant::now() < deadline && !saw_exit {
        let n = stdout.read(&mut buf).unwrap();
        if n == 0 { break; }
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
                        let view = player.compose_native();
                        let s = dump_view_text(&view, &player.glyphs);
                        if s.contains("STDIO_READY") { saw_ready = true; }
                        if s.contains("ECHO:PING7C") { saw_echo = true; }
                    }
                }
                WireFrame::SpoolChunk { offset, .. } => {
                    stdin.write_all(&WireFrame::CtrlSpoolAck(offset).encode()).unwrap();
                    stdin.flush().unwrap();
                }
                WireFrame::Event(DnEvent::ChildExit(_)) => { saw_exit = true; }
                _ => {}
            }
        }
        if saw_welcome && !sent_input {
            stdin.write_all(&WireFrame::UpText(b"PING7C\n".to_vec()).encode()).unwrap();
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
    assert!(saw_echo, "expected echoed UP_TEXT PING7C");
    assert!(saw_exit, "expected ChildExit after CtrlTombstoneReap");
    assert!(!spool.exists(), "tombstone reap should remove spool dir");
}

#[test]
fn synchronized_unix_attach_has_no_exit_unlink_race() {
    for iter in 0..10 {
        let sock = std::env::temp_dir().join(format!(
            "pinot_v2_sync_attach_{}_{}.sock",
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
            if n == 0 { break; }
            rx_buf.extend_from_slice(&chunk[..n]);
            while let Ok(Some((f, used))) = WireFrame::decode(&rx_buf) {
                rx_buf.drain(..used);
                if matches!(f, WireFrame::Event(DnEvent::ChildExit(0))) { got_exit = true; }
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

#[test]
fn large_over_1mib_dn_spool_chunk_streams_and_reassembles_without_budget_exceeded() {
    use th::pinot::layers::{spatial_flags, SpatialState, NUM_LAYERS};
    use th::pinot::spool_replica::SpoolReplica;
    use th::pinot::wire_frag::FRAG_HEADER_LEN;
    use th::pinot::MAX_WIRE_PAYLOAD;

    let base = std::env::temp_dir().join(format!("pinot_v2_big_spool_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // 512x512 6-plane grid = 1,572,864 raw cell-plane bytes (> MAX_WIRE_PAYLOAD).
    let dim = 512u16;
    let cells = usize::from(dim) * usize::from(dim);
    let mut rec = PinotRecorder::new(dim, dim, Codec::Stored);
    let mut sp = SpatialState::new(dim, dim);
    sp.resize_spatial(dim, dim, dim, spatial_flags::ALT_SCREEN);
    for (l, layer) in sp.grid.layers.iter_mut().enumerate().take(NUM_LAYERS) {
        let mut plane = vec![0u8; cells];
        for (i, b) in plane.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(17) ^ (l * 41 + i / 13)) & 0xff) as u8;
            if *b == 0 { *b = 7; }
        }
        layer.planes.push(plane);
    }
    rec.spatial_curr = sp;
    rec.commit_beat(0).unwrap();
    let arch = rec.finish();
    assert!(!arch.blocks.is_empty());

    let mut src_sp = SpoolDir::open_or_create(&base.join("src"), dim, dim, Codec::Stored).unwrap();
    let ch = src_sp.append_seal(Some(&arch.blocks[0]), &arch.logical, &arch.undo).unwrap();
    assert!(ch.data.len() > MAX_WIRE_PAYLOAD, "expected >1 MiB seal, got {}", ch.data.len());

    let wire = WireFrame::SpoolChunk {
        offset: ch.offset,
        kind: ch.kind as u8,
        data: ch.data.clone(),
    };
    let mut tid = 1u32;
    let pkts = wire.encode_packets(&mut tid);
    assert!(pkts.len() >= 2);
    for p in &pkts {
        assert!(p.len() <= MAX_WIRE_PAYLOAD + FRAG_HEADER_LEN + 16);
    }

    let mut replica = SpoolReplica::open(&base.join("dst"), dim, dim, Codec::Stored).unwrap();
    let mut acks = Vec::new();
    for p in &pkts {
        acks.extend(replica.on_wire_bytes(p).unwrap());
    }
    assert_eq!(acks, vec![ch.offset]);
    let reopened = replica.reopen_archive().unwrap();
    assert_eq!(reopened.blocks.len(), 1);
    assert_eq!(reopened.blocks[0].encode(), arch.blocks[0].encode());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn reconnect_discards_provisional_tail_and_resumes_idempotently_across_seals() {
    use th::pinot::spool_replica::SpoolReplica;
    use th::pinot::MAX_WIRE_PAYLOAD;

    let base = std::env::temp_dir().join(format!("pinot_v2_reconn_spool_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    // Authoritative holder produces 3 distinct sealed PNK2+PNLG+PNUN groups.
    let mut rec = PinotRecorder::new(6, 40, Codec::Stored);
    let mut vt = PinotVt::new(6, 40);
    let mut src_sp = SpoolDir::open_or_create(&base.join("holder"), 6, 40, Codec::Stored).unwrap();

    vt.feed(&mut rec, b"seal-one-alpha\r\n");
    let b0 = rec.commit_beat(0).unwrap();
    let s1 = src_sp.append_seal(Some(&rec.current_block().clone()), &rec.logical, &rec.undo).unwrap();

    vt.feed(&mut rec, b"seal-two-beta\r\n");
    let b1 = rec.commit_beat(1).unwrap();
    let s2 = src_sp.append_seal(Some(&rec.current_block().clone()), &rec.logical, &rec.undo).unwrap();

    vt.feed(&mut rec, b"seal-three-gamma\r\n");
    let _b2 = rec.commit_beat(2).unwrap();
    let s3 = src_sp.append_seal(Some(&rec.current_block().clone()), &rec.logical, &rec.undo).unwrap();

    let mut tid = 1u32;
    let mut replica = SpoolReplica::open(&base.join("dst"), 6, 40, Codec::Stored).unwrap();

    // 1. Deliver seal 1 durably, then provisional live Frame b1 without seal 2.
    let s1_wire = WireFrame::SpoolChunk { offset: s1.offset, kind: s1.kind as u8, data: s1.data.clone() };
    assert_eq!(replica.on_wire_bytes(&s1_wire.encode()).unwrap(), vec![1]);
    let mut prov_enc = Vec::new();
    b1.encode(&mut prov_enc);
    assert!(replica.on_wire_bytes(&WireFrame::Frame(prov_enc).encode()).unwrap().is_empty());
    assert_eq!(replica.provisional_frame_count(), 1);

    // Fault 1: disconnect mid-provisional-tail -> provisional tail discarded, watermark stays 1.
    assert_eq!(replica.on_disconnect(), 1);
    assert_eq!(replica.provisional_frame_count(), 0);
    let _ = b0;

    // Fault 2: disconnect mid-fragment on an oversized DN_FRAME + out-of-order seal 3 gap.
    let big_prov = WireFrame::Frame(vec![0u8; MAX_WIRE_PAYLOAD + 4096]).encode_packets(&mut tid);
    assert!(big_prov.len() >= 2);
    assert!(replica.on_wire_bytes(&big_prov[0]).unwrap().is_empty());
    assert!(replica.has_partial_fragment());
    // Out-of-order seal 3 cannot advance ack.offset past missing seal 2!
    let s3_wire = WireFrame::SpoolChunk { offset: s3.offset, kind: s3.kind as u8, data: s3.data.clone() };
    // New frame after disconnect discards abandoned fragment cleanly:
    assert_eq!(replica.on_disconnect(), 1);
    assert!(!replica.has_partial_fragment());
    assert!(replica.on_wire_bytes(&s3_wire.encode()).unwrap().is_empty());
    assert_eq!(replica.staged_gap_count(), 1);
    assert_eq!(replica.durable_watermark(), 1);
    assert_eq!(replica.on_disconnect(), 1);
    assert_eq!(replica.staged_gap_count(), 0);

    // Fault 3: seal 2 persists durably at receiver, but ACK(2) is LOST in transit.
    let s2_wire = WireFrame::SpoolChunk { offset: s2.offset, kind: s2.kind as u8, data: s2.data.clone() };
    assert_eq!(replica.on_wire_bytes(&s2_wire.encode()).unwrap(), vec![2]);
    assert_eq!(replica.durable_watermark(), 2);
    // Holder still has confirmed_offset == 1 and replays seals 2 & 3 on reconnect.
    assert_eq!(replica.on_disconnect(), 2);
    assert_eq!(replica.on_wire_bytes(&s2_wire.encode()).unwrap(), vec![2]);
    assert_eq!(replica.on_wire_bytes(&s3_wire.encode()).unwrap(), vec![3]);
    assert_eq!(src_sp.ack_durable(3).unwrap(), 3);
    assert_eq!(src_sp.unacked_count(), 0);

    // Reopened archive matches authoritative holder timeline identically.
    let expected = cat_archive(&rec.finish()).unwrap();
    let reopened = replica.reopen_archive().unwrap();
    let got = cat_archive(&reopened).unwrap();
    assert_eq!(got, expected);
    assert!(got.contains("seal-one-alpha"));
    assert!(got.contains("seal-two-beta"));
    assert!(got.contains("seal-three-gamma"));

    let _ = std::fs::remove_dir_all(&base);
}
