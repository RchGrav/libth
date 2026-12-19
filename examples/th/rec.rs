//! `th rec`: `asciinema`-style standalone PTY terminal recorder using Format 6 (`THK6`),
//! with optional live `THSTRM06` Unix/TCP streaming and upstream input backchannel.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use crate::send::{Queue, Socket};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use th::rec::bundle::{export_standalone_binary, BundleOptions};
use th::rec::file::Recording;
use th::rec::html::{Export, HtmlOptions, Theme};
use th::rec::save::FileRecorder;
use th::rec::stream::mouse_link::scan_sgr_mouse;
use th::rec::stream::{
    decode_packet, InputEvent, MouseLink, StreamHost, StreamPacket, Subscriber,
    CAP_INPUT_KEYS, CAP_INPUT_MOUSE, CAP_RESIZE,
};

use crate::{pty, term};

const USAGE: &str = "usage: th rec [options] [FILE.th6] [-- COMMAND [ARG...]]

Records a terminal session in Format 6 (.th6), like `asciinema rec`.
  -c, --command CMD       Command to record via $SHELL -c CMD (default: $SHELL)
  -t, --title TITLE       Recording title metadata
  -i, --idle-time-limit S Cap recorded idle pauses to S seconds
  --size COLSxROWS        Fixed initial PTY geometry (default: host terminal or 80x24)
  --append                Append a new run onto an existing .th6 file
  --overwrite             Overwrite FILE.th6 if it already exists
  --level 1..19           Zstandard level for closed 4-minute chunks (default: 9)
  --stream ADDR           Live-stream over THSTRM06 (unix:/path or /path or HOST:PORT)
  --html OUT.html         Also export a self-contained HTML player on exit
  --binary OUT_BIN        Also export a standalone runnable binary on exit
  -q, --quiet             Suppress status banners";

enum Listener {
    Unix(PathBuf, UnixListener),
    Tcp(TcpListener),
}

enum PeerStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl PeerStream {
    fn read_nb(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Socket for PeerStream {
    fn fd(&self) -> i32 {
        match self {
            Self::Unix(s) => s.as_raw_fd(),
            Self::Tcp(s) => s.as_raw_fd(),
        }
    }
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.write(bytes),
            Self::Tcp(s) => s.write(bytes),
        }
    }
}

struct LiveClient {
    io: PeerStream,
    tx: Queue,
    sub: Subscriber,
    mouse: MouseLink,
    rx: Vec<u8>,
    readonly: bool,
    ready: bool,
}

impl Listener {
    fn bind(addr: &str) -> Result<Self, String> {
        if let Some(p) = addr.strip_prefix("unix:") {
            Self::bind_unix(Path::new(p))
        } else if addr.contains('/') || addr.ends_with(".sock") {
            Self::bind_unix(Path::new(addr))
        } else {
            let l = TcpListener::bind(addr).map_err(|e| format!("bind {addr}: {e}"))?;
            l.set_nonblocking(true).map_err(|e| e.to_string())?;
            Ok(Self::Tcp(l))
        }
    }
    fn bind_unix(p: &Path) -> Result<Self, String> {
        let _ = std::fs::remove_file(p);
        let l = UnixListener::bind(p).map_err(|e| format!("bind {}: {e}", p.display()))?;
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        Ok(Self::Unix(p.to_path_buf(), l))
    }
    fn fd(&self) -> i32 {
        match self {
            Self::Unix(_, l) => l.as_raw_fd(),
            Self::Tcp(l) => l.as_raw_fd(),
        }
    }
    fn accept(&self) -> Option<PeerStream> {
        match self {
            Self::Unix(_, l) => l.accept().ok().and_then(|(s, _)| {
                s.set_nonblocking(true).ok()?;
                Some(PeerStream::Unix(s))
            }),
            Self::Tcp(l) => l.accept().ok().and_then(|(s, _)| {
                let _ = s.set_nodelay(true);
                s.set_nonblocking(true).ok()?;
                Some(PeerStream::Tcp(s))
            }),
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Self::Unix(ref p, _) = self {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut file: Option<PathBuf> = None;
    let mut cmd_str: Option<String> = None;
    let mut command: Vec<String> = Vec::new();
    let mut title = String::new();
    let mut idle_limit_ns: Option<u64> = None;
    let mut size: Option<(u16, u16)> = None;
    let mut append = false;
    let mut overwrite = false;
    let mut level: i32 = 9;
    let mut stream_addr: Option<String> = None;
    let mut html_out: Option<PathBuf> = None;
    let mut bin_out: Option<PathBuf> = None;
    let mut quiet = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(0); }
            "-c" | "--command" => { i += 1; cmd_str = Some(args.get(i).ok_or(USAGE)?.clone()); }
            "-t" | "--title" => { i += 1; title = args.get(i).ok_or(USAGE)?.clone(); }
            "-i" | "--idle-time-limit" => {
                i += 1;
                let s: f64 = args.get(i).ok_or(USAGE)?.parse().map_err(|_| "invalid idle limit")?;
                if s > 0.0 { idle_limit_ns = Some((s * 1e9) as u64); }
            }
            "--size" => {
                i += 1;
                let (c, r) = args.get(i).ok_or(USAGE)?.split_once('x').ok_or(USAGE)?;
                size = Some((r.parse().map_err(|_| USAGE)?, c.parse().map_err(|_| USAGE)?));
            }
            "--append" => append = true,
            "--overwrite" => overwrite = true,
            "--level" => { i += 1; level = args.get(i).ok_or(USAGE)?.parse().map_err(|_| USAGE)?; }
            "--stream" => { i += 1; stream_addr = Some(args.get(i).ok_or(USAGE)?.clone()); }
            "--html" => { i += 1; html_out = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "--binary" => { i += 1; bin_out = Some(PathBuf::from(args.get(i).ok_or(USAGE)?)); }
            "-q" | "--quiet" => quiet = true,
            "--" => { command.extend_from_slice(&args[i + 1..]); break; }
            s if s.starts_with('-') => return Err(format!("unknown flag '{s}'\n\n{USAGE}")),
            s if file.is_none() => file = Some(PathBuf::from(s)),
            _ => { command.extend_from_slice(&args[i..]); break; }
        }
        i += 1;
    }

    let wall_ns = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos() as u64;
    let out_file = file.unwrap_or_else(|| PathBuf::from(format!("th-{}.th6", wall_ns / 1_000_000_000)));
    if out_file.exists() && !append && !overwrite {
        return Err(format!("{} already exists (pass --overwrite or --append)", out_file.display()));
    }

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    if let Some(c) = cmd_str {
        command = vec![shell, "-c".into(), c];
    } else if command.is_empty() {
        command.push(shell);
    }
    if title.is_empty() {
        title = command.join(" ");
    }

    let fixed_size = size.is_some();
    let (rows, cols) = size.or_else(pty::size).unwrap_or((24, 80));
    if rows == 0 || cols == 0 {
        return Err("terminal dimensions must be non-zero".into());
    }

    let mut recorder = if append && out_file.exists() {
        FileRecorder::append(&out_file, rows, cols, wall_ns, level)
            .map_err(|e| format!("cannot append {}: {e:?}", out_file.display()))?
    } else {
        let _ = std::fs::remove_file(&out_file);
        FileRecorder::create(&out_file, rows, cols, wall_ns, level)
            .map_err(|e| format!("cannot create {}: {e:?}", out_file.display()))?
    };
    let origin_ns = recorder.run_start_ns();
    if !title.is_empty() {
        let mut meta = Vec::from(&b"\0BM6T\x20"[..]);
        meta.extend_from_slice(title.as_bytes());
        let _ = recorder.recorder().extra(origin_ns, &meta);
    }

    let listener = stream_addr.as_deref().map(Listener::bind).transpose()?;
    let mut host = StreamHost::new(CAP_INPUT_KEYS | CAP_INPUT_MOUSE | CAP_RESIZE, &title);
    let mut peers: Vec<LiveClient> = Vec::new();

    if !quiet {
        eprintln!(
            "th rec: recording to {}{}",
            out_file.display(),
            stream_addr.as_deref().map_or(String::new(), |a| format!(" (streaming live on {a})"))
        );
    }

    let mut terminal = term::Term::new(rows, cols);
    terminal.title = title.as_bytes().to_vec();
    let mut parser = vte::Parser::new();
    let child = pty::Child::spawn(&command, rows, cols)
        .map_err(|e| format!("cannot spawn {}: {e}", command[0]))?;

    let mut winch = crate::winch::Watch::open()?;
    let started = Instant::now();
    let mut last_wall = 0u64;
    let mut logical_elapsed = 0u64;
    let mut sample_clock = |idle_cap: Option<u64>| -> u64 {
        let w = started.elapsed().as_nanos() as u64;
        let dt = w.saturating_sub(last_wall);
        last_wall = w;
        logical_elapsed += idle_cap.map_or(dt, |cap| dt.min(cap));
        origin_ns + logical_elapsed
    };

    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) == 1 };
    let mut stdin_open = is_tty;
    {
        let _raw = pty::Raw::enter();
        let mut buf = [0u8; 65536];
        loop {
            let mut pfds = Vec::with_capacity(4 + peers.len());
            pfds.push(libc::pollfd { fd: child.master, events: libc::POLLIN, revents: 0 });
            pfds.push(libc::pollfd { fd: if stdin_open { 0 } else { -1 }, events: libc::POLLIN, revents: 0 });
            pfds.push(libc::pollfd { fd: listener.as_ref().map_or(-1, Listener::fd), events: libc::POLLIN, revents: 0 });
            pfds.push(libc::pollfd { fd: winch.fd(), events: libc::POLLIN, revents: 0 });
            for p in &peers {
                pfds.push(libc::pollfd { fd: p.io.fd(), events: p.tx.interest(), revents: 0 });
            }
            let timeout = recorder.recorder().mouse_deadline_ns().map_or(-1, |due| {
                let now = sample_clock(idle_limit_ns);
                due.saturating_sub(now).div_ceil(1_000_000).min(i32::MAX as u64) as i32
            });
            crate::winch::wait(&mut pfds, timeout)?;
            if pfds[3].revents != 0 { winch.drain(); }
            if pfds[3].revents != 0 && !fixed_size {
                if let Some((r, c)) = pty::size() {
                    child.resize(r, c);
                    let t = sample_clock(idle_limit_ns);
                    term::Feed { term: &mut terminal, rec: recorder.recorder(), now_ns: t }.resize(r, c);
                }
            }
            if pfds[1].revents != 0 {
                let n = pty::read(0, &mut buf);
                if n > 0 {
                    let slice = &buf[..n as usize];
                    pty::write_all(child.master, slice);
                    let steps = scan_sgr_mouse(slice);
                    if !steps.is_empty() {
                        let t = sample_clock(idle_limit_ns);
                        let _ = recorder.recorder().mouse_batch(t, &steps);
                    }
                } else if n == 0 || pfds[1].revents & libc::POLLHUP != 0 {
                    stdin_open = false;
                }
            }
            if pfds[2].revents & libc::POLLIN != 0 {
                if let Some(ref l) = listener {
                    while let Some(mut io) = l.accept() {
                        let mut tx = Queue::default();
                        if tx.greet(&mut io, &host.hello(recorder.recorder())).is_ok() {
                            peers.push(LiveClient { io, tx, sub: Subscriber::new(), mouse: MouseLink::new(),
                                rx: Vec::new(), readonly: true, ready: false });
                        }
                    }
                }
            }

            // Upstream backchannel input from live subscribers polled in this iteration
            let polled_peers = pfds.len().saturating_sub(4);
            let mut drop_idx = Vec::new();
            for (idx, p) in peers.iter_mut().take(polled_peers).enumerate() {
                if pfds[4 + idx].revents & libc::POLLOUT != 0 && p.tx.flush(&mut p.io).is_err() {
                    drop_idx.push(idx);
                    continue;
                }
                if pfds[4 + idx].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 {
                    continue;
                }
                match p.io.read_nb(&mut buf) {
                    Ok(0) => { drop_idx.push(idx); continue; }
                    Ok(n) => p.rx.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => { drop_idx.push(idx); continue; }
                }
                loop {
                    match decode_packet(&p.rx) {
                        Ok((pkt, used)) => {
                            p.rx.drain(..used);
                            match pkt {
                                StreamPacket::ClientHello(ch) => {
                                    p.readonly = ch.readonly;
                                    p.ready = true;
                                    if ch.want_bootstrap {
                                        let b = host.bootstrap(recorder.recorder(), &mut p.sub);
                                        if p.tx.send(&mut p.io, &b).is_err() {
                                            drop_idx.push(idx); break;
                                        }
                                    }
                                }
                                StreamPacket::Input(ev) if !p.readonly => {
                                    if let InputEvent::Resize { rows: rr, cols: rc } = ev {
                                        if rr > 0 && rc > 0 {
                                            child.resize(rr, rc);
                                            let t = sample_clock(idle_limit_ns);
                                            term::Feed { term: &mut terminal, rec: recorder.recorder(), now_ns: t }.resize(rr, rc);
                                        }
                                    } else {
                                        match p.mouse.accept_input(&ev) {
                                            Ok(Some((steps, vt))) => {
                                                if !vt.is_empty() { pty::write_all(child.master, &vt); }
                                                let t = sample_clock(idle_limit_ns);
                                                let _ = recorder.recorder().mouse_batch(t, &steps);
                                            }
                                            Ok(None) => {
                                                let vt = ev.to_vt_bytes(terminal.bracketed_paste);
                                                if !vt.is_empty() { pty::write_all(child.master, &vt); }
                                            }
                                            Err(_) => { drop_idx.push(idx); break; }
                                        }
                                    }
                                }
                                StreamPacket::Ping(ts) if p.tx.send(&mut p.io, &StreamPacket::Pong(ts)).is_err() => {
                                    drop_idx.push(idx); break;
                                }
                                _ => {}
                            }
                        }
                        Err(th::Error::Eof) => break,
                        Err(_) => { drop_idx.push(idx); break; }
                    }
                }
            }
            drop_idx.sort_unstable();
            drop_idx.dedup();
            for idx in drop_idx.into_iter().rev() { peers.swap_remove(idx); }

            // PTY output -> local terminal + Format 6 recorder + live stream broadcast
            if pfds[0].revents != 0 {
                let n = pty::read(child.master, &mut buf);
                if n <= 0 {
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                let bytes = &buf[..n as usize];
                if is_tty { pty::write_all(1, bytes); }
                let t = sample_clock(idle_limit_ns);
                let mut feed = term::Feed { term: &mut terminal, rec: recorder.recorder(), now_ns: t };
                parser.advance(&mut feed, bytes);
                feed.settle();
            } else if recorder.recorder().has_staged_mouse() {
                let t = sample_clock(idle_limit_ns);
                let _ = recorder.recorder().flush_mouse_settled(t);
            }

            publish(&mut recorder, &mut host, &mut peers)?;
        }
    }

    let exit_code = child.wait();
    let end_ns = recorder.recorder().mouse_end_ns(sample_clock(idle_limit_ns));
    recorder.recorder().finish().map_err(|e| format!("seal failed: {e:?}"))?;
    publish(&mut recorder, &mut host, &mut peers)?;
    let deadline = Instant::now() + std::time::Duration::from_secs(2);
    for p in &mut peers {
        let end = StreamPacket::End { end_ns, exit_code };
        if let Err(e) = p.tx.send(&mut p.io, &end).and_then(|_| p.tx.finish(&mut p.io, deadline)) {
            eprintln!("th rec: subscriber disconnected: {e}");
        }
    }
    recorder.finish(end_ns).map_err(|e| format!("finish failed: {e:?}"))?;

    if let Some(ref hp) = html_out {
        let mut rec = Recording::open(&out_file).map_err(|e| format!("open {}: {e:?}", out_file.display()))?;
        let what = Export { title: &title, theme: &Theme::default(), range_ns: None, level: None, page: true, crt: true, cols: Some(cols), progress: None };
        let mut f = std::io::BufWriter::new(std::fs::File::create(hp).map_err(|e| e.to_string())?);
        rec.export_html_with_options(&what, &HtmlOptions::default(), &mut f).map_err(|e| format!("{e:?}"))?;
    }
    if let Some(ref bp) = bin_out {
        let exe = th::rec::bundle::runner_path().map_err(|e| e.to_string())?;
        let th6_bytes = std::fs::read(&out_file).map_err(|e| e.to_string())?;
        let bopts = BundleOptions { title: title.clone(), ..BundleOptions::default() };
        export_standalone_binary(&exe, &th6_bytes, None, &bopts, bp).map_err(|e| format!("{e:?}"))?;
    }
    if !quiet {
        let kb = std::fs::metadata(&out_file).map(|m| m.len().div_ceil(1024)).unwrap_or(0);
        eprintln!("th rec: saved {} ({:.2}s, {kb} KB)", out_file.display(), (end_ns - origin_ns) as f64 / 1e9);
    }
    Ok(exit_code)
}

fn publish(rec: &mut FileRecorder, host: &mut StreamHost, peers: &mut Vec<LiveClient>) -> Result<(), String> {
    rec.flush_tap(|c| {
        if !peers.is_empty() {
            host.record_sealed_chunk(c)?;
        }
        Ok(())
    }).map_err(|e| format!("flush failed: {e:?}"))?;
    peers.retain_mut(|p| {
        if !p.ready { return true; }
        let Ok(packets) = host.poll_subscriber(rec.recorder(), &mut p.sub) else { return false };
        packets.iter().all(|pkt| p.tx.send(&mut p.io, pkt).is_ok())
    });
    host.clear_sealed();
    Ok(())
}
