//! Live Pinot v7 (`PNSTRM02`) stream & backchannel probe client (`stream_probe`).

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use th::pinot::archive::PinotArchive;
use th::pinot::block::{BeatOp, BeatRecord};
use th::pinot::glyphs::GlyphSnapshot;
use th::pinot::mouse::{MouseButton, MouseEvent, MouseKind};
use th::pinot::player::PinotPlayer;
use th::pinot::search_pinot::dump_view_text;
use th::pinot::wire::{caps, encode_handshake, DnEvent, WireFrame};
use th::pinot::wire_frag::WireReassembler;
use th::pinot::Codec;

const USAGE: &str = "usage: stream_probe <SOCKET> [--send TEXT] [--enter] [--click COL,ROW]
                    [--wheel-up COL,ROW] [--resize COLS,ROWS] [--wait SUBSTR] [--timeout-ms MS]";

fn main() {
    if let Err(e) = run() {
        eprintln!("stream_probe: {e}");
        std::process::exit(1);
    }
}

fn parse_pair(s: &str) -> Result<(u16, u16), String> {
    let (a, b) = s.split_once(',').ok_or(USAGE)?;
    Ok((a.parse().map_err(|_| USAGE)?, b.parse().map_err(|_| USAGE)?))
}

fn screen_text(player: &mut PinotPlayer) -> String {
    dump_view_text(&player.compose_native(), &player.glyphs)
}

fn apply_frame(player: &mut PinotPlayer, bytes: &[u8]) {
    if let Ok((rec, _)) = BeatRecord::decode(bytes, 0) {
        let kf_lines = rec.ops.iter().find_map(|op| match op {
            BeatOp::LogicalAppend(ls) if rec.is_keyframe() => Some(ls.clone()),
            _ => None,
        });
        if player.apply_forward(&rec).is_ok() {
            if let (Some(kf), Some(ls)) = (&rec.keyframe, kf_lines) {
                let start = (kf.logical_line_head as usize).saturating_sub(ls.len());
                for (i, l) in ls.into_iter().enumerate() {
                    player.line_overlay.insert(start + i, l);
                }
            }
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let sock_path = args.next().ok_or(USAGE)?;
    if sock_path == "-h" || sock_path == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut actions: Vec<WireFrame> = Vec::new();
    let mut wait_substr: Option<String> = None;
    let mut timeout_ms = 5000u64;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--send" => actions.push(WireFrame::UpText(args.next().ok_or(USAGE)?.into_bytes())),
            "--enter" => actions.push(WireFrame::UpText(b"\r".to_vec())),
            "--click" => {
                let (col, row) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(WireFrame::UpMouse(MouseEvent {
                    kind: MouseKind::Press, button: MouseButton::Left, mods: 0, subcell_q4: 0, col, row,
                }));
                actions.push(WireFrame::UpMouse(MouseEvent {
                    kind: MouseKind::Release, button: MouseButton::Left, mods: 0, subcell_q4: 0, col, row,
                }));
            }
            "--wheel-up" => {
                let (col, row) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(WireFrame::UpMouse(MouseEvent {
                    kind: MouseKind::WheelUp, button: MouseButton::None, mods: 0, subcell_q4: 0, col, row,
                }));
            }
            "--resize" => {
                let (cols, rows) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(WireFrame::CtrlResize { rows, cols, xpx: 0, ypx: 0 });
            }
            "--wait" => wait_substr = Some(args.next().ok_or(USAGE)?),
            "--timeout-ms" => timeout_ms = args.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?,
            "--save" => { let _ = args.next(); }
            _ => return Err(format!("unknown flag `{a}`\n{USAGE}")),
        }
    }

    let mut stream = UnixStream::connect(&sock_path).map_err(|e| format!("connect {sock_path}: {e}"))?;
    let cb = if actions.is_empty() {
        caps::WANT_SUBBEAT | caps::WANT_TIMED_FRAMES
    } else {
        caps::ROLE_CONTROL | caps::WANT_SUBBEAT | caps::WANT_MOUSE_OVERLAY | caps::WANT_TIMED_FRAMES
    };
    stream.write_all(&encode_handshake(cb)).map_err(|e| e.to_string())?;

    let mut player = PinotPlayer::from_archive(PinotArchive::new(24, 80, Codec::Stored));
    let mut rx = Vec::new();
    let mut reasm = WireReassembler::new();
    let mut tmp = [0u8; 8192];
    let mut got_bootstrap = false;
    let mut sent_actions = false;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    loop {
        if got_bootstrap && !sent_actions {
            for wf in actions.drain(..) {
                stream.write_all(&wf.encode()).map_err(|e| e.to_string())?;
            }
            sent_actions = true;
        }
        if got_bootstrap && sent_actions {
            if let Some(ref want) = wait_substr {
                if screen_text(&mut player).contains(want) {
                    break;
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            if let Some(ref want) = wait_substr {
                return Err(format!("timed out waiting for `{want}`;\n{}", screen_text(&mut player)));
            }
            break;
        }
        stream.set_read_timeout(Some(deadline.saturating_duration_since(now).max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => rx.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => continue,
            Err(e) => return Err(format!("read: {e}")),
        }
        while let Ok(Some(raw)) = WireFrame::decode(&rx) {
            let (wf, used) = raw;
            rx.drain(..used);
            let Ok(Some(wf)) = reasm.feed_frame(wf) else { continue };
            match wf {
                WireFrame::Welcome(w) => {
                    player = PinotPlayer::from_archive(PinotArchive::new(w.rows, w.cols, Codec::Stored));
                    player.spatial.term_rows = w.rows;
                    player.spatial.term_cols = w.cols;
                    player.spatial.h_spatial = w.h_spatial;
                }
                WireFrame::Dict(b) => {
                    if let Some((snap, _)) = GlyphSnapshot::decode(&b) {
                        player.glyphs.restore_snapshot(&snap);
                    }
                }
                WireFrame::Frame(b) => {
                    apply_frame(&mut player, &b);
                    got_bootstrap = true;
                }
                WireFrame::TimedFrame { dict_bytes, frame_bytes, .. } => {
                    if !dict_bytes.is_empty() {
                        if let Some((snap, _)) = GlyphSnapshot::decode(&dict_bytes) {
                            player.glyphs.restore_snapshot(&snap);
                        }
                    }
                    apply_frame(&mut player, &frame_bytes);
                    got_bootstrap = true;
                }
                WireFrame::Event(DnEvent::ChildExit(_)) => {
                    let cols = player.spatial.term_cols;
                    let rows = player.spatial.term_rows;
                    println!("# {cols}x{rows} caps=0x{cb:x}");
                    print!("{}", screen_text(&mut player));
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    if let Some(ref want) = wait_substr {
        if !screen_text(&mut player).contains(want) {
            return Err(format!("stream ended waiting for `{want}`;\n{}", screen_text(&mut player)));
        }
    }
    println!("# {}x{} caps=0x{cb:x}", player.spatial.term_cols, player.spatial.term_rows);
    print!("{}", screen_text(&mut player));
    Ok(())
}
