//! `th`: Format 6 standalone terminal recorder, native Rust TUI player, live
//! streaming client, inspector, demo generator, and HTML / standalone-binary exporter.
//!
//! Also acts as the self-contained standalone binary runner: when a `.th6` file
//! (raw `cat th session.th6 > demo`) or a `THBIN006` trailer (`th export --binary`)
//! is appended onto this executable, running the binary plays its embedded recording!

#[cfg(unix)]
#[allow(dead_code)]
#[path = "../threc/pty.rs"]
mod pty;
#[cfg(unix)]
#[path = "../threc/term.rs"]
mod term;

#[cfg(unix)]
mod demo;
#[cfg(unix)]
mod export;
#[cfg(unix)]
mod inspect;
#[cfg(unix)]
mod play;
#[cfg(unix)]
mod rec;
#[cfg(unix)]
mod stream_cli;
#[cfg(unix)]
mod send;
#[cfg(unix)]
mod winch;

#[cfg(not(unix))]
fn main() {
    eprintln!("th requires a Unix platform");
    std::process::exit(2);
}

#[cfg(unix)]
const USAGE: &str = "usage: th <command> [options]

Commands (asciinema-style workflow + Format 6 engineering suite):
  rec      Record a terminal session (PTY) into Format 6 (.th6), with optional live --stream
  play     Play a .th6 recording in the terminal (forward/reverse, region scrollback, log filter)
  attach   Attach local terminal to a live THSTRM06 Unix/TCP stream with input backchannel
  export   Export a .th6 recording to self-contained HTML or a standalone executable binary
  inspect  Inspect Format 6 chunks, codecs, keyframes, ScrollIndex regions, and opcode stats
  demo     Generate a multi-region Format 6 demo recording (.th6, .html, or standalone binary)

Standalone binary runner:
  Any recording exported via `th export <in.th6> --binary <out>` (or appended directly via
  `cat th <in.th6> > <out> && chmod +x <out>`) executes directly as a self-contained player.";

#[cfg(unix)]
fn main() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    // 1. Check whether this executable carries an appended recording (`THBIN006` or raw `.th6`).
    match th::rec::bundle::detect_self_bundle() {
        Ok(Some(bundle)) => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            match play::run_bundled(bundle, &args) {
                Ok(code) => std::process::exit(code),
                Err(msg) => {
                    eprintln!("th-bundle: {msg}");
                    std::process::exit(1);
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            eprintln!("th-bundle: corrupt appended recording ({e:?})");
            std::process::exit(2);
        }
    }

    // 2. Normal CLI subcommand dispatch.
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        println!("{USAGE}");
        return;
    };
    let rest: Vec<String> = args.collect();
    let res = match cmd.as_str() {
        "rec" | "record" => rec::run(&rest),
        "play" | "cat" => {
            let mut r = rest;
            if cmd == "cat" {
                r.insert(0, "--cat".to_string());
            }
            play::run(&r)
        }
        "attach" | "stream" => stream_cli::run(&rest),
        "export" => export::run(&rest),
        "inspect" | "info" => inspect::run(&rest),
        "demo" => demo::run(&rest),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(0)
        }
        other => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    };
    match res {
        Ok(code) => std::process::exit(code),
        Err(msg) => {
            eprintln!("th: {msg}");
            std::process::exit(2);
        }
    }
}
