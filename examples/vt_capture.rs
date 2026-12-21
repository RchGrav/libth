//! Pure-VT 16-beat uncompressed PTY capture shim (`PNRAW001`) + standalone player exporter.
//!
//! Captures every `read(2)` from a real `forkpty` master fd verbatim with literal
//! `0xB0` 16 Hz (`62.5 ms`) beat markers — zero XOR, zero fake-damage suppression,
//! zero cursor-blink filtering, zero compression, and zero keyframes.
//! Answers terminal queries (`CPR`, `DSR`, `DA1`, `DA2`, `DECRQM`, `OSC 10/11`) in
//! 0-RTT from a passive shadow `PinotVt` so full TUI frameworks activate cleanly.

#[cfg(not(unix))]
fn main() {
    eprintln!("vt_capture requires unix");
    std::process::exit(1);
}

#[cfg(unix)]
mod unix_capture {
    use std::collections::VecDeque;
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use th::pinot::export::{export_html, pack_binary_bundle};
    use th::pinot::pty_ring::PtyInputRing;
    use th::pinot::pty_unix::PtyChild;
    use th::pinot::raw_beat::{sha256_hex, RawBeatStream, RawBeatWriter};
    use th::pinot::recorder::PinotRecorder;
    use th::pinot::vt::PinotVt;
    use th::pinot::{Codec, BEAT_NS, SUB_TICKS};

    const SECRET_LITERALS: &[&str] = &[
        "AIza", "sk-proj-", "sk-ant-", "sk-live-", "ghp_", "github_pat_",
        "glpat-", "ya29.", "1//0", "Bearer ", "bmv1:", "Authorization:",
    ];

    struct Opts {
        rows: u16,
        cols: u16,
        cwd: Option<PathBuf>,
        out: Option<PathBuf>,
        convert: Option<PathBuf>,
        export_pinot: Option<PathBuf>,
        export_html: Option<PathBuf>,
        export_binary: Option<PathBuf>,
        pinotcord_bin: Option<PathBuf>,
        title: String,
        max_secs: u64,
        done_file: Option<PathBuf>,
        done_token: Option<String>,
        exit_idle_ms: u64,
        exit_seq: Vec<u8>,
        auto_trust: bool,
        allow_secrets: bool,
        passthrough: bool,
        steps: Vec<(u64, Vec<u8>)>,
        command: Vec<String>,
    }

    fn unescape_keys(s: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(s.len());
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' && i + 1 < b.len() {
                match b[i + 1] {
                    b'r' => { out.push(b'\r'); i += 2; continue; }
                    b'n' => { out.push(b'\n'); i += 2; continue; }
                    b't' => { out.push(b'\t'); i += 2; continue; }
                    b'\\' => { out.push(b'\\'); i += 2; continue; }
                    b'x' if i + 3 < b.len() => {
                        if let Ok(hex) = std::str::from_utf8(&b[i + 2..i + 4]) {
                            if let Ok(val) = u8::from_str_radix(hex, 16) {
                                out.push(val);
                                i += 4;
                                continue;
                            }
                        }
                    }
                    _ => {}
                }
            }
            out.push(b[i]);
            i += 1;
        }
        out
    }

    fn parse_args() -> Result<Opts, String> {
        let mut o = Opts {
            rows: 40,
            cols: 120,
            cwd: None,
            out: None,
            convert: None,
            export_pinot: None,
            export_html: None,
            export_binary: None,
            pinotcord_bin: None,
            title: "Pinot 16-Beat Recording".into(),
            max_secs: 600,
            done_file: None,
            done_token: None,
            exit_idle_ms: 6000,
            exit_seq: b"/exit\r".to_vec(),
            auto_trust: false,
            allow_secrets: false,
            passthrough: false,
            steps: Vec::new(),
            command: Vec::new(),
        };
        let args: Vec<String> = env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            if a == "--" {
                o.command = args[i + 1..].to_vec();
                break;
            }
            let need = |idx: usize, flag: &str| -> Result<String, String> {
                args.get(idx + 1).cloned().ok_or_else(|| format!("missing value for {flag}"))
            };
            match a {
                "--rows" => { o.rows = need(i, a)?.parse().map_err(|e| format!("{e}"))?; i += 2; }
                "--cols" => { o.cols = need(i, a)?.parse().map_err(|e| format!("{e}"))?; i += 2; }
                "--cwd" => { o.cwd = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--out" => { o.out = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--convert" => { o.convert = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--export-pinot" => { o.export_pinot = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--export-html" => { o.export_html = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--export-binary" => { o.export_binary = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--pinotcord-bin" => { o.pinotcord_bin = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--title" => { o.title = need(i, a)?; i += 2; }
                "--max-secs" => { o.max_secs = need(i, a)?.parse().map_err(|e| format!("{e}"))?; i += 2; }
                "--done-file" => { o.done_file = Some(PathBuf::from(need(i, a)?)); i += 2; }
                "--done-token" => { o.done_token = Some(need(i, a)?); i += 2; }
                "--exit-idle-ms" => { o.exit_idle_ms = need(i, a)?.parse().map_err(|e| format!("{e}"))?; i += 2; }
                "--exit-seq" => { o.exit_seq = unescape_keys(&need(i, a)?); i += 2; }
                "--auto-trust" => { o.auto_trust = true; i += 1; }
                "--allow-secrets" => { o.allow_secrets = true; i += 1; }
                "--passthrough" => { o.passthrough = true; i += 1; }
                "--step" => {
                    let v = need(i, a)?;
                    let (ms_s, seq_s) = v.split_once(':').ok_or("--step expects ms:keys")?;
                    let ms: u64 = ms_s.parse().map_err(|e| format!("{e}"))?;
                    o.steps.push((ms, unescape_keys(seq_s)));
                    i += 2;
                }
                _ => return Err(format!("unknown option: {a}")),
            }
        }
        Ok(o)
    }

    fn scan_secrets(data: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(data);
        for lit in SECRET_LITERALS {
            if text.contains(lit) {
                return Some(format!("literal pattern '{lit}'"));
            }
        }
        for (k, v) in env::vars() {
            let is_secret = ["_KEY", "_TOKEN", "_SECRET", "_PASSWORD"].iter().any(|s| k.ends_with(s));
            if is_secret && v.len() >= 12 && text.contains(&v) {
                return Some(format!("environment variable '{k}'"));
            }
        }
        None
    }

    fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn run_exports(raw: &[u8], o: &Opts) -> Result<(), String> {
        if o.export_pinot.is_none() && o.export_html.is_none() && o.export_binary.is_none() {
            return Ok(());
        }
        let stream = RawBeatStream::decode(raw).map_err(|e| format!("decode pnraw: {e:?}"))?;
        let (archive, _max_beat) = stream.replay_into_pinot(Codec::Zstd);
        let pinot_bytes = archive.encode().map_err(|e| format!("encode pinot: {e:?}"))?;
        if let Some(p) = &o.export_pinot {
            atomic_write(p, &pinot_bytes)?;
        }
        if let Some(p) = &o.export_html {
            let html = export_html(&archive, &o.title).map_err(|e| format!("export html: {e:?}"))?;
            atomic_write(p, html.as_bytes())?;
        }
        if let Some(p) = &o.export_binary {
            let exe_path = o.pinotcord_bin.clone().ok_or("--export-binary requires --pinotcord-bin")?;
            let exe_bytes = fs::read(&exe_path).map_err(|e| format!("read pinotcord: {e}"))?;
            let bundled = pack_binary_bundle(&exe_bytes, &pinot_bytes);
            atomic_write(p, &bundled)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
            }
        }
        Ok(())
    }

    struct RawTermGuard(libc::termios);

    impl RawTermGuard {
        fn enter() -> Option<Self> {
            unsafe {
                if libc::isatty(libc::STDIN_FILENO) != 1 { return None; }
                let mut orig: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut orig) != 0 { return None; }
                let mut raw = orig;
                libc::cfmakeraw(&mut raw);
                if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 { return None; }
                Some(Self(orig))
            }
        }
    }

    impl Drop for RawTermGuard {
        fn drop(&mut self) {
            unsafe { let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0); }
        }
    }

    fn write_stdout_all(mut data: &[u8]) {
        while !data.is_empty() {
            let n = unsafe { libc::write(libc::STDOUT_FILENO, data.as_ptr().cast(), data.len()) };
            if n > 0 { data = &data[n as usize..]; } else { break; }
        }
    }

    fn rolling_contains(window: &VecDeque<u8>, needle: &[u8]) -> bool {
        if needle.is_empty() || window.len() < needle.len() {
            return false;
        }
        let (a, b) = window.as_slices();
        let hay = if b.is_empty() { a } else {
            let mut v = Vec::with_capacity(a.len() + b.len());
            v.extend_from_slice(a);
            v.extend_from_slice(b);
            return v.windows(needle.len()).any(|w| w == needle);
        };
        hay.windows(needle.len()).any(|w| w == needle)
    }

    pub fn run() -> Result<(), String> {
        let o = parse_args()?;
        if let Some(in_path) = &o.convert {
            let raw = fs::read(in_path).map_err(|e| format!("read {}: {e}", in_path.display()))?;
            run_exports(&raw, &o)?;
            let st = RawBeatStream::decode(&raw).map_err(|e| format!("{e:?}"))?.stats();
            println!(
                "{{\"converted\":true,\"beats\":{},\"vt_bytes\":{},\"raw_file_bytes\":{},\"sha256\":\"{}\"}}",
                st.beats, st.vt_bytes, raw.len(), sha256_hex(&raw)
            );
            return Ok(());
        }
        if o.command.is_empty() {
            return Err("usage: vt_capture [opts] -- <cmd> [args...]".into());
        }
        if let Some(cwd) = &o.cwd {
            env::set_current_dir(cwd).map_err(|e| format!("chdir {}: {e}", cwd.display()))?;
        }
        env::set_var("TERM", "xterm-256color");
        env::set_var("COLORTERM", "truecolor");
        env::set_var("LINES", o.rows.to_string());
        env::set_var("COLUMNS", o.cols.to_string());

        let mut _raw_guard = if o.passthrough { RawTermGuard::enter() } else { None };
        let pty = PtyChild::spawn(&o.command, o.rows, o.cols).map_err(|e| format!("spawn pty: {e}"))?;
        let mut writer = RawBeatWriter::new(o.rows, o.cols);
        let mut shadow_vt = PinotVt::new(o.rows, o.cols);
        let mut shadow_rec = PinotRecorder::new(o.rows, o.cols, Codec::Stored);
        let mut input_ring = PtyInputRing::default();

        let t0 = Instant::now();
        let mut next_beat_ns = BEAT_NS;
        let max_ns = o.max_secs.saturating_mul(1_000_000_000);
        let mut last_meaningful = Instant::now();
        let mut saw_output = false;
        let mut step_idx = 0usize;
        let mut trust_sent = false;
        let mut trust_window: VecDeque<u8> = VecDeque::with_capacity(16 * 1024);
        let mut token_window: VecDeque<u8> = VecDeque::with_capacity(32 * 1024);
        let mut token_seen = false;
        let mut exit_stage = 0u8;
        let mut exit_stage_at = Instant::now();
        let mut buf = [0u8; 32 * 1024];

        let cur_sub = |elapsed_ns: u64, next_ns: u64| -> u8 {
            let start = next_ns.saturating_sub(BEAT_NS);
            let off = elapsed_ns.saturating_sub(start).min(BEAT_NS - 1);
            ((off * SUB_TICKS) / BEAT_NS) as u8
        };

        let mut exit_code: i32 = 0;
        let mut eof = false;
        while !eof {
            let now_ns = t0.elapsed().as_nanos() as u64;
            while now_ns >= next_beat_ns {
                writer.write_beat();
                next_beat_ns += BEAT_NS;
            }
            let wait_ms = ((next_beat_ns.saturating_sub(now_ns)) / 1_000_000).clamp(1, 63) as i32;
            let mut pfds = [
                libc::pollfd {
                    fd: pty.master,
                    events: libc::POLLIN | if input_ring.needs_pollout() { libc::POLLOUT } else { 0 },
                    revents: 0,
                },
                libc::pollfd {
                    fd: if o.passthrough { libc::STDIN_FILENO } else { -1 },
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if o.passthrough { 2 } else { 1 };
            let _ = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, wait_ms) };
            let pfd = pfds[0];
            if o.passthrough && (pfds[1].revents & libc::POLLIN) != 0 {
                let mut ibuf = [0u8; 4096];
                let rn = unsafe { libc::read(libc::STDIN_FILENO, ibuf.as_mut_ptr().cast(), ibuf.len()) };
                if rn > 0 {
                    let elapsed_ns = t0.elapsed().as_nanos() as u64;
                    let sub = cur_sub(elapsed_ns, next_beat_ns);
                    let slice = &ibuf[..rn as usize];
                    writer.write_input(sub, slice);
                    input_ring.push(slice);
                }
            }

            if (pfd.revents & libc::POLLOUT) != 0 && input_ring.needs_pollout() {
                let s = input_ring.front_slice();
                let n = pty.write_nonblocking(s);
                if n > 0 {
                    input_ring.consume(n as usize);
                }
            }
            if (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                loop {
                    match pty.read_nonblocking(&mut buf) {
                        Ok(Some(0)) => break,
                        Ok(Some(n)) => {
                            let elapsed_ns = t0.elapsed().as_nanos() as u64;
                            while elapsed_ns >= next_beat_ns {
                                writer.write_beat();
                                next_beat_ns += BEAT_NS;
                            }
                            let sub = cur_sub(elapsed_ns, next_beat_ns);
                            let chunk = &buf[..n];
                            writer.write_vt_out(sub, chunk);
                            if o.passthrough {
                                write_stdout_all(chunk);
                            } else {
                                shadow_vt.feed(&mut shadow_rec, chunk);
                                for reply in shadow_vt.take_query_replies() {
                                    writer.write_input(sub, &reply);
                                    input_ring.push(&reply);
                                }
                            }
                            if n > 24 || chunk.iter().any(|&c| c >= 0x20) {
                                last_meaningful = Instant::now();
                                saw_output = true;
                            }
                            if o.auto_trust && !trust_sent {
                                for &b in chunk {
                                    if trust_window.len() >= 16 * 1024 { trust_window.pop_front(); }
                                    trust_window.push_back(b);
                                }
                            }
                            if o.done_token.is_some() && !token_seen {
                                let file_ok = o.done_file.as_ref().is_none_or(|p| p.exists());
                                if file_ok {
                                    for &b in chunk {
                                        if token_window.len() >= 32 * 1024 { token_window.pop_front(); }
                                        token_window.push_back(b);
                                    }
                                    if let Some(tok) = &o.done_token {
                                        if rolling_contains(&token_window, tok.as_bytes()) {
                                            token_seen = true;
                                            last_meaningful = Instant::now();
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) | Err(_) => { eof = true; break; }
                    }
                }
            }

            let elapsed_ns = t0.elapsed().as_nanos() as u64;
            let sub = cur_sub(elapsed_ns, next_beat_ns);
            let idle_ms = last_meaningful.elapsed().as_millis() as u64;

            if o.auto_trust && !trust_sent && idle_ms >= 900 {
                let is_trust = rolling_contains(&trust_window, b"trust this folder")
                    || rolling_contains(&trust_window, b"Do you trust")
                    || rolling_contains(&trust_window, b"Yes, I trust")
                    || rolling_contains(&trust_window, b"Yes, proceed");
                if is_trust {
                    let seq = b"\r";
                    writer.write_input(sub, seq);
                    input_ring.push(seq);
                    trust_sent = true;
                    last_meaningful = Instant::now();
                }
            }
            if step_idx < o.steps.len() && saw_output && idle_ms >= o.steps[step_idx].0 {
                let seq = &o.steps[step_idx].1;
                writer.write_input(sub, seq);
                input_ring.push(seq);
                step_idx += 1;
                last_meaningful = Instant::now();
            }
            if o.done_token.is_some() && exit_stage == 0 && token_seen && idle_ms >= o.exit_idle_ms {
                writer.write_input(sub, &o.exit_seq);
                input_ring.push(&o.exit_seq);
                exit_stage = 1;
                exit_stage_at = Instant::now();
            } else if exit_stage == 1 && exit_stage_at.elapsed() >= Duration::from_secs(3) {
                writer.write_input(sub, b"\x04\x03");
                input_ring.push(b"\x04\x03");
                exit_stage = 2;
                exit_stage_at = Instant::now();
            } else if exit_stage == 2 && exit_stage_at.elapsed() >= Duration::from_secs(3) {
                pty.signal(libc::SIGTERM);
                exit_stage = 3;
            }
            if elapsed_ns >= max_ns {
                pty.signal(libc::SIGTERM);
                exit_code = 124;
                break;
            }
            if let Some(code) = pty.try_wait() {
                exit_code = code;
                // Drain any trailing bytes before exiting.
                while let Ok(Some(n)) = pty.read_nonblocking(&mut buf) {
                    if n == 0 { break; }
                    writer.write_vt_out(sub, &buf[..n]);
                    if o.passthrough { write_stdout_all(&buf[..n]); }
                }
                eof = true;
            }
        }
        if let Some(code) = pty.try_wait() {
            exit_code = code;
        } else if exit_code == 0 {
            exit_code = pty.wait_exit();
        }
        writer.write_beat();
        writer.write_end(exit_code);
        let raw = writer.into_bytes();
        if !o.allow_secrets {
            if let Some(hit) = scan_secrets(&raw) {
                return Err(format!("refusing to save capture: detected {hit}"));
            }
        }
        if let Some(out_path) = &o.out {
            atomic_write(out_path, &raw)?;
        }
        run_exports(&raw, &o)?;
        let st = RawBeatStream::decode(&raw).map_err(|e| format!("{e:?}"))?.stats();
        let sha = sha256_hex(&raw);
        let out_s = o.out.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        println!(
            "{{\"out\":\"{}\",\"rows\":{},\"cols\":{},\"beats\":{},\"active_beats\":{},\"vt_chunks\":{},\"vt_bytes\":{},\"raw_file_bytes\":{},\"exit_code\":{},\"sha256\":\"{}\"}}",
            out_s, o.rows, o.cols, st.beats, st.active_beats, st.vt_chunks, st.vt_bytes, raw.len(), exit_code, sha
        );
        Ok(())
    }
}

fn main() {
    #[cfg(unix)]
    if let Err(e) = unix_capture::run() {
        eprintln!("vt_capture error: {e}");
        std::process::exit(1);
    }
}
