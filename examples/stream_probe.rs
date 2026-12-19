//! Live Format 6 stream & backchannel probe client (`stream_probe`).
//!
//! Connects to a `StreamHost` Unix domain socket (such as `backmux shell --stream-compositor`),
//! receives `ServerHello`, `Bootstrap`, and live `TailDelta` packets, optionally sends
//! keyboard, mouse, and resize events over the backchannel, waits for a substring on the
//! remote screen, and prints the reconstructed live screen.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use th::rec::stream::{
    parse_terminal_input, read_packet, write_packet, ClientHello, InputEvent, KeyModifiers,
    MouseButton, MouseEvent, MouseKind, StreamClient, StreamPacket,
};

const USAGE: &str = "usage: stream_probe <SOCKET> [--send TEXT] [--click COL,ROW] [--wheel-up COL,ROW]
                    [--resize COLS,ROWS] [--wait SUBSTR] [--timeout-ms MS] [--save FILE.th6]";

fn main() {
    if let Err(e) = run() {
        eprintln!("stream_probe: {e}");
        std::process::exit(1);
    }
}

fn parse_pair(s: &str) -> Result<(u16, u16), String> {
    let mut it = s.split(',');
    let a: u16 = it.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
    let b: u16 = it.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
    Ok((a, b))
}

fn screen_text(client: &StreamClient) -> String {
    let f = client.frame();
    let g = client.glyphs();
    let s = usize::from(f.active);
    let mut out = String::new();
    for r in 0..f.rows {
        let mut line = String::new();
        let mut skip = false;
        for c in 0..f.cols {
            if skip {
                skip = false;
                continue;
            }
            let cell = f.screens[s].cell(f.index(r, c));
            let txt = g.text(cell[0]).unwrap_or(&[]);
            if txt.is_empty() {
                line.push(' ');
            } else if let Ok(st) = std::str::from_utf8(txt) {
                line.push_str(st);
            }
            if ((cell[3] >> 12) & 3) == 2 && cell[0] != 0 {
                skip = true;
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let sock_path = args.next().ok_or(USAGE)?;
    if sock_path == "-h" || sock_path == "--help" {
        println!("{USAGE}");
        return Ok(());
    }

    let mut actions: Vec<InputEvent> = Vec::new();
    let mut wait_substr: Option<String> = None;
    let mut timeout_ms = 5000u64;
    let mut save_path: Option<PathBuf> = None;

    while let Some(a) = args.next() {
        match a.as_str() {
            "--send" => {
                let text = args.next().ok_or(USAGE)?;
                actions.extend(parse_terminal_input(text.as_bytes()));
            }
            "--enter" => {
                actions.extend(parse_terminal_input(b"\r"));
            }
            "--click" => {
                let (col, row) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(InputEvent::Mouse(MouseEvent {
                    kind: MouseKind::Press(MouseButton::Left),
                    col,
                    row,
                    mods: KeyModifiers::default(),
                }));
                actions.push(InputEvent::Mouse(MouseEvent {
                    kind: MouseKind::Release(MouseButton::Left),
                    col,
                    row,
                    mods: KeyModifiers::default(),
                }));
            }
            "--wheel-up" => {
                let (col, row) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(InputEvent::Mouse(MouseEvent {
                    kind: MouseKind::WheelUp,
                    col,
                    row,
                    mods: KeyModifiers::default(),
                }));
            }
            "--resize" => {
                let (cols, rows) = parse_pair(&args.next().ok_or(USAGE)?)?;
                actions.push(InputEvent::Resize { rows, cols });
            }
            "--wait" => wait_substr = Some(args.next().ok_or(USAGE)?),
            "--timeout-ms" => timeout_ms = args.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?,
            "--save" => save_path = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            _ => return Err(format!("unknown flag `{a}`\n{USAGE}")),
        }
    }

    let mut stream = UnixStream::connect(&sock_path)
        .map_err(|e| format!("connect {sock_path}: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_millis(timeout_ms.max(1))))
        .map_err(|e| e.to_string())?;

    stream.write_all(th::rec::stream::STREAM_MAGIC).map_err(|e| e.to_string())?;
    write_packet(
        &mut stream,
        &StreamPacket::ClientHello(ClientHello {
            want_bootstrap: true,
            readonly: actions.is_empty(),
            rows: 24,
            cols: 80,
        }),
        None,
    )
    .map_err(|e| format!("send ClientHello: {e:?}"))?;

    let mut client = StreamClient::new(24, 80);
    // Receive ServerHello + initial Bootstrap
    for _ in 0..2 {
        let pkt = read_packet(&mut stream).map_err(|e| format!("handshake read: {e:?}"))?;
        if let (Some(ref p), StreamPacket::ServerHello(ref h)) = (&save_path, &pkt) {
            client
                .enable_archive(p, h.origin_ns, 3)
                .map_err(|e| format!("enable archive: {e:?}"))?;
        }
        client.apply(pkt).map_err(|e| format!("apply handshake: {e:?}"))?;
    }

    for ev in actions {
        write_packet(&mut stream, &StreamPacket::Input(ev), None)
            .map_err(|e| format!("send input: {e:?}"))?;
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if let Some(ref want) = wait_substr {
            if screen_text(&client).contains(want) {
                break;
            }
        }
        if Instant::now() >= deadline {
            if let Some(ref want) = wait_substr {
                return Err(format!("timed out waiting for `{want}`;\n{}", screen_text(&client)));
            }
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        match read_packet(&mut stream) {
            Ok(pkt) => {
                client.apply(pkt).map_err(|e| format!("apply: {e:?}"))?;
                if client.ended().is_some() {
                    break;
                }
            }
            Err(th::Error::Io | th::Error::Eof) => break,
            Err(e) => return Err(format!("read packet: {e:?}")),
        }
    }

    if let Some(want) = wait_substr {
        if !screen_text(&client).contains(&want) {
            return Err(format!("stream ended or timed out waiting for `{want}`\n{}", screen_text(&client)));
        }
    }
    let f = client.frame();
    let caps = client.hello().map_or(0, |h| h.capabilities);
    println!("# {}x{} caps=0x{:x}", f.cols, f.rows, caps);
    print!("{}", screen_text(&client));
    Ok(())
}
