//! threc: record a terminal session and save it as one HTML page.
//!
//!     cargo run --release --example threc
//!     cargo run --release --example threc -- -o demo.html -- htop
//!
//! It runs your shell, or the command you name, and records what the
//! terminal shows until the command ends. Then it writes a page that plays
//! the session back in a browser: no server, no other file.
//!
//! How it uses the library: `term.rs` turns the program's output into
//! changes; each change goes to `Recorder` in the order it happens;
//! `FileRecorder` keeps the recording on disk as it grows; `export_html`
//! writes the page.

#[cfg(unix)]
mod pty;
#[cfg(unix)]
mod term;

#[cfg(not(unix))]
fn main() {
    eprintln!("threc needs a Unix pseudo-terminal");
}

#[cfg(unix)]
fn main() {
    std::process::exit(match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("threc: {message}");
            2
        }
    });
}

#[cfg(unix)]
const USAGE: &str = "usage: threc [-o PAGE.html] [--size COLSxROWS] [--keep] [--] [COMMAND [ARG...]]

Records COMMAND, or your shell, and saves the session as an HTML page.
  -o PAGE.html      where to save the page (default: threc-TIME.html)
  --size COLSxROWS  the terminal's size, when threc does not run in a terminal
  --keep            keep the recording file beside the page";

#[cfg(unix)]
fn run() -> Result<i32, String> {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use th::rec::file::Recording;
    use th::rec::save::FileRecorder;
    use th::rec::html::{Export, Theme};

    let (mut page, mut size, mut keep, mut command) = (None, None, false, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-o" => page = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--size" => {
                let text = args.next().ok_or(USAGE)?;
                let (cols, rows) = text.split_once('x').ok_or(USAGE)?;
                size = Some((rows.parse::<u16>().map_err(|_| USAGE)?, cols.parse::<u16>().map_err(|_| USAGE)?));
            }
            "--keep" => keep = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            "--" => command.extend(args.by_ref()),
            _ if a.starts_with('-') => return Err(USAGE.into()),
            _ => {
                command.push(a);
                command.extend(args.by_ref());
            }
        }
    }
    if command.is_empty() {
        command.push(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()));
    }
    let origin_ns = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos() as u64;
    let page = page.unwrap_or_else(|| PathBuf::from(format!("threc-{}.html", origin_ns / 1_000_000_000)));
    let file = page.with_extension("th5");
    let fixed = size.is_some();
    let (rows, cols) = size.or_else(pty::size).unwrap_or((24, 80));
    if rows == 0 || cols == 0 {
        return Err(USAGE.into());
    }

    // Level 19: a chunk is compressed once, on its own thread.
    let mut recorder = FileRecorder::create(&file, rows, cols, origin_ns, 19).map_err(|e| format!("cannot write {}: {e:?}", file.display()))?;
    let mut terminal = term::Term::new(rows, cols);
    let mut parser = vte::Parser::new();
    let child = pty::Child::spawn(&command, rows, cols).map_err(|e| format!("cannot start {}: {e}", command[0]))?;
    let started = Instant::now();
    let now = || origin_ns + started.elapsed().as_nanos() as u64;
    let mut input_open = true;
    {
        let _raw = pty::Raw::enter();
        let mut buf = [0u8; 65536];
        loop {
            let (output, input) = pty::wait_readable(child.master, input_open.then_some(0));
            if pty::RESIZED.swap(false, Ordering::Relaxed) && !fixed {
                if let Some((rows, cols)) = pty::size() {
                    child.resize(rows, cols);
                    term::Feed { term: &mut terminal, rec: recorder.recorder(), now_ns: now() }.resize(rows, cols);
                }
            }
            if input {
                match pty::read(0, &mut buf) {
                    n if n > 0 => pty::write_all(child.master, &buf[..n as usize]),
                    0 => input_open = false,
                    _ => {}
                }
            }
            if output {
                let n = pty::read(child.master, &mut buf);
                if n <= 0 {
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break; // the program ended
                }
                let bytes = &buf[..n as usize];
                pty::write_all(1, bytes);
                let mut feed = term::Feed { term: &mut terminal, rec: recorder.recorder(), now_ns: now() };
                parser.advance(&mut feed, bytes);
                feed.settle();
            }
            // To the file system now: a crash loses nothing recorded.
            recorder.flush().map_err(|e| format!("cannot write {}: {e:?}", file.display()))?;
        }
    }
    let code = child.wait();
    let end = now();
    recorder.finish(end).map_err(|e| format!("cannot write {}: {e:?}", file.display()))?;

    let title = format!("{} — terminal recording", command.join(" "));
    let what = Export { title: &title, theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    let mut out = std::io::BufWriter::new(std::fs::File::create(&page).map_err(|e| format!("cannot write {}: {e}", page.display()))?);
    let mut recording = Recording::open(&file).map_err(|e| format!("cannot read {}: {e:?}", file.display()))?;
    recording.export_html(&what, &mut out).map_err(|e| format!("cannot write {}: {e:?}", page.display()))?;
    drop(out);
    let bytes = std::fs::metadata(&page).map(|m| m.len()).unwrap_or(0);
    if !keep {
        let _ = std::fs::remove_file(&file);
    }
    eprintln!("threc: saved {} ({:.1} s, {} KB)", page.display(), (end - origin_ns) as f64 / 1e9, bytes.div_ceil(1024));
    Ok(code)
}
