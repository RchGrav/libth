//! Section 6 `PNSTRM01` bidirectional PTY wire protocol & return channel tests (v2.0).

use th::pinot::export::{pack_binary_bundle, unpack_binary_bundle};
use th::pinot::holder::HolderCore;
use th::pinot::input_encode::{encode_key, encode_paste, route_mouse, MouseRoute, MOUSE_MOD_BYPASS_LOCAL_SCROLL};
use th::pinot::mouse::{MouseButton, MouseEvent, MouseKind};
use th::pinot::pty_ring::{PtyInputRing, PTY_INPUT_RING_CAP};
use th::pinot::vt_modes::mode;
use th::pinot::web_http::{http_ws_response, ws_accept_key, ws_decode_frame, ws_encode_binary, WebKeys};
use th::pinot::wire::{caps, decode_handshake, encode_handshake, key_code, key_mod, KeyKind, WireFrame};
use th::pinot::{Codec, MAX_WIRE_PAYLOAD};

#[test]
fn handshake_and_wire_sizes_match_spec() {
    let hs = encode_handshake(caps::ROLE_CONTROL | caps::WANT_SUBBEAT);
    assert_eq!(&hs[..8], b"PNSTRM01");
    assert_eq!(decode_handshake(&hs).unwrap(), Some(caps::ROLE_CONTROL | caps::WANT_SUBBEAT));
    assert!(decode_handshake(b"THREC006!").is_err());

    let txt = WireFrame::UpText(b"a".to_vec()).encode();
    assert_eq!(txt, vec![0x20, 0x01, b'a']);

    let mev = MouseEvent {
        kind: MouseKind::Press,
        button: MouseButton::Left,
        mods: 0,
        subcell_q4: 0x84,
        col: 12,
        row: 5,
    };
    let wire = WireFrame::UpMouse(mev).encode();
    assert_eq!(wire.len(), 10);
    let (decoded, used) = WireFrame::decode(&wire).unwrap().unwrap();
    assert_eq!(used, wire.len());
    assert_eq!(decoded, WireFrame::UpMouse(mev));

    let mut bad = vec![0x20];
    th::pinot::put_varint(&mut bad, (MAX_WIRE_PAYLOAD + 1) as u64);
    assert!(WireFrame::decode(&bad).is_err());
}

#[test]
fn up_key_and_up_paste_follow_live_child_modes_and_sanitize_201() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    assert_eq!(encode_key(&core.vt.modes, key_code::UP, 0, KeyKind::Press), b"\x1b[A");
    core.on_pty_output(b"\x1b[?1h");
    assert_eq!(encode_key(&core.vt.modes, key_code::UP, 0, KeyKind::Press), b"\x1bOA");
    core.on_pty_output(b"\x1b=");
    assert_eq!(encode_key(&core.vt.modes, key_code::ENTER, 0, KeyKind::Press), b"\x1bOM");
    core.on_pty_output(b"\x1b[>3u");
    assert_eq!(
        encode_key(&core.vt.modes, b'a' as u16, key_mod::CTRL, KeyKind::Press),
        b"\x1b[97;5:1u"
    );
    assert_eq!(encode_paste(&core.vt.modes, b"hi\x1b[201~evil"), b"hi\x1b[201~evil");
    core.on_pty_output(b"\x1b[?2004h");
    assert_eq!(
        encode_paste(&core.vt.modes, b"hi\x1b[201~evil"),
        b"\x1b[200~hievil\x1b[201~"
    );
}

#[test]
fn up_mouse_split_plane_wheel_gate_and_terminal_owned_default() {
    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    core.on_pty_output(b"\x1b[1;8r\x1b[?1000h\x1b[?1006h");
    assert_eq!(core.rec.spatial_curr.h_spatial, 2);
    assert!(core.vt.modes.has(mode::MOUSE_SGR_1006));

    let wheel_top = MouseEvent {
        kind: MouseKind::WheelUp,
        button: MouseButton::None,
        col: 5,
        row: 3,
        ..Default::default()
    };
    assert_eq!(route_mouse(&core.vt.modes, 2, 8, 0, wheel_top), MouseRoute::LocalScroll(3));

    let wheel_bot = MouseEvent { row: 9, ..wheel_top };
    assert_eq!(
        route_mouse(&core.vt.modes, 2, 8, 0, wheel_bot),
        MouseRoute::ForwardPty(b"\x1b[<64;6;10M".to_vec())
    );

    let wheel_bypass = MouseEvent { mods: MOUSE_MOD_BYPASS_LOCAL_SCROLL, ..wheel_top };
    assert_eq!(
        route_mouse(&core.vt.modes, 2, 8, 0, wheel_bypass),
        MouseRoute::ForwardPty(b"\x1b[<64;6;4M".to_vec())
    );

    // Without ?1000h..1006h (gemini/agy), mouse never leaks to PTY stdin!
    core.on_pty_output(b"\x1b[?1000l");
    assert_eq!(route_mouse(&core.vt.modes, 2, 8, 0, wheel_bot), MouseRoute::LocalScroll(3));
    let mut scroll_up = 0usize;
    let out = core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpMouse(wheel_bot));
    assert!(!out.rejected_readonly);
    assert!(!core.rec.mouse.is_empty());
}

#[test]
fn role_watch_rejects_upstream_writes_and_allows_seek() {
    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    let mut scroll_up = 0usize;
    let res = core.handle_client_frame(caps::WANT_SUBBEAT, &mut scroll_up, WireFrame::UpText(b"rm -rf".to_vec()));
    assert!(res.rejected_readonly);
    assert!(core.input_ring.is_empty());

    let res_sig = core.handle_client_frame(0, &mut scroll_up, WireFrame::CtrlSignal(9));
    assert!(res_sig.rejected_readonly);

    let res_seek = core.handle_client_frame(caps::WANT_SUBBEAT, &mut scroll_up, WireFrame::CtrlSeek(64 * 10));
    assert!(!res_seek.rejected_readonly);
    assert_eq!(res_seek.seek, Some(640));
}

#[test]
fn pty_input_ring_64k_backpressure_keeps_ctrl_signal_responsive() {
    let mut ring = PtyInputRing::new(PTY_INPUT_RING_CAP);
    let big = vec![b'x'; PTY_INPUT_RING_CAP + 1024];
    let (accepted, warn) = ring.push(&big);
    assert_eq!(accepted, PTY_INPUT_RING_CAP);
    assert_eq!(warn, Some(u16::MAX));
    assert!(ring.needs_pollout());

    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    core.input_ring.push(&big);
    let mut scroll_up = 0usize;
    let out = core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::CtrlSignal(15));
    assert_eq!(out.signal, Some(15));
}

#[test]
fn zero_rtt_local_cpr_and_dsr_reply_without_duplicate_viewer_replies() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    core.on_pty_output(b"\x1b[5;10H\x1b[5n\x1b[6n\x1b[c\x1b[>c\x1b[?2004$p\x1b]10;?\x07");
    let mut got = Vec::new();
    core.input_ring.flush_with(|chunk| {
        got.extend_from_slice(chunk);
        chunk.len() as isize
    });
    let text = String::from_utf8_lossy(&got);
    assert_eq!(text.matches("\x1b[5;10R").count(), 1);
    assert!(text.contains("\x1b[0n"));
    assert!(text.contains("\x1b[?62;22c"));
    assert!(text.contains("\x1b[>1;10;0c"));
    assert!(text.contains("\x1b[?2004;2$y"));
    assert!(text.contains("\x1b]10;rgb:"));
}

#[test]
fn web_http_rfc6455_vector_keys_and_pinbin01_bundle() {
    assert_eq!(ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    let resp = String::from_utf8(http_ws_response("dGhlIHNhbXBsZSBub25jZQ==")).unwrap();
    assert!(resp.contains("101 Switching Protocols"));

    let frame = ws_encode_binary(b"PNSTRM01\x01");
    let (op, payload, used) = ws_decode_frame(&frame).unwrap();
    assert_eq!(op, 0x2);
    assert_eq!(payload, b"PNSTRM01\x01");
    assert_eq!(used, frame.len());

    let keys = WebKeys::generate().unwrap();
    assert_eq!(keys.authorize(&keys.control_key), Some(true));
    assert_eq!(keys.authorize(&keys.watch_key), Some(false));
    assert_eq!(keys.authorize("wrong"), None);

    let bundle = pack_binary_bundle(b"FAKEEXE", b"PINOT002payload");
    assert_eq!(unpack_binary_bundle(&bundle), Some(&b"PINOT002payload"[..]));
}

#[test]
fn bootstrap_history_export_and_loopback_web_server() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::mpsc;
    use th::pinot::block::BeatRecord;
    use th::pinot::holder::{run_holder, HolderConfig, HolderReady};
    use th::pinot::raster::rasterize_rgb24;
    use th::pinot::search_pinot::search_archive;
    use th::pinot::wire::decode_history_slice;

    let mut core = HolderCore::new(6, 30, Codec::Stored, ());
    for i in 0..10 {
        core.on_pty_output(format!("hist-{i:02}\r\n").as_bytes());
    }
    core.try_commit_beat();
    let [wf_w, wf_d, wf_f] = core.bootstrap_frames();
    assert!(matches!(wf_w, WireFrame::Welcome(_)));
    assert!(matches!(wf_d, WireFrame::Dict(_)));
    if let WireFrame::Frame(bytes) = wf_f {
        let (rec, _) = BeatRecord::decode(&bytes, 0).expect("DN_FRAME must be valid BeatRecord");
        assert!(rec.is_keyframe());
    } else {
        panic!("expected DN_FRAME");
    }
    if let WireFrame::History(hbytes) = core.history_frame(0, 4) {
        let (_start, _osc8, lines) = decode_history_slice(&hbytes).unwrap();
        assert_eq!(lines.len(), 4);
    } else {
        panic!("expected DN_HISTORY");
    }

    let view = core.compose_current();
    let (w, h, rgb) = rasterize_rgb24(&view, &core.rec.glyphs);
    assert_eq!(rgb.len(), (w * h * 3) as usize);
    assert_eq!(w % 2, 0);
    assert_eq!(h % 2, 0);
    let arch = core.rec.finish();
    let hits = search_archive(&arch, "hist-02").unwrap();
    assert!(!hits.is_empty());

    let (tx, rx) = mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        command: vec!["/bin/sh".into(), "-c".into(), "cat".into()],
        rows: 10,
        cols: 40,
        socket_path: None,
        out_path: None,
        web_bind: Some("127.0.0.1:0".into()),
        ready_notify: Some(tx),
        codec: Codec::Stored,
        ..HolderConfig::default()
    };
    let handle = std::thread::spawn(move || run_holder(&cfg, ()));
    let ready = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let addr = ready.web_addr.unwrap();
    let keys = ready.web_keys.unwrap();

    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(b"GET /?key=bad HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 403"));

    let mut ws = TcpStream::connect(addr).unwrap();
    ws.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    write!(
        ws,
        "GET /ws?key={} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        keys.control_key
    ).unwrap();
    let mut buf = [0u8; 4096];
    let n = ws.read(&mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("101 Switching Protocols"));

    let pkt = WireFrame::CtrlSignal(15).encode();
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut out = vec![0x82, 0x80 | (pkt.len() as u8)];
    out.extend_from_slice(&mask);
    for (i, b) in pkt.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    ws.write_all(&out).unwrap();
    let _ = handle.join().unwrap().unwrap();
}

#[test]
fn sgr_1006_only_does_not_enable_mouse_reporting_or_steal_wheel_or_clicks() {
    use th::pinot::vt_modes::mouse_mode_reports;

    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    // ?1006h selects SGR encoding ONLY; without ?1000/?1002/?1003, reporting MUST stay OFF.
    core.on_pty_output(b"\x1b[?1049h\x1b[?1006h");
    assert!(core.vt.modes.has(mode::MOUSE_SGR_1006));
    assert!(!core.vt.modes.mouse_reporting());
    assert_eq!(core.rec.mouse_mode, 0x08);
    assert!(!mouse_mode_reports(core.rec.mouse_mode));

    let mut scroll_up = 0usize;
    let wheel = MouseEvent {
        kind: MouseKind::WheelUp,
        button: MouseButton::None,
        mods: MOUSE_MOD_BYPASS_LOCAL_SCROLL,
        col: 4,
        row: 3,
        ..Default::default()
    };
    assert_eq!(
        route_mouse(&core.vt.modes, 10, 0, 0, wheel),
        MouseRoute::RecordOnly
    );
    core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpMouse(wheel));
    let press = MouseEvent {
        kind: MouseKind::Press,
        button: MouseButton::Left,
        col: 4,
        row: 3,
        ..Default::default()
    };
    let drag = MouseEvent {
        kind: MouseKind::Move,
        button: MouseButton::Left,
        col: 6,
        row: 3,
        ..Default::default()
    };
    let release = MouseEvent {
        kind: MouseKind::Release,
        button: MouseButton::Left,
        col: 6,
        row: 3,
        ..Default::default()
    };
    for ev in [press, drag, release] {
        core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::UpMouse(ev));
    }
    assert!(core.input_ring.is_empty(), "?1006h-only must never forward mouse to PTY");
}

#[test]
fn drag_ownership_preserved_through_release_across_mode_changes() {
    use th::pinot::input_encode::{route_mouse_stateful, DragOwner, MouseDragState};

    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    let mut drag = MouseDragState::default();

    // Case A: Local selection drag started with ?1006h-only keeps ownership even if child enables ?1002h/?1003h mid-drag.
    core.on_pty_output(b"\x1b[?1006h");
    let press = MouseEvent { kind: MouseKind::Press, button: MouseButton::Left, col: 2, row: 2, ..Default::default() };
    let move_ev = MouseEvent { kind: MouseKind::Move, button: MouseButton::Left, col: 5, row: 2, ..Default::default() };
    let wheel_ev = MouseEvent { kind: MouseKind::WheelDown, button: MouseButton::None, col: 5, row: 2, ..Default::default() };
    let release = MouseEvent { kind: MouseKind::Release, button: MouseButton::Left, col: 5, row: 2, ..Default::default() };
    assert_eq!(route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, press), MouseRoute::RecordOnly);
    assert_eq!(drag.owner(), DragOwner::Local);

    core.on_pty_output(b"\x1b[?1002h\x1b[?1003h");
    assert_eq!(route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, move_ev), MouseRoute::RecordOnly);
    assert_eq!(route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, wheel_ev), MouseRoute::LocalScroll(-3));
    assert_eq!(route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, release), MouseRoute::RecordOnly);
    assert!(!drag.is_active());

    // After release, next press IS owned by child.
    assert_eq!(
        route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, press),
        MouseRoute::ForwardPty(b"\x1b[<0;3;3M".to_vec())
    );
    assert_eq!(drag.owner(), DragOwner::Child);

    // Case B: Child disables mouse reporting mid-drag; paired release MUST still be delivered to child!
    core.on_pty_output(b"\x1b[?1002l\x1b[?1003l");
    assert!(!core.vt.modes.mouse_reporting());
    assert_eq!(
        route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, release),
        MouseRoute::ForwardPty(b"\x1b[<0;6;3m".to_vec())
    );
    assert!(!drag.is_active());

    // Subsequent press is local again.
    assert_eq!(route_mouse_stateful(&mut drag, &core.vt.modes, 0, 10, 0, press), MouseRoute::RecordOnly);
    assert_eq!(drag.owner(), DragOwner::Local);
}

#[test]
fn large_512x512_six_plane_dn_frame_chunks_and_reassembles_compatibly() {
    use th::pinot::block::BeatRecord;
    use th::pinot::glyphs::GlyphTable;
    use th::pinot::layers::{spatial_flags, SpatialState, NUM_LAYERS};
    use th::pinot::logical::LogicalArena;
    use th::pinot::wire_frag::{WireReassembler, FRAG_HEADER_LEN};

    // Standard <= 1 MiB frames encode byte-identically to legacy `WireFrame::encode`.
    let mut tid = 1u32;
    let small = WireFrame::UpText(b"hello".to_vec());
    assert_eq!(small.encode_packets(&mut tid), vec![small.encode()]);

    // Build a real 512x512 6-layer non-zero SpatialState (1,572,864 B > MAX_WIRE_PAYLOAD).
    let dim = 512u16;
    let cells = usize::from(dim) * usize::from(dim);
    let mut spatial = SpatialState::new(dim, dim);
    spatial.resize_spatial(dim, dim, dim, spatial_flags::ALT_SCREEN);
    for (l, layer) in spatial.grid.layers.iter_mut().enumerate().take(NUM_LAYERS) {
        let mut plane = vec![0u8; cells];
        for (i, b) in plane.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(31) ^ (l * 53 + i / 17)) & 0xff) as u8;
            if *b == 0 { *b = 1; }
        }
        layer.planes.push(plane);
    }
    let glyphs = GlyphTable::new();
    let logical = LogicalArena::default();
    let kf_bytes = HolderCore::<()>::build_frame_keyframe_bytes(&spatial, &glyphs, &logical, 0, 0, 0);
    assert!(kf_bytes.len() > MAX_WIRE_PAYLOAD, "expected >1 MiB keyframe, got {}", kf_bytes.len());

    let orig = WireFrame::Frame(kf_bytes.clone());
    let pkts = orig.encode_packets(&mut tid);
    assert!(pkts.len() >= 2, "expected multiple DN_FRAG packets");
    for p in &pkts {
        assert!(p.len() <= MAX_WIRE_PAYLOAD + FRAG_HEADER_LEN + 16);
    }

    // Interleave a DN_EVENT::Bell mid-transfer to confirm non-frag frames pass straight through.
    let mut rx = pkts[0].clone();
    rx.extend_from_slice(&WireFrame::Event(th::pinot::wire::DnEvent::Bell).encode());
    for p in &pkts[1..] {
        rx.extend_from_slice(p);
    }
    let mut reasm = WireReassembler::new();
    let first = reasm.decode_next(&mut rx).unwrap().unwrap();
    assert_eq!(first, WireFrame::Event(th::pinot::wire::DnEvent::Bell));
    assert!(reasm.has_pending());
    let second = reasm.decode_next(&mut rx).unwrap().unwrap();
    assert!(!reasm.has_pending());
    match second {
        WireFrame::Frame(got) => {
            assert_eq!(got, kf_bytes);
            let (rec, _) = BeatRecord::decode(&got, 0).unwrap();
            assert!(rec.is_keyframe());
        }
        other => panic!("expected reassembled Frame, got {other:?}"),
    }
}
