//! Section 8 `PNSTRM01` bidirectional PTY wire protocol & return channel tests.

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
fn handshake_and_wire_sizes_match_section_8() {
    let hs = encode_handshake(caps::ROLE_CONTROL | caps::WANT_SUBBEAT);
    assert_eq!(&hs[..8], b"PNSTRM01");
    assert_eq!(decode_handshake(&hs).unwrap(), Some(caps::ROLE_CONTROL | caps::WANT_SUBBEAT));
    assert!(decode_handshake(b"THREC006!").is_err());

    // Single ASCII keystroke on UP_TEXT = 3 bytes (tag + len + ch).
    let txt = WireFrame::UpText(b"a".to_vec()).encode();
    assert_eq!(txt, vec![0x20, 0x01, b'a']);

    // UP_MOUSE fixed 8B payload (+ 2B envelope = 10B total).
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

    // Reject oversized packet > 1 MiB.
    let mut bad = vec![0x20];
    th::pinot::put_varint(&mut bad, (MAX_WIRE_PAYLOAD + 1) as u64);
    assert!(WireFrame::decode(&bad).is_err());
}

#[test]
fn up_key_and_up_paste_follow_live_child_modes_and_sanitize_201() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    // Default cursor keys -> CSI A.
    assert_eq!(encode_key(&core.vt.modes, key_code::UP, 0, KeyKind::Press), b"\x1b[A");
    // Enable DECCKM (?1h) -> SS3 A.
    core.on_pty_output(b"\x1b[?1h");
    assert_eq!(encode_key(&core.vt.modes, key_code::UP, 0, KeyKind::Press), b"\x1bOA");
    // Enable DECKPAM -> Enter emits \x1bOM.
    core.on_pty_output(b"\x1b=");
    assert_eq!(encode_key(&core.vt.modes, key_code::ENTER, 0, KeyKind::Press), b"\x1bOM");
    // Enable Kitty keyboard flags=3 -> Ctrl+A emits CSI 97;5:1u.
    core.on_pty_output(b"\x1b[>3u");
    assert_eq!(
        encode_key(&core.vt.modes, b'a' as u16, key_mod::CTRL, KeyKind::Press),
        b"\x1b[97;5:1u"
    );
    // Bracketed paste ?2004h wraps & strips embedded \x1b[201~.
    assert_eq!(encode_paste(&core.vt.modes, b"hi\x1b[201~evil"), b"hi\x1b[201~evil");
    core.on_pty_output(b"\x1b[?2004h");
    assert_eq!(
        encode_paste(&core.vt.modes, b"hi\x1b[201~evil"),
        b"\x1b[200~hievil\x1b[201~"
    );
}

#[test]
fn up_mouse_three_way_routing_wheel_gate_and_sgr() {
    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    // Hybrid-Composer footer=2 (H=8) + SGR mouse reporting (?1000h ?1006h).
    core.on_pty_output(b"\x1b[1;8r\x1b[?1000h\x1b[?1006h");
    assert_eq!(core.rec.footer_rows, 2);
    assert!(core.vt.modes.has(mode::MOUSE_SGR_1006));

    // Wheel over transcript row 3 (< H=8) scrolls local PRIMARY_HISTORY.
    let wheel_top = MouseEvent {
        kind: MouseKind::WheelUp,
        button: MouseButton::None,
        col: 5,
        row: 3,
        ..Default::default()
    };
    assert_eq!(route_mouse(&core.vt.modes, 10, 2, 0, wheel_top), MouseRoute::LocalScroll(3));

    // Wheel over footer row 9 (>= H=8) at scroll_up==0 forwards SGR to child.
    let wheel_bot = MouseEvent { row: 9, ..wheel_top };
    assert_eq!(
        route_mouse(&core.vt.modes, 10, 2, 0, wheel_bot),
        MouseRoute::ForwardPty(b"\x1b[<64;6;10M".to_vec())
    );

    // BypassLocalScroll forces SGR even over transcript.
    let wheel_bypass = MouseEvent { mods: MOUSE_MOD_BYPASS_LOCAL_SCROLL, ..wheel_top };
    assert_eq!(
        route_mouse(&core.vt.modes, 10, 2, 0, wheel_bypass),
        MouseRoute::ForwardPty(b"\x1b[<64;6;4M".to_vec())
    );

    // Holder records mouse even when mouse reporting is off.
    core.on_pty_output(b"\x1b[?1000l");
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

    // OOB CTRL_SIGNAL bypasses the full input ring immediately!
    let mut core = HolderCore::new(10, 40, Codec::Stored, ());
    core.input_ring.push(&big);
    let mut scroll_up = 0usize;
    let out = core.handle_client_frame(caps::ROLE_CONTROL, &mut scroll_up, WireFrame::CtrlSignal(15));
    assert_eq!(out.signal, Some(15));
}

#[test]
fn zero_rtt_local_cpr_and_dsr_reply_without_duplicate_viewer_replies() {
    let mut core = HolderCore::new(24, 80, Codec::Stored, ());
    // Move cursor to row 5, col 10 (1-based) and emit DSR 5n, CPR 6n, DA1, DA2, DECRQM, OSC 10/11.
    core.on_pty_output(b"\x1b[5;10H\x1b[5n\x1b[6n\x1b[c\x1b[>c\x1b[?2004$p\x1b]10;?\x07");
    let mut got = Vec::new();
    core.input_ring.flush_with(|chunk| {
        got.extend_from_slice(chunk);
        chunk.len() as isize
    });
    let text = String::from_utf8_lossy(&got);
    // Exactly one CPR reply even when multiple viewers attach.
    assert_eq!(text.matches("\x1b[5;10R").count(), 1);
    assert!(text.contains("\x1b[0n"));
    assert!(text.contains("\x1b[?62;22c"));
    assert!(text.contains("\x1b[>1;10;0c"));
    assert!(text.contains("\x1b[?2004;2$y"));
    assert!(text.contains("\x1b]10;rgb:"));
}

#[test]
fn web_http_rfc6455_vector_keys_and_pinbin01_bundle() {
    // RFC 6455 canonical handshake vector.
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

    let bundle = pack_binary_bundle(b"FAKEEXE", b"PINOT001payload");
    assert_eq!(unpack_binary_bundle(&bundle), Some(&b"PINOT001payload"[..]));
}
