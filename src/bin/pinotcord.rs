//! Standalone `pinotcord` CLI binary (Section 9).
//!
//! Subcommands:
//!   pinotcord                        Record current shell immediately (zero-arg)
//!   pinotcord record [-o DIRECTORY] [-s SOCK] [--web ADDR:PORT] [--codec stored|zstd] -- CMD...
//!   pinotcord attach <sock> [--readonly] [--headless]
//!   pinotcord control <sock> resize <rows> <cols> | signal <num> | seek <beat> | live
//!   pinotcord inspect <directory | file.pinot>
//!   pinotcord export <directory | file.pinot> --html OUT | --mp4 OUT | --binary OUT
//!   pinotcord web-keys

#[cfg(unix)]
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use th::pinot::archive::PinotArchive;
#[cfg(unix)]
use th::pinot::attach::run_attach;
#[cfg(unix)]
use th::pinot::export::{export_html, export_mp4, pack_binary_bundle, unpack_binary_bundle};
#[cfg(unix)]
use th::pinot::holder::{run_holder, HolderConfig, HolderReady};
#[cfg(unix)]
use th::pinot::pty_unix::terminal_size;
#[cfg(unix)]
use th::pinot::search_pinot::{cat_archive, search_archive};
#[cfg(unix)]
use th::pinot::web_http::WebKeys;
#[cfg(unix)]
use th::pinot::wire::{caps, encode_handshake, WireFrame};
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
    // Auto-launch embedded PINBIN01 archive when exported as a standalone binary.
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(bytes) = std::fs::read(exe) {
            if let Some(packed) = unpack_binary_bundle(&bytes) {
                if let Ok(arch) = PinotArchive::decode(packed) {
                    let code = run_embedded(&arch, &args).unwrap_or_else(|e| {
                        eprintln!("pinotcord: {e}");
                        1
                    });
                    std::process::exit(code);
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
fn run_embedded(arch: &PinotArchive, args: &[String]) -> Result<i32, String> {
    if args.len() >= 2 && args[0] == "--search" {
        let hits = search_archive(arch, &args[1]).map_err(|e| format!("search error: {e:?}"))?;
        for h in hits {
            println!("[{}:{}] {}", h.source, h.beat_or_row, h.line);
        }
        return Ok(0);
    }
    if args.iter().any(|a| a == "--cat") {
        let text = cat_archive(arch).map_err(|e| format!("cat error: {e:?}"))?;
        print!("{text}");
        return Ok(0);
    }
    let text = cat_archive(arch).map_err(|e| format!("playback error: {e:?}"))?;
    print!("{text}");
    Ok(0)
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
        "repair" if args.len()==2 => {
            th::pinot::chunks::repair_chunks(std::path::Path::new(&args[1])).map_err(|e|e.to_string())?;
            Ok(0)
        }
        "inspect" => cmd_inspect(&args[1..]),
        "export" => cmd_export(&args[1..]),
        "web-keys" => {
            let keys = WebKeys::generate().map_err(|e| e.to_string())?;
            println!("control_key={}", keys.control_key);
            println!("watch_key={}", keys.watch_key);
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            println!("usage: pinotcord [record|attach|control|inspect|repair|export|web-keys]\nrecord -o DIR writes recording chunks. repair DIR repairs a stopped recording in place.");
            Ok(0)
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

#[cfg(unix)]
fn cmd_record(args: &[String]) -> Result<i32, String> {
    let mut out_path: Option<PathBuf> = None;
    let mut socket_path: Option<PathBuf> = None;
    let mut web_bind: Option<String> = None;
    let mut spool_dir: Option<PathBuf> = None;
    let mut orphan_ttl_ms: Option<u64> = None;
    let mut stdio_cord = false;
    let mut codec = Codec::Stored;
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
            "--web" if i + 1 < args.len() => {
                web_bind = Some(args[i + 1].clone());
                i += 2;
            }
            "--spool-dir" if i + 1 < args.len() => {
                spool_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--orphan-ttl" if i + 1 < args.len() => {
                orphan_ttl_ms = Some(args[i + 1].parse().map_err(|_| "invalid --orphan-ttl")?);
                i += 2;
            }
            "--stdio" => {
                stdio_cord = true;
                i += 1;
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
    let (tx, rx) = std::sync::mpsc::channel::<HolderReady>();
    let cfg = HolderConfig {
        command,
        rows,
        cols,
        socket_path,
        out_path,
        web_bind: web_bind.clone(),
        ready_notify: web_bind.as_ref().map(|_| tx),
        codec,
        stdio_cord,
        spool_dir,
        orphan_ttl_ms,
        wake_fd: None,
    };
    if web_bind.is_some() {
        std::thread::spawn(move || {
            if let Ok(ready) = rx.recv() {
                if let (Some(addr), Some(keys)) = (ready.web_addr, ready.web_keys) {
                    eprintln!("pinotcord web control: http://{addr}/?key={}", keys.control_key);
                    eprintln!("pinotcord web watch:   http://{addr}/?key={}", keys.watch_key);
                }
            }
        });
    }
    let (code, _) = run_holder(&cfg, ()).map_err(|e| e.to_string())?;
    Ok(code)
}

#[cfg(unix)]
fn cmd_attach(args: &[String]) -> Result<i32, String> {
    let sock = args.first().ok_or("attach requires <socket>")?;
    let readonly = args.iter().any(|a| a == "--readonly");
    let headless = args.iter().any(|a| a == "--headless");
    run_attach(sock, readonly, headless)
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
    let path = args.first().ok_or("inspect requires <directory | file.pinot>")?;
    let (arch,size) = th::pinot::chunks::open(std::path::Path::new(&path)).map_err(|e|e.to_string())?;
    println!(
        "PINOT002 v{} codec={:?} size={}x{} blocks={} total_beats={} logical_lines={} h_spatial={} bytes={}",
        arch.version,
        arch.codec,
        arch.initial_cols,
        arch.initial_rows,
        arch.blocks.len(),
        arch.total_beats,
        arch.logical.scoped_count(),
        arch.blocks.last().map_or(0, |b| b.initial_h_spatial),
        size
    );
    Ok(0)
}

#[cfg(unix)]
fn cmd_export(args: &[String]) -> Result<i32, String> {
    if args.len() < 3 {
        return Err("usage: pinotcord export <directory | file.pinot> --html <out> | --mp4 <out> | --binary <out>".into());
    }
    let (arch,_)=th::pinot::chunks::open(std::path::Path::new(&args[0])).map_err(|e|e.to_string())?;
    match args[1].as_str() {
        "--html" => {
            let html = export_html(&arch, &args[0]).map_err(|e| format!("export error: {e:?}"))?;
            std::fs::write(&args[2], html).map_err(|e| e.to_string())?;
            Ok(0)
        }
        "--mp4" => {
            export_mp4(&arch, std::path::Path::new(&args[2]))?;
            Ok(0)
        }
        "--binary" => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let exe_bytes = std::fs::read(exe).map_err(|e| e.to_string())?;
            let raw=arch.encode().map_err(|e|format!("archive error {e:?}"))?;
            let bundle = pack_binary_bundle(&exe_bytes, &raw);
            std::fs::write(&args[2], bundle).map_err(|e| e.to_string())?;
            Ok(0)
        }
        other => Err(format!("unknown export flag '{other}'")),
    }
}
