//! Conformance, zero-overhead, live-stream, seek/reverse, and Rust <-> JS spline
//! trajectory parity tests for the Format 6 terminal mouse layer (`OP_MOUSE` = 248).

use std::ffi::CString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use th::ffi_rec::{
    th_play_close, th_play_mouse, th_play_mouse_sample, th_play_open, th_rec_create, th_rec_finish,
    th_rec_mouse,
};
use th::rec::file::Recording;
use th::rec::html::{Export, Theme};
use th::rec::mouse::spline::MouseSlice;
use th::rec::mouse::{
    decode_beat_bytes, encode_beat, is_valid_ctrl, peek_beat_len, skip_beat_bytes, MouseAcquirer,
    MouseState, MouseStep, HELD_LEFT, HELD_RIGHT, MOD_CTRL, MOD_SHIFT,
};
use th::rec::playhead::Playhead;
use th::rec::recorder::{CellIn, Recorder};
use th::rec::save::FileRecorder;
use th::rec::stream::{
    decode_packet, encode_packet, ClientHello, MouseButton, MouseEvent, MouseKind, MouseLink,
    StreamClient, StreamHost, StreamPacket, Subscriber, CAP_INPUT_MOUSE,
};
use th::{Error, BEAT_NS};

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("th_mouse_{}_{}", std::process::id(), name))
}

fn unhex(s: &str) -> Vec<u8> {
    s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

#[test]
fn reference_vectors_and_bounds() {
    let cases: &[(MouseState, &[MouseStep], &str)] = &[
        (
            MouseState::default(),
            &[
                MouseStep { ctrl: 0x00, x: 10, y: 18 },
                MouseStep { ctrl: 0x08, x: 11, y: 18 },
                MouseStep { ctrl: 0x04, x: 11, y: 18 },
            ],
            "03 00 08 04 2F F0 00 0A 00 12 00",
        ),
        (
            MouseState { valid: true, held: 0, mods: 0, x: 10, y: 18 },
            &[
                MouseStep { ctrl: 0x00, x: 10, y: 18 },
                MouseStep { ctrl: 0x08, x: 11, y: 18 },
                MouseStep { ctrl: 0x04, x: 11, y: 18 },
            ],
            "03 00 08 04 20 00 00",
        ),
        (
            MouseState { valid: true, held: 0, mods: 0, x: 10, y: 10 },
            &[MouseStep { ctrl: 0x0B, x: 11, y: 40 }, MouseStep { ctrl: 0x0B, x: 300, y: 39 }],
            "02 0B 0B F2 1F 28 00 2C 01",
        ),
        (
            MouseState { valid: true, held: 0, mods: 0, x: 20, y: 20 },
            &[MouseStep { ctrl: 0x0B, x: 13, y: 27 }],
            "01 0B ED",
        ),
        (
            MouseState { valid: true, held: 0, mods: 0, x: 20, y: 20 },
            &[MouseStep { ctrl: 0x0B, x: 12, y: 28 }],
            "01 0B FF 0C 00 1C 00",
        ),
        (
            MouseState { valid: true, held: 0, mods: 0, x: 9, y: 6 },
            &[MouseStep { ctrl: 0x90, x: 9, y: 6 }, MouseStep { ctrl: 0x90, x: 9, y: 6 }],
            "02 90 90 00 00",
        ),
        // Odd N = 3 cross-X/Y-boundary escape vector
        (
            MouseState { valid: true, held: 0, mods: 0, x: 10, y: 10 },
            &[
                MouseStep { ctrl: 0x0B, x: 11, y: 12 },
                MouseStep { ctrl: 0x0B, x: 200, y: 13 },
                MouseStep { ctrl: 0x0B, x: 201, y: 14 },
            ],
            "03 0B 0B 0B F2 42 22 C8 00",
        ),
    ];

    for (prior, steps, expected_hex) in cases {
        let mut enc_state = *prior;
        let mut raw = Vec::new();
        encode_beat(&mut enc_state, steps, &mut raw).unwrap();
        assert_eq!(to_hex(&raw), *expected_hex);

        let mut dec_state = *prior;
        let (decoded, used) = decode_beat_bytes(&raw, &mut dec_state).unwrap();
        assert_eq!(used, raw.len());
        assert_eq!(decoded, *steps);
        assert_eq!(dec_state, enc_state);
        assert_eq!(skip_beat_bytes(&raw).unwrap(), raw.len());
        assert_eq!(peek_beat_len(&raw).unwrap(), Some(raw.len()));
    }

    // All 256 control bytes: 14 valid base codes * 8 modifier combos = 112 valid
    let valid_low = [0u8, 1, 2, 4, 5, 6, 8, 9, 10, 11, 16, 17, 18, 19];
    for c in 0u8..=255 {
        assert_eq!(is_valid_ctrl(c), valid_low.contains(&(c & 0x1F)), "ctrl 0x{c:02X}");
    }

    // 127 -> 128 varint transition
    for count in [127usize, 128] {
        let init = MouseState { valid: true, held: 0, mods: 0, x: 10, y: 10 };
        let steps: Vec<MouseStep> = (0..count)
            .map(|i| MouseStep { ctrl: 0x0B, x: 10 + (i as u16 & 1), y: 10 })
            .collect();
        let mut st = init;
        let mut out = Vec::new();
        encode_beat(&mut st, &steps, &mut out).unwrap();
        assert_eq!(out.len(), if count >= 128 { 2 } else { 1 } + 2 * count);
        let mut dec_st = init;
        let (got, used) = decode_beat_bytes(&out, &mut dec_st).unwrap();
        assert_eq!(used, out.len());
        assert_eq!(got, steps);
    }

    // Rejections: N=0, N=4097, unassigned ctrl, missing reset escape, <0/>65535 overflow, truncated escape, bad checkpoint
    let valid_origin = MouseState { valid: true, held: 0, mods: 0, x: 0, y: 0 };
    let valid_max = MouseState { valid: true, held: 0, mods: 0, x: 65535, y: 65535 };
    for (st, bad) in [
        (MouseState::default(), unhex("00")),
        (valid_origin, unhex("81 20 0B")), // N = 4097
        (valid_origin, unhex("01 03 00")), // Release(None)
        (valid_origin, unhex("01 07 00")), // Press(None)+Release
        (valid_origin, unhex("01 0F 00")), // Drag+Release
        (valid_origin, unhex("01 14 00")), // Wheel+Release
        (valid_origin, unhex("01 1C 00")), // Wheel+Motion
        (MouseState::default(), unhex("01 0B 00")), // missing (0xF, 0xF) after reset
        (valid_origin, unhex("01 0B 01")), // x = -1 underflow
        (valid_max, unhex("01 0B 02")), // x = 65536 overflow
        (MouseState::default(), unhex("01 0B FF 0A 00 12")), // truncated escape
    ] {
        let mut s = st;
        assert_eq!(decode_beat_bytes(&bad, &mut s), Err(Error::Corrupt));
    }
    assert_eq!(MouseState::decode_checkpoint_bytes(&[0x80, 0, 0, 0, 0]), Err(Error::Corrupt));
    assert_eq!(MouseState::decode_checkpoint_bytes(&[0x00, 1, 0, 0, 0]), Err(Error::Corrupt));
}

#[test]
fn acquisition_filter_and_zero_overhead_when_unused() {
    let mut acq = MouseAcquirer::new();
    // Press Left at (10,10), followed by redundant 0-delta drag -> omitted
    assert_eq!(acq.accept(0x00, 10, 10).unwrap(), Some(MouseStep { ctrl: 0x00, x: 10, y: 10 }));
    assert_eq!(acq.accept(0x08, 10, 10).unwrap(), None);
    // Stationary modifier transition (Shift) -> retained
    assert_eq!(acq.accept(0x28, 10, 10).unwrap(), Some(MouseStep { ctrl: 0x28, x: 10, y: 10 }));
    assert_eq!(acq.state().mods, MOD_SHIFT);
    // Chorded Right press while Left held -> drag canonicalizes to lowest held (Left = 0x08),
    // then releasing Left switches subsequent drag to Right (0x0A)
    assert_eq!(acq.accept(0x02, 10, 10).unwrap(), Some(MouseStep { ctrl: 0x02, x: 10, y: 10 }));
    assert_eq!(acq.state().held, HELD_LEFT | HELD_RIGHT);
    assert_eq!(acq.accept(0x0A, 11, 10).unwrap(), Some(MouseStep { ctrl: 0x08, x: 11, y: 10 }));
    assert_eq!(acq.accept(0x04, 11, 10).unwrap(), Some(MouseStep { ctrl: 0x04, x: 11, y: 10 }));
    assert_eq!(acq.accept(0x08, 12, 10).unwrap(), Some(MouseStep { ctrl: 0x0A, x: 12, y: 10 }));
    // Repeated wheel ticks at same cell -> both retained, held Right preserved
    assert_eq!(acq.accept(0x90, 12, 10).unwrap(), Some(MouseStep { ctrl: 0x90, x: 12, y: 10 }));
    assert_eq!(acq.accept(0x90, 12, 10).unwrap(), Some(MouseStep { ctrl: 0x90, x: 12, y: 10 }));
    assert_eq!(acq.state().held, HELD_RIGHT);
    assert_eq!(acq.state().mods, MOD_CTRL);

    // Unused mouse layer must add 0 checkpoint bytes (keyframe flag bit 7 == 0) and 0 OP_MOUSE bytes
    let mut rec = Recorder::new(24, 80, 1_000);
    rec.write(1_000, 0, 0, &[CellIn { text: b"hello", ..Default::default() }]).unwrap();
    rec.write(1_000 + 250 * BEAT_NS, 1, 0, &[CellIn { text: b"slice1", ..Default::default() }]).unwrap();
    rec.finish().unwrap();
    let chunks = rec.take_chunks();
    assert_eq!(chunks.len(), 1);
    let parsed = th::rec::chunk::Chunk::parse(&chunks[0]).unwrap().0;
    assert_eq!(parsed.slices(), 1);
    assert_eq!(parsed.beats().unwrap(), 251);
    // The earlier 15-second boundary must leave the mouse unused.
    let f = Recording::from_bytes( {
        let p = temp_path("unused.th6");
        let mut fr = FileRecorder::create(&p, 24, 80, 1_000, 0).unwrap();
        fr.recorder().write(1_000, 0, 0, &[CellIn { text: b"hello", ..Default::default() }]).unwrap();
        fr.recorder().write(1_000 + 250 * BEAT_NS, 1, 0, &[CellIn { text: b"slice1", ..Default::default() }]).unwrap();
        fr.finish(1_000 + 260 * BEAT_NS).unwrap();
        let bytes = fs::read(&p).unwrap();
        let _ = fs::remove_file(&p);
        bytes
    }).unwrap();
    let mut r = f;
    let mut ph = Playhead::default();
    let s = ph.mouse_at(&mut r, 1_000 + 255 * BEAT_NS).unwrap();
    assert!(!s.valid && s.held == 0 && s.mods == 0);
}

#[test]
fn mouse_only_beats_stationary_drag_seek_resize_and_ffi() {
    let path = temp_path("seek_drag.th6");
    let origin = 1_000_000u64;
    let mut fr = FileRecorder::create(&path, 24, 80, origin, 1).unwrap();
    // Slice 0, beat 2: mouse-only Left press at (40, 20) then drag to (42, 20), NO screen output!
    fr.recorder().mouse(origin + 2 * BEAT_NS, 0x00, 40, 20).unwrap();
    fr.recorder().mouse(origin + 2 * BEAT_NS, 0x08, 42, 20).unwrap();
    // Resize terminal down to 10x20 at beat 5: mouse coordinates (42, 20) must remain unclamped!
    fr.recorder().resize(origin + 5 * BEAT_NS, 10, 20).unwrap();
    // Drag by (+1, +1) to (43, 21) at beat 6 (proving unclamped delta reference survived OP_RESIZE)
    fr.recorder().mouse(origin + 6 * BEAT_NS, 0x08, 43, 21).unwrap();
    // The second chunk has one text write and no mouse events.
    // Release in a third chunk after holding still for eight minutes.
    let span = th::rec::CHUNK_BEATS;
    fr.recorder().write(origin + (span + 10) * BEAT_NS, 0, 0, &[CellIn { text: b"mid", ..Default::default() }]).unwrap();
    fr.recorder().mouse(origin + (2 * span + 20) * BEAT_NS, 0x04, 43, 21).unwrap();
    fr.finish(origin + (2 * span + 30) * BEAT_NS).unwrap();

    // Cold-seek directly into the second chunk, which has 0 mouse events
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mid = ph.mouse_at(&mut rec, origin + (span + 60) * BEAT_NS).unwrap();
    assert!(mid.valid);
    assert_eq!((mid.col, mid.row, mid.held), (43, 21, HELD_LEFT));
    assert!((mid.x - 43.5).abs() < 1e-12 && (mid.y - 21.5).abs() < 1e-12);

    // Seek past release in the third chunk
    let after = ph.mouse_at(&mut rec, origin + (2 * span + 25) * BEAT_NS).unwrap();
    assert_eq!((after.col, after.row, after.held), (43, 21, 0));

    // Rewind back to beat 1 (before first press)
    let before = ph.mouse_at(&mut rec, origin + BEAT_NS).unwrap();
    assert!(!before.valid && before.held == 0);
    let _ = fs::remove_file(&path);

    // C FFI `th_rec_mouse` & `th_play_mouse` round-trip
    let ffi_path = temp_path("ffi_mouse.th6");
    let c_path = CString::new(ffi_path.to_str().unwrap()).unwrap();
    unsafe {
        let mut r = std::ptr::null_mut();
        assert_eq!(th_rec_create(c_path.as_ptr(), 24, 80, origin, 1, &mut r), 0);
        assert_eq!(th_rec_mouse(r, origin + BEAT_NS, 0x00, 7, 9), 0);
        assert_eq!(th_rec_mouse(r, origin + 2 * BEAT_NS, 0x08, 9, 9), 0);
        assert_eq!(th_rec_finish(r, origin + 4 * BEAT_NS), 0);

        let mut p = std::ptr::null_mut();
        assert_eq!(th_play_open(c_path.as_ptr(), &mut p), 0);
        let mut sample: th_play_mouse_sample = std::mem::zeroed();
        assert_eq!(th_play_mouse(p, origin + 2 * BEAT_NS - 1, &mut sample), 0);
        assert_eq!(sample.held, 0);
        assert_eq!(th_play_mouse(p, origin + 2 * BEAT_NS + BEAT_NS / 2, &mut sample), 0);
        assert_eq!(sample.valid, 1);
        assert_eq!(sample.held, HELD_LEFT);
        assert!(sample.x > 7.5 && sample.x < 9.5);
        th_play_close(p);
    }
    let _ = fs::remove_file(&ffi_path);
}

#[test]
fn live_stream_multi_client_links_and_fragmented_batches() {
    // Two independent input clients feeding one host recorder + late-joiner bootstrap
    let origin = 10_000_000u64;
    let mut rec = Recorder::new(24, 80, origin);
    let host = StreamHost::new(CAP_INPUT_MOUSE, "mouse-live");

    let mut client_a_tx = MouseLink::new();
    let mut client_b_tx = MouseLink::new();
    let mut host_rx_a = MouseLink::new();
    let mut host_rx_b = MouseLink::new();

    client_a_tx
        .push_event(MouseEvent {
            kind: MouseKind::Press(MouseButton::Left),
            col: 5,
            row: 5,
            mods: Default::default(),
        })
        .unwrap();
    client_a_tx
        .push_event(MouseEvent {
            kind: MouseKind::Drag(MouseButton::Left),
            col: 6,
            row: 5,
            mods: Default::default(),
        })
        .unwrap();
    let pkt_a1 = StreamPacket::Input(client_a_tx.flush_packet().unwrap().unwrap());
    let wire_a1 = encode_packet(&pkt_a1, None).unwrap();
    let (dec_a1, _) = decode_packet(&wire_a1).unwrap();
    if let StreamPacket::Input(ev) = dec_a1 {
        let (steps, vt) = host_rx_a.accept_input(&ev).unwrap().unwrap();
        assert_eq!(vt, b"\x1b[<0;6;6M\x1b[<32;7;6M");
        rec.mouse_batch(origin + BEAT_NS, &steps).unwrap();
    } else {
        panic!("expected Input");
    }

    // Client B moves at (70, 20) concurrently without corrupting Client A's (6, 5) reference!
    client_b_tx.push_step(0x0B, 70, 20).unwrap();
    let batch_b = client_b_tx.flush_batch().unwrap().unwrap();
    // Reassemble batch_b 1 byte at a time via `decode_stream`
    let mut stream_buf = Vec::new();
    let mut steps_b = Vec::new();
    for &byte in &batch_b {
        stream_buf.push(byte);
        steps_b.extend(host_rx_b.decode_stream(&mut stream_buf).unwrap());
    }
    assert!(stream_buf.is_empty());
    assert_eq!(steps_b, vec![MouseStep { ctrl: 0x0B, x: 70, y: 20 }]);

    // Client A sends a (+1, 0) delta step from (6, 5) -> (7, 5) (only 3 raw batch bytes!)
    client_a_tx.push_step(0x08, 7, 5).unwrap();
    let batch_a2 = client_a_tx.flush_batch().unwrap().unwrap();
    assert_eq!(batch_a2.len(), 3);
    let steps_a2 = host_rx_a.decode_batch(&batch_a2).unwrap();
    assert_eq!(steps_a2, vec![MouseStep { ctrl: 0x08, x: 7, y: 5 }]);
    rec.mouse_batch(origin + 2 * BEAT_NS, &steps_a2).unwrap();
    rec.flush_mouse_settled(origin + 3 * BEAT_NS).unwrap();

    // Late-joining viewer receives Bootstrap and immediately sees held Left at (7, 5)!
    let mut viewer = StreamClient::new(24, 80);
    let mut sub = Subscriber::new();
    viewer.apply(host.hello(&rec)).unwrap();
    viewer.apply(host.bootstrap(&rec, &mut sub)).unwrap();
    let _ = StreamPacket::ClientHello(ClientHello { want_bootstrap: true, readonly: true, rows: 24, cols: 80 });
    assert_eq!(
        viewer.mouse_state(),
        MouseState { valid: true, held: HELD_LEFT, mods: 0, x: 7, y: 5 }
    );

    // Subsequent TailDelta updates viewer mouse state live
    rec.mouse(origin + 4 * BEAT_NS, 0x04, 7, 5).unwrap();
    rec.flush_mouse_settled(origin + 5 * BEAT_NS).unwrap();
    for pkt in host.poll_subscriber(&rec, &mut sub).unwrap() {
        viewer.apply(pkt).unwrap();
    }
    assert_eq!(viewer.mouse_state().held, 0);
}

#[test]
fn rust_and_js_spline_trajectory_parity() {
    // Direct unit check on L-turn (10,5) -> (10,8) -> (11,8): zero overshoot into row 9
    let ms = MouseSlice::from_beats(
        MouseState { valid: true, held: 0, mods: 0, x: 10, y: 5 },
        &[
            (1, vec![MouseStep { ctrl: 0x0B, x: 10, y: 8 }]),
            (2, vec![MouseStep { ctrl: 0x0B, x: 11, y: 8 }]),
            (6, vec![MouseStep { ctrl: 0x0B, x: 25, y: 8 }]),
        ],
    );
    for k in 0..=200 {
        let s = ms.at((k as f64 / 200.0) * 0.20);
        assert!(s.y <= 8.5 + 1e-12, "overshoot y={}", s.y);
        assert!(s.row <= 8, "overshoot row={}", s.row);
    }
    assert_eq!(ms.at(0.25).x, 11.5);

    // Full multi-slice `.th6` -> `.html` export tested across 320 timestamps in Rust & Node
    let th6 = temp_path("parity.th6");
    let html = temp_path("parity.html");
    let want = temp_path("parity.json");
    let origin = 5_000_000u64;

    let mut fr = FileRecorder::create(&th6, 24, 80, origin, 3).unwrap();
    fr.recorder().write(origin, 0, 0, &[CellIn { text: b"Mouse Parity", ..Default::default() }]).unwrap();
    // Beat 1..4: smooth arc + L-turn
    fr.recorder().mouse(origin + BEAT_NS, 0x0B, 10, 5).unwrap();
    fr.recorder().mouse(origin + 2 * BEAT_NS, 0x0B, 10, 8).unwrap();
    fr.recorder().mouse(origin + 3 * BEAT_NS, 0x0B, 11, 8).unwrap();
    fr.recorder().mouse(origin + 3 * BEAT_NS, 0x0B, 14, 7).unwrap();
    fr.recorder().mouse(origin + 4 * BEAT_NS, 0x00, 15, 7).unwrap(); // press anchors segment
    fr.recorder().mouse(origin + 5 * BEAT_NS, 0x08, 18, 10).unwrap();
    fr.recorder().mouse(origin + 6 * BEAT_NS, 0x08, 22, 12).unwrap();
    // Resume after an idle hold. Drag continuously across the chunk boundary.
    let seam = origin + th::rec::CHUNK_BEATS * BEAT_NS;
    fr.recorder().mouse(seam - BEAT_NS, 0x10, 20, 12).unwrap();
    fr.recorder().mouse(seam, 0x08, 22, 13).unwrap();
    fr.recorder().mouse(seam + 2 * BEAT_NS, 0x08, 24, 13).unwrap();
    fr.recorder().mouse(seam + 3 * BEAT_NS, 0x90, 24, 13).unwrap();
    fr.recorder().mouse(seam + 4 * BEAT_NS, 0x04, 24, 13).unwrap();
    fr.finish(seam + 10 * BEAT_NS).unwrap();

    let mut rec = Recording::open(&th6).unwrap();
    let mut page = Vec::new();
    let export = Export {
        title: "parity",
        theme: &Theme::default(),
        range_ns: None,
        level: None,
        page: true,
        crt: false,
        cols: None,
        progress: None,
    };
    rec.export_html(&export, &mut page).unwrap();
    fs::write(&html, &page).unwrap();

    let mut ph = Playhead::default();
    let sample = ph.mouse_at(&mut rec, seam).unwrap();
    assert_eq!((sample.last_ctrl, sample.held, sample.since_discrete_sec), (0x10, HELD_LEFT, 0.0));
    let mut times_ns = vec![seam, seam - 1, seam + 1];
    // Dense sub-millisecond (0.0001x) steps across beats 0..7 and the next chunk boundary
    for step in 0..220u64 {
        times_ns.push(origin + step * 2_137_000);
    }
    for step in 0..100u64 {
        times_ns.push(seam - BEAT_NS + step * 4_321_000);
    }

    let mut json = String::from("[\n");
    for (idx, &t_ns) in times_ns.iter().enumerate() {
        let s = ph.mouse_at(&mut rec, t_ns).unwrap();
        let sec = (t_ns - origin) as f64 / 1e9;
        if idx > 0 {
            json.push_str(",\n");
        }
        json.push_str(&format!(
            "  {{\"sec\":{sec:.9},\"valid\":{},\"x\":{:.12},\"y\":{:.12},\"col\":{},\"row\":{},\"held\":{},\"mods\":{},\"last_ctrl\":{}}}",
            s.valid, s.x, s.y, s.col, s.row, s.held, s.mods, s.last_ctrl
        ));
    }
    json.push_str("\n]\n");
    fs::write(&want, &json).unwrap();

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("node")
        .arg(root.join("web/check_mouse.js"))
        .arg(&html)
        .arg(&want)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node check_mouse failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    for p in [th6, html, want] {
        let _ = fs::remove_file(p);
    }
}

#[test]
fn stopping_during_a_drag_preserves_the_release_and_wheel() {
    let path = temp_path("fast-stop.th6");
    let origin = 1_000_000;
    let mut file = FileRecorder::create(&path, 8, 80, origin, 1).unwrap();
    let r = file.recorder();
    let now = origin + 42;
    r.mouse(now, 0, 2, 3).unwrap();
    assert_eq!(r.mouse_end_ns(now), now);
    r.mouse(now, 4, 6, 3).unwrap();
    for _ in 0..70 {
        r.mouse(now, 16, 7, 4).unwrap();
    }
    let end = origin + 3 * BEAT_NS;
    assert_eq!(r.mouse_end_ns(now), end);
    file.finish(now).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    assert_eq!(rec.end_ns().unwrap(), end);
    let mut ph = Playhead::default();
    for (beat, ctrl, x, held) in [(3,16,7,0), (1,0,2,1), (2,4,6,0)] {
        let m = ph.mouse_at(&mut rec, origin + beat * BEAT_NS).unwrap();
        assert_eq!((m.last_ctrl, m.col, m.held, m.since_discrete_sec), (ctrl,x,held,0.0));
    }
    fs::remove_file(path).unwrap();
}
