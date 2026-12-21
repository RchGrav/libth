//! Standalone `pinotcord` CLI binary (Section 9).
//!
//! Subcommands:
//!   pinotcord                        Record current shell immediately (zero-arg)
//!   pinotcord record [-o FILE] [-s SOCK] [--codec stored|zstd] -- CMD...
//!   pinotcord attach <sock> [--readonly]
//!   pinotcord control <sock> resize <rows> <cols> | signal <num> | seek <beat> | live
//!   pinotcord inspect <file.pinot>
//!   pinotcord export <file.pinot> --html OUT | --binary OUT
//!   pinotcord web-keys

#[cfg(unix)]
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use th::pinot::archive::PinotArchive;
#[cfg(unix)]
use th::pinot::export::{export_html, pack_binary_bundle, unpack_binary_bundle};
#[cfg(unix)]
use th::pinot::holder::{run_holder, HolderConfig};
#[cfg(unix)]
use th::pinot::pty_unix::terminal_size;
#[cfg(unix)]
use th::pinot::web_http::WebKeys;
#[cfg(unix)]
use th::pinot::wire::{caps, decode_handshake, encode_handshake, WireFrame};
#[cfg(unix)]
use th::pinot::{Codec, Tick};

#[cfg(not(unix))]
fn main() {
    eprintln!("pinotcord requires a Unix platform.");
    std::process::exit(1);
}

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Auto-launch embedded PINBIN01 archive when renamed/exported as standalone binary.
    if args.is_empty() {
        if let Ok(exe) = std::env::current_exe() {
            if let Ok(bytes) = std::fs::read(exe) {
                if let Some(packed) = unpack_binary_bundle(&bytes) {
                    if let Ok(arch) = PinotArchive::decode(packed) {
                        println!(
                            "PINBIN01 embedded recording: {}x{}, {} blocks, {} beats",
                            arch.initial_cols,
                            arch.initial_rows,
                            arch.blocks.len(),
                            arch.total_beats
                        );
                        return;
                    }
                }
            }
        }
    }
    let code = run(&args).unwrap_or_else(|e| {
        eprintln!("pinotcord: {e}");
        1
    });
    std::process::exit(code);
}

#[cfg(unix)]
fn run(args: &[String]) -> Result<i32, String> {
    if args.is_empty() {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        return cmd_record(&["--".into(), shell]);
    }
    match args[0].as_str() {
        "record" => cmd_record(&args[1..]),
        "attach" => cmd_attach(&args[1..]),
        "control" => cmd_control(&args[1..]),
        "inspect" => cmd_inspect(&args[1..]),
        "export" => cmd_export(&args[1..]),
        "web-keys" => {
            let keys = WebKeys::generate().map_err(|e| e.to_string())?;
            println!("control_key={}", keys.control_key);
            println!("watch_key={}", keys.watch_key);
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            println!("usage: pinotcord [record|attach|control|inspect|export|web-keys]");
            Ok(0)
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

#[cfg(unix)]
fn cmd_record(args: &[String]) -> Result<i32, String> {
    let mut out_path: Option<PathBuf> = None;
    let mut socket_path: Option<PathBuf> = None;
    let mut codec = Codec::Zstd;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--out" if i + 1 < args.len() => {
                out_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "-s" | "--socket" if i + 1 < args.len() => {
                socket_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--codec" if i + 1 < args.len() => {
                codec = match args[i + 1].as_str() {
                    "stored" => Codec::Stored,
                    "zstd" => Codec::Zstd,
                    other => return Err(format!("invalid codec '{other}'")),
                };
                i += 2;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    let command: Vec<String> = if i < args.len() {
        args[i..].to_vec()
    } else {
        vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())]
    };
    let (rows, cols) = terminal_size();
    let cfg = HolderConfig {
        command,
        rows,
        cols,
        socket_path,
        out_path: out_path.clone(),
        codec,
    };
    let (code, rec) = run_holder(&cfg, ()).map_err(|e| e.to_string())?;
    if let Some(path) = out_path {
        let archive = rec.finish();
        let bytes = archive.encode().map_err(|e| format!("encode error: {e:?}"))?;
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    }
    Ok(code)
}

#[cfg(unix)]
fn cmd_attach(args: &[String]) -> Result<i32, String> {
    let sock = args.first().ok_or("attach requires <socket>")?;
    let readonly = args.iter().any(|a| a == "--readonly");
    let mut stream = UnixStream::connect(sock).map_err(|e| e.to_string())?;
    let cb = if readonly {
        caps::WANT_SUBBEAT
    } else {
        caps::ROLE_CONTROL | caps::WANT_SUBBEAT | caps::WANT_MOUSE_OVERLAY
    };
    stream.write_all(&encode_handshake(cb)).map_err(|e| e.to_string())?;
    let mut rx = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        rx.extend_from_slice(&buf[..n]);
        while let Ok(Some((frame, used))) = WireFrame::decode(&rx) {
            rx.drain(..used);
            if let WireFrame::Event(th::pinot::wire::DnEvent::ChildExit(c)) = frame {
                return Ok(c);
            }
        }
    }
    let _ = decode_handshake(&[]);
    Ok(0)
}

#[cfg(unix)]
fn cmd_control(args: &[String]) -> Result<i32, String> {
    if args.len() < 2 {
        return Err("usage: pinotcord control <sock> resize <r> <c> | signal <n> | seek <beat> | live".into());
    }
    let mut stream = UnixStream::connect(&args[0]).map_err(|e| e.to_string())?;
    stream
        .write_all(&encode_handshake(caps::ROLE_CONTROL))
        .map_err(|e| e.to_string())?;
    let frame = match args[1].as_str() {
        "resize" if args.len() >= 4 => WireFrame::CtrlResize {
            rows: args[2].parse().map_err(|_| "bad rows")?,
            cols: args[3].parse().map_err(|_| "bad cols")?,
            xpx: 0,
            ypx: 0,
        },
        "signal" if args.len() >= 3 => {
            WireFrame::CtrlSignal(args[2].parse().map_err(|_| "bad signal")?)
        }
        "seek" if args.len() >= 3 => {
            let beat: u64 = args[2].parse().map_err(|_| "bad beat")?;
            WireFrame::CtrlSeek(Tick::from_beat(beat).raw())
        }
        "live" => WireFrame::CtrlLive,
        _ => return Err("invalid control command".into()),
    };
    stream.write_all(&frame.encode()).map_err(|e| e.to_string())?;
    let _ = io::stdout().flush();
    Ok(0)
}

#[cfg(unix)]
fn cmd_inspect(args: &[String]) -> Result<i32, String> {
    let path = args.first().ok_or("inspect requires <file.pinot>")?;
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let arch = PinotArchive::decode(&bytes).map_err(|e| format!("decode error: {e:?}"))?;
    println!(
        "PINOT001 v1 codec={:?} size={}x{} blocks={} total_beats={} bytes={}",
        arch.codec, arch.initial_cols, arch.initial_rows, arch.blocks.len(), arch.total_beats, bytes.len()
    );
    Ok(0)
}

#[cfg(unix)]
fn cmd_export(args: &[String]) -> Result<i32, String> {
    if args.len() < 3 {
        return Err("usage: pinotcord export <file.pinot> --html <out> | --binary <out>".into());
    }
    let raw = std::fs::read(&args[0]).map_err(|e| e.to_string())?;
    let arch = PinotArchive::decode(&raw).map_err(|e| format!("decode error: {e:?}"))?;
    match args[1].as_str() {
        "--html" => {
            let html = export_html(&arch, &args[0]).map_err(|e| format!("export error: {e:?}"))?;
            std::fs::write(&args[2], html).map_err(|e| e.to_string())?;
            Ok(0)
        }
        "--binary" => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let exe_bytes = std::fs::read(exe).map_err(|e| e.to_string())?;
            let bundle = pack_binary_bundle(&exe_bytes, &raw);
            std::fs::write(&args[2], bundle).map_err(|e| e.to_string())?;
            Ok(0)
        }
        other => Err(format!("unknown export flag '{other}'")),
    }
}
