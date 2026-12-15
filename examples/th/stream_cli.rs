//! `th attach` / `th stream`: connects the local terminal to a live `THSTRM06`
//! Unix domain socket or TCP stream (such as `th rec --stream` or
//! `backmux --stream-compositor`), rendering Format 6 deltas in real time and
//! forwarding keyboard, SGR mouse, and `SIGWINCH` resizes upstream.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use th::rec::stream::{
    decode_packet, encode_packet, ClientHello, InputEvent, KeyModifiers, MouseButton, MouseEvent,
    MouseKind, StreamClient, StreamPacket, TerminalRenderer, STREAM_MAGIC,
};

use crate::pty;

const USAGE: &str = "usage: th attach [options] <UNIX_PATH | HOST:PORT>

Attaches your terminal to a live Format 6 (THSTRM06) stream with input backchannel.
  --readonly          Observe stream without sending keyboard/mouse/resize control
  --save FILE.th5     Archive sealed Format 6 chunks locally while watching
  --cat               Print final screen lines to stdout when the stream ends";

enum Conn {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Conn {
    fn connect(addr: &str) -> Result<Self, String> {
        let clean = addr.strip_prefix("unix:").unwrap_or(addr);
        if addr.starts_with("unix:") || clean.contains('/') || clean.ends_with(".sock") {
            let s = UnixStream::connect(clean).map_err(|e| format!("connect {clean}: {e}"))?;
            s.set_nonblocking(true).map_err(|e| e.to_string())?;
            Ok(Self::Unix(s))
        } else {
            let s = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
            let _ = s.set_nodelay(true);
            s.set_nonblocking(true).map_err(|e| e.to_string())?;
            Ok(Self::Tcp(s))
        }
    }
    fn fd(&self) -> i32 {
        match self {
            Self::Unix(s) => s.as_raw_fd(),
            Self::Tcp(s) => s.as_raw_fd(),
        }
    }
    fn read_nb(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
    fn write_all_nb(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.write_all(bytes),
            Self::Tcp(s) => s.write_all(bytes),
        }
    }
}

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut readonly = false;
    let mut cat_end = false;
    let mut save_path: Option<PathBuf> = None;
    let mut addr: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(0); }
            "--readonly" => readonly = true,
            "--cat" => cat_end = true,
            "--save" => { i += 1; save_path = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            s if s.starts_with('-') => return Err(format!("unknown flag '{s}'\n\n{USAGE}")),
            s if addr.is_none() => addr = Some(s.to_string()),
            _ => return Err(USAGE.into()),
        }
        i += 1;
    }
    let addr = addr.ok_or(USAGE)?;
    let mut conn = Conn::connect(&addr)?;
    let (rows, cols) = pty::size().unwrap_or((24, 80));

    let mut hello = Vec::from(STREAM_MAGIC);
    hello.extend_from_slice(
        &encode_packet(
            &StreamPacket::ClientHello(ClientHello { want_bootstrap: true, readonly, rows, cols }),
            None,
        )
        .map_err(|e| format!("{e:?}"))?,
    );
    conn.write_all_nb(&hello).map_err(|e| format!("handshake failed: {e}"))?;

    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1 };
    let _raw = pty::Raw::enter();
    if is_tty {
        pty::write_all(1, b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[2J");
    }
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.0 {
                pty::write_all(1, b"\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?25h\x1b[0m\x1b[?1049l");
            }
        }
    }
    let _guard = Guard(is_tty);

    let mut client = StreamClient::new(rows, cols);
    let mut archive_armed = false;
    let mut renderer = TerminalRenderer::new();
    let mut rx = Vec::with_capacity(65536);
    let mut buf = [0u8; 32768];
    let mut exit_code = 0;

    loop {
        let mut pfds = [
            libc::pollfd { fd: conn.fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: if is_tty && !readonly { 0 } else { -1 }, events: libc::POLLIN, revents: 0 },
        ];
        unsafe { libc::poll(pfds.as_mut_ptr(), 2, 250) };

        if !readonly && pty::RESIZED.swap(false, Ordering::Relaxed) {
            if let Some((r, c)) = pty::size() {
                if let Ok(p) = encode_packet(&StreamPacket::Input(InputEvent::Resize { rows: r, cols: c }), None) {
                    let _ = conn.write_all_nb(&p);
                }
                renderer = TerminalRenderer::new();
            }
        }

        if pfds[1].revents & libc::POLLIN != 0 {
            let n = pty::read(0, &mut buf);
            if n > 0 {
                let slice = &buf[..n as usize];
                // Ctrl-] detaches cleanly from a live stream (like telnet/virsh).
                if slice.contains(&0x1d) {
                    break;
                }
                for ev in parse_backchannel_events(slice) {
                    if let Ok(p) = encode_packet(&StreamPacket::Input(ev), None) {
                        if conn.write_all_nb(&p).is_err() {
                            return Ok(exit_code);
                        }
                    }
                }
            }
        }

        if pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match conn.read_nb(&mut buf) {
                Ok(0) => break,
                Ok(n) => rx.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
            let mut updated = false;
            loop {
                if rx.starts_with(STREAM_MAGIC) {
                    rx.drain(..8);
                } else if !rx.is_empty() && STREAM_MAGIC.starts_with(&rx) {
                    break;
                }
                match decode_packet(&rx) {
                    Ok((pkt, used)) => {
                        rx.drain(..used);
                        if let StreamPacket::End { exit_code: code, .. } = pkt {
                            exit_code = code;
                            let _ = client.apply(pkt);
                            if cat_end {
                                dump_client_plain(&client);
                            }
                            return Ok(exit_code);
                        }
                        client.apply(pkt).map_err(|e| format!("stream decode error: {e:?}"))?;
                        if !archive_armed {
                            if let (Some(ref sp), Some(h)) = (&save_path, client.hello()) {
                                client
                                    .enable_archive(sp, h.origin_ns, 9)
                                    .map_err(|e| format!("archive init {}: {e:?}", sp.display()))?;
                                archive_armed = true;
                            }
                        }
                        updated = true;
                    }
                    Err(th::Error::Eof) => break,
                    Err(e) => return Err(format!("corrupt stream packet: {e:?}")),
                }
            }
            if updated && is_tty {
                let mut out = Vec::new();
                renderer.render_frame(client.frame(), client.glyphs(), &mut out);
                pty::write_all(1, &out);
            }
        }
    }
    if cat_end {
        dump_client_plain(&client);
    }
    Ok(exit_code)
}

fn dump_client_plain(client: &StreamClient) {
    let mut st = th::state::State::new(1, 1).unwrap();
    if client.fill_state(&mut st).is_ok() {
        let (cols, rows) = st.dims();
        let buf = st.active_buffer();
        for r in 0..rows {
            let mut line = String::new();
            for c in 0..cols {
                if let Ok(cell) = st.cell(buf, r, c) {
                    if cell.role == th::cell::ROLE_CONTINUATION {
                        continue;
                    }
                    if cell.text.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(&String::from_utf8_lossy(&cell.text));
                    }
                }
            }
            println!("{}", line.trim_end());
        }
    }
}

fn parse_backchannel_events(mut b: &[u8]) -> Vec<InputEvent> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if b.starts_with(b"\x1b[<") {
            if let Some(end_off) = b[3..].iter().position(|&c| c == b'M' || c == b'm') {
                let release = b[3 + end_off] == b'm';
                if let Ok(s) = std::str::from_utf8(&b[3..3 + end_off]) {
                    let mut it = s.split(';');
                    if let (Some(cb), Some(cx), Some(cy)) = (
                        it.next().and_then(|v| v.parse::<u16>().ok()),
                        it.next().and_then(|v| v.parse::<u16>().ok()),
                        it.next().and_then(|v| v.parse::<u16>().ok()),
                    ) {
                        let mods = KeyModifiers {
                            shift: cb & 4 != 0,
                            alt: cb & 8 != 0,
                            ctrl: cb & 16 != 0,
                        };
                        let btn = match cb & 3 {
                            1 => MouseButton::Middle,
                            2 => MouseButton::Right,
                            _ => MouseButton::Left,
                        };
                        let kind = if cb & 64 != 0 {
                            if cb & 1 != 0 { MouseKind::WheelDown } else { MouseKind::WheelUp }
                        } else if release {
                            MouseKind::Release(btn)
                        } else if cb & 32 != 0 {
                            MouseKind::Drag(btn)
                        } else {
                            MouseKind::Press(btn)
                        };
                        out.push(InputEvent::Mouse(MouseEvent {
                            kind,
                            col: cx.saturating_sub(1),
                            row: cy.saturating_sub(1),
                            mods,
                        }));
                        b = &b[3 + end_off + 1..];
                        continue;
                    }
                }
            }
        }
        // Forward remaining VT bytes directly so every CSI / UTF-8 sequence works losslessly.
        let next_sgr = b[1..].windows(3).position(|w| w == b"\x1b[<").map_or(b.len(), |p| 1 + p);
        out.push(InputEvent::Raw(b[..next_sgr].to_vec()));
        b = &b[next_sgr..];
    }
    out
}
