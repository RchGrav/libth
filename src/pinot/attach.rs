//! Interactive raw-mode TTY & headless client for `pinotcord attach <sock>`.

use super::archive::PinotArchive;
use super::block::{BeatOp, BeatRecord};
use super::glyphs::GlyphSnapshot;
use super::mouse::{MouseButton, MouseEvent, MouseKind};
use super::player::PinotPlayer;
use super::pty_unix::{set_nonblocking, terminal_size};
use super::render_ansi::render_view_ansi;
use super::wire::{caps, encode_handshake, DnEvent, WireFrame};
use super::wire_frag::WireReassembler;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};

static WINCH_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn on_winch(_: libc::c_int) {
    WINCH_FLAG.store(true, Ordering::Relaxed);
}

struct RawTerm(Option<libc::termios>);

impl RawTerm {
    fn enter() -> Self {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                return Self(None);
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t);
            Self(Some(saved))
        }
    }
}

impl Drop for RawTerm {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            unsafe {
                let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved);
            }
        }
    }
}

pub fn run_attach(sock: &str, readonly: bool, headless: bool) -> Result<i32, String> {
    let mut stream = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    set_nonblocking(stream.as_raw_fd()).map_err(|e| e.to_string())?;
    let is_tty = !headless && unsafe { libc::isatty(libc::STDIN_FILENO) == 1 };
    let _raw = is_tty.then(RawTerm::enter);
    if is_tty {
        unsafe {
            libc::signal(libc::SIGWINCH, on_winch as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
        let _ = set_nonblocking(libc::STDIN_FILENO);
    }

    let cb = if readonly {
        caps::WANT_SUBBEAT
    } else {
        caps::ROLE_CONTROL | caps::WANT_SUBBEAT | caps::WANT_MOUSE_OVERLAY
    };
    stream.write_all(&encode_handshake(cb)).map_err(|e| e.to_string())?;

    let mut player = PinotPlayer::from_archive(PinotArchive::new(24, 80, super::Codec::Stored));
    let mut rx = Vec::new();
    let mut reasm = WireReassembler::new();
    let mut buf = [0u8; 8192];
    let mut exit_code = 0i32;

    loop {
        if WINCH_FLAG.swap(false, Ordering::Relaxed) && !readonly {
            let (rows, cols) = terminal_size();
            let req = WireFrame::CtrlResize { rows, cols, xpx: 0, ypx: 0 }.encode();
            let _ = stream.write_all(&req);
        }
        let mut fds = vec![libc::pollfd {
            fd: stream.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if is_tty && !readonly {
            fds.push(libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let pr = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if pr < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => rx.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            while let Ok(Some(wf)) = reasm.decode_next(&mut rx) {
                match wf {
                    WireFrame::Welcome(w) => {
                        player = PinotPlayer::from_archive(PinotArchive::new(w.rows, w.cols, super::Codec::Stored));
                        player.spatial.term_rows = w.rows;
                        player.spatial.term_cols = w.cols;
                        player.spatial.h_spatial = w.h_spatial;
                    }
                    WireFrame::Dict(bytes) => {
                        if let Some((snap, _)) = GlyphSnapshot::decode(&bytes) {
                            player.glyphs.restore_snapshot(&snap);
                        }
                    }
                    WireFrame::Frame(bytes) => {
                        if let Ok((rec, _)) = BeatRecord::decode(&bytes, 0) {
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
                                if is_tty {
                                    let view = player.compose_native();
                                    let ansi = render_view_ansi(&view, &player.glyphs, None);
                                    let _ = io::stdout().write_all(&ansi);
                                    let _ = io::stdout().flush();
                                }
                            }
                        }
                    }
                    WireFrame::Event(DnEvent::ChildExit(c)) => {
                        exit_code = c;
                        return Ok(exit_code);
                    }
                    _ => {}
                }
            }
        }
        if fds.len() > 1 && (fds[1].revents & libc::POLLIN) != 0 {
            let mut in_buf = [0u8; 1024];
            match io::stdin().read(&mut in_buf) {
                Ok(0) => break,
                Ok(n) => {
                    let slice = &in_buf[..n];
                    if slice.contains(&0x1d) {
                        break;
                    }
                    if let Some(ev) = parse_sgr_mouse(slice) {
                        let _ = stream.write_all(&WireFrame::UpMouse(ev).encode());
                    } else {
                        let _ = stream.write_all(&WireFrame::UpText(slice.to_vec()).encode());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }
    }
    Ok(exit_code)
}

fn parse_sgr_mouse(bytes: &[u8]) -> Option<MouseEvent> {
    let s = std::str::from_utf8(bytes).ok()?;
    let body = s.strip_prefix("\x1b[<")?;
    let (end_idx, release) = if let Some(i) = body.find('m') {
        (i, true)
    } else {
        (body.find('M')?, false)
    };
    let mut parts = body[..end_idx].split(';');
    let cb: u8 = parts.next()?.parse().ok()?;
    let cx: u16 = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);
    let cy: u16 = parts.next()?.parse::<u16>().ok()?.saturating_sub(1);
    let (kind, button) = if cb >= 64 {
        let k = match cb & 3 {
            0 => MouseKind::WheelUp,
            1 => MouseKind::WheelDown,
            2 => MouseKind::WheelLeft,
            _ => MouseKind::WheelRight,
        };
        (k, MouseButton::None)
    } else if (cb & 32) != 0 {
        let b = match cb & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => MouseButton::None,
        };
        (MouseKind::Move, b)
    } else {
        let b = match cb & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => MouseButton::None,
        };
        (if release { MouseKind::Release } else { MouseKind::Press }, b)
    };
    let mods = ((cb >> 2) & 1) | (((cb >> 3) & 1) << 1) | (((cb >> 4) & 1) << 2);
    Some(MouseEvent { kind, button, mods, subcell_q4: 0, col: cx, row: cy })
}
