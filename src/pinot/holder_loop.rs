//! Event-driven Unix domain socket + zero-Tokio HTTP/WS `poll` loop for `pinotcord`.

use super::export::export_html;
use super::holder::{ClientOutcome, HolderConfig, HolderCore, HolderReady};
use super::hooks::HolderHooks;
use super::player::PinotPlayer;
use super::pty_unix::{set_nonblocking, PtyChild};
use super::recorder::PinotRecorder;
use super::search_pinot::dump_screen_text;
use super::stdio_cord::{drain_wake_fd, reap_child, SpoolTracker, StdioCord};
use super::web_server::WebServer;
use super::wire::{decode_handshake, DnEvent, ExportFormat, WireFrame};
use super::BEAT_NS;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

struct UnixClient {
    stream: UnixStream,
    rx: Vec<u8>,
    tx: Vec<u8>,
    client_caps: Option<u8>,
    scroll_up: usize,
    detached: bool,
    closed: bool,
}

impl UnixClient {
    fn queue_frame(&mut self, f: &WireFrame) {
        self.tx.extend_from_slice(&f.encode());
    }
}

fn apply_outcome<H: HolderHooks>(
    core: &mut HolderCore<H>,
    child: &PtyChild,
    cfg: &HolderConfig,
    spool: Option<&mut SpoolTracker>,
    res: ClientOutcome,
    detached: &mut bool,
    out_frames: &mut Vec<WireFrame>,
) -> bool {
    if let Some((r, cols, x, y)) = res.resize {
        child.resize(r, cols, x, y);
    }
    if let Some(sig) = res.signal {
        child.signal(i32::from(sig));
    }
    if let Some(off) = res.spool_ack {
        if let Some(sp) = spool {
            let _ = sp.dir.ack_durable(off);
        }
    }
    let reap = res.tombstone_reap.is_some();
    if let Some(tick) = res.seek {
        *detached = true;
        let archive = core.rec.finish();
        let mut pl = PinotPlayer::from_archive(archive);
        if pl.seek_beat(tick >> 6).is_ok() {
            let mut dict_bytes = Vec::new();
            pl.glyphs.snapshot().encode(&mut dict_bytes);
            out_frames.push(WireFrame::Dict(dict_bytes));
            out_frames.push(WireFrame::Frame(HolderCore::<H>::build_frame_keyframe_bytes(
                &pl.spatial, &pl.glyphs, &pl.archive.logical, pl.logical_head, pl.logical_tail_bytes, pl.mouse_mode,
            )));
        }
    }
    if res.live {
        *detached = false;
        let [_, dict_f, kf_f] = core.bootstrap_frames();
        out_frames.push(dict_f);
        out_frames.push(kf_f);
    }
    if let Some((before, count)) = res.history {
        out_frames.push(core.history_frame(before, count));
    }
    if let Some(fmt) = res.export {
        if let Some(base) = &cfg.out_path {
            if let Ok(path) = export_with_format(core, base, fmt) {
                out_frames.push(WireFrame::Event(DnEvent::ExportReady(path)));
            }
        }
    }
    core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
    reap
}

fn export_with_format<H: HolderHooks>(
    core: &mut HolderCore<H>,
    base: &std::path::Path,
    fmt: ExportFormat,
) -> io::Result<String> {
    let arch = core.rec.finish();
    let path = match fmt {
        ExportFormat::Html => base.with_extension("html"),
        ExportFormat::Raw => base.with_extension("pinot"),
        ExportFormat::Log => base.with_extension("log"),
    };
    match fmt {
        ExportFormat::Html => {
            let html = export_html(&arch, &base.display().to_string())
                .map_err(|e| io::Error::other(format!("export html: {e:?}")))?;
            std::fs::write(&path, html)?;
        }
        ExportFormat::Raw => {
            let bytes = arch
                .encode()
                .map_err(|e| io::Error::other(format!("export pinot: {e:?}")))?;
            std::fs::write(&path, bytes)?;
        }
        ExportFormat::Log => {
            let view = core.compose_current();
            let text = dump_screen_text(&view.screen, &core.rec.glyphs);
            std::fs::write(&path, text)?;
        }
    }
    Ok(path.display().to_string())
}

/// Run the standalone event-driven Unix domain socket (+ optional `--stdio`,
/// `--spool-dir`, `--orphan-ttl`, `--web`) PTY holder.
pub fn run_holder<H: HolderHooks>(cfg: &HolderConfig, hooks: H) -> io::Result<(i32, PinotRecorder)> {
    let child = PtyChild::spawn(&cfg.command, cfg.rows, cfg.cols)?;
    let listener = if let Some(path) = &cfg.socket_path {
        let _ = std::fs::remove_file(path);
        let l = UnixListener::bind(path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        l.set_nonblocking(true)?;
        Some(l)
    } else {
        None
    };
    let mut web = match &cfg.web_bind {
        Some(spec) => Some(WebServer::bind(spec)?),
        None => None,
    };
    let mut spool = match &cfg.spool_dir {
        Some(dir) => Some(SpoolTracker::open(dir, cfg.rows, cfg.cols, cfg.codec)?),
        None => None,
    };
    let mut core = HolderCore::new(cfg.rows, cfg.cols, cfg.codec, hooks);
    let mut stdio = if cfg.stdio_cord {
        let mut s = StdioCord::open()?;
        for bf in core.bootstrap_frames() {
            s.queue_frame(&bf);
        }
        if let Some(sp) = &spool {
            for sf in sp.pending_frames() {
                s.queue_frame(&sf);
            }
        }
        s.flush_tx();
        Some(s)
    } else {
        None
    };
    if let Some(tx) = &cfg.ready_notify {
        let _ = tx.send(HolderReady {
            web_addr: web.as_ref().map(|w| w.addr),
            web_keys: web.as_ref().map(|w| w.keys.clone()),
            socket_ready: listener.is_some(),
            child_pid: child.pid,
        });
    }

    let mut clients: Vec<UnixClient> = Vec::new();
    let mut beat_deadline: Option<Instant> = None;
    let mut orphan_deadline: Option<Instant> = None;
    let mut buf = [0u8; 8192];
    let mut exit_code = 0i32;
    let mut tombstoned = false;

    loop {
        if let Some(code) = child.try_wait() {
            exit_code = code;
            break;
        }
        let attached = clients.len()
            + web.as_ref().map_or(0, |w| w.clients.len())
            + usize::from(stdio.as_ref().is_some_and(|s| !s.closed));
        if attached == 0 {
            if let Some(ttl) = cfg.orphan_ttl_ms {
                let dl = orphan_deadline.get_or_insert_with(|| Instant::now() + Duration::from_millis(ttl));
                if Instant::now() >= *dl {
                    exit_code = reap_child(&child, Duration::from_millis(250));
                    break;
                }
            }
        } else {
            orphan_deadline = None;
        }
        let mut fds = Vec::with_capacity(6 + clients.len() + web.as_ref().map_or(0, |w| w.clients.len()));
        let pty_ev = libc::POLLIN | if core.input_ring.needs_pollout() { libc::POLLOUT } else { 0 };
        fds.push(libc::pollfd { fd: child.master, events: pty_ev, revents: 0 });
        let wake_idx = cfg.wake_fd.map(|fd| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            idx
        });
        let stdio_in_idx = stdio.as_ref().filter(|s| !s.closed).map(|s| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd: s.in_fd, events: libc::POLLIN, revents: 0 });
            idx
        });
        let stdio_out_idx = stdio.as_ref().filter(|s| !s.closed && !s.tx.is_empty()).map(|s| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd: s.out_fd, events: libc::POLLOUT, revents: 0 });
            idx
        });
        let listen_idx = listener.as_ref().map(|l| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            idx
        });
        let web_listen_idx = web.as_ref().map(|w| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd: w.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            idx
        });
        let client_base = fds.len();
        let polled_unix_len = clients.len();
        for c in &clients {
            let ev = libc::POLLIN | if !c.tx.is_empty() { libc::POLLOUT } else { 0 };
            fds.push(libc::pollfd { fd: c.stream.as_raw_fd(), events: ev, revents: 0 });
        }
        let web_client_base = fds.len();
        let polled_web_len = web.as_ref().map_or(0, |w| w.clients.len());
        if let Some(w) = &web {
            for c in &w.clients {
                let ev = libc::POLLIN | if !c.tx.is_empty() { libc::POLLOUT } else { 0 };
                fds.push(libc::pollfd { fd: c.stream.as_raw_fd(), events: ev, revents: 0 });
            }
        }

        let next_dl = match (beat_deadline, orphan_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let timeout_ms: libc::c_int = match next_dl {
            Some(dl) => dl.saturating_duration_since(Instant::now()).as_millis().clamp(1, i32::MAX as u128) as libc::c_int,
            None => -1,
        };
        let pr = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if pr < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error());
        }

        if let Some(wi) = wake_idx {
            if (fds[wi].revents & libc::POLLIN) != 0 {
                drain_wake_fd(fds[wi].fd);
                flush_hook_input(&mut core, &child);
            }
        }
        if (fds[0].revents & libc::POLLOUT) != 0 {
            core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
        }
        if (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            match child.read_nonblocking(&mut buf) {
                Ok(None) => {
                    exit_code = child.wait_exit();
                    break;
                }
                Ok(Some(0)) => {}
                Ok(Some(n)) => {
                    if let Some(bp) = core.on_pty_output(&buf[..n]) {
                        broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &WireFrame::Event(DnEvent::InputBackpressure(bp)), false);
                    }
                    if core.vt.modes.pending_bell {
                        core.vt.modes.pending_bell = false;
                        broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &WireFrame::Event(DnEvent::Bell), false);
                    }
                    if beat_deadline.is_none() {
                        beat_deadline = Some(Instant::now() + Duration::from_nanos(BEAT_NS));
                    }
                    core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
                }
                Err(_) => break,
            }
        }

        if let Some(s) = &mut stdio {
            if stdio_out_idx.is_some_and(|i| (fds[i].revents & libc::POLLOUT) != 0) {
                s.flush_tx();
            }
            if stdio_in_idx.is_some_and(|i| (fds[i].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0) {
                s.read_ready(&mut buf);
                let mut replies = Vec::new();
                while let Ok(Some((frame, used))) = WireFrame::decode(&s.rx) {
                    s.rx.drain(..used);
                    let res = core.handle_client_frame(s.caps(), &mut s.scroll_up, frame);
                    tombstoned |= apply_outcome(&mut core, &child, cfg, spool.as_mut(), res, &mut s.detached, &mut replies);
                }
                for rf in replies { s.queue_frame(&rf); }
                s.flush_tx();
                flush_hook_input(&mut core, &child);
            }
        }

        if let Some(li) = listen_idx {
            if (fds[li].revents & libc::POLLIN) != 0 {
                if let Some(l) = &listener {
                    while let Ok((stream, _)) = l.accept() {
                        let _ = set_nonblocking(stream.as_raw_fd());
                        clients.push(UnixClient { stream, rx: Vec::new(), tx: Vec::new(), client_caps: None, scroll_up: 0, detached: false, closed: false });
                    }
                }
            }
        }
        if let Some(wli) = web_listen_idx {
            if (fds[wli].revents & libc::POLLIN) != 0 {
                if let Some(w) = &mut web { w.accept_ready(); }
            }
        }

        for (idx, c) in clients.iter_mut().take(polled_unix_len).enumerate() {
            let rev = fds[client_base + idx].revents;
            if (rev & libc::POLLOUT) != 0 && !c.tx.is_empty() {
                match c.stream.write(&c.tx) {
                    Ok(n) => { c.tx.drain(..n); }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => c.closed = true,
                }
            }
            if (rev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                match c.stream.read(&mut buf) {
                    Ok(0) => c.closed = true,
                    Ok(n) => c.rx.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => c.closed = true,
                }
                if c.client_caps.is_none() {
                    match decode_handshake(&c.rx) {
                        Ok(Some(cb)) => {
                            c.rx.drain(..9);
                            c.client_caps = Some(cb);
                            for bf in core.bootstrap_frames() { c.queue_frame(&bf); }
                            if let Some(sp) = &spool {
                                for sf in sp.pending_frames() { c.queue_frame(&sf); }
                            }
                        }
                        Ok(None) => {}
                        Err(_) => c.closed = true,
                    }
                }
                if let Some(cb) = c.client_caps {
                    let mut replies = Vec::new();
                    while let Ok(Some((frame, used))) = WireFrame::decode(&c.rx) {
                        c.rx.drain(..used);
                        let res = core.handle_client_frame(cb, &mut c.scroll_up, frame);
                        tombstoned |= apply_outcome(&mut core, &child, cfg, spool.as_mut(), res, &mut c.detached, &mut replies);
                    }
                    for rf in replies { c.queue_frame(&rf); }
                    flush_hook_input(&mut core, &child);
                }
            }
        }
        clients.retain(|c| !c.closed);

        if let Some(w) = &mut web {
            for idx in 0..polled_web_len {
                let rev = fds[web_client_base + idx].revents;
                let (upgraded, incoming) = w.service_client(idx, rev, &mut buf);
                if upgraded {
                    for bf in core.bootstrap_frames() { w.clients[idx].queue_wire(&bf); }
                    if let Some(sp) = &spool {
                        for sf in sp.pending_frames() { w.clients[idx].queue_wire(&sf); }
                    }
                    w.clients[idx].flush_tx();
                }
                let mut replies = Vec::new();
                let cb = w.clients[idx].client_caps;
                for frame in incoming {
                    let res = core.handle_client_frame(cb, &mut w.clients[idx].scroll_up, frame);
                    tombstoned |= apply_outcome(&mut core, &child, cfg, spool.as_mut(), res, &mut w.clients[idx].detached, &mut replies);
                }
                for rf in replies { w.clients[idx].queue_wire(&rf); }
                w.clients[idx].flush_tx();
            }
            w.clients.retain(|c| !c.closed);
        }

        if tombstoned {
            exit_code = reap_child(&child, Duration::from_millis(250));
            break;
        }
        if beat_deadline.is_some_and(|dl| Instant::now() >= dl) {
            core.vt.release_clear_hold(&mut core.rec);
            if let Some(rec) = core.try_commit_beat() {
                let mut enc = Vec::new();
                rec.encode(&mut enc);
                broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &WireFrame::Frame(enc), true);
            }
            if let Some(sp) = &mut spool {
                for sf in sp.sync(&core, false) {
                    broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &sf, false);
                }
            }
            flush_hook_input(&mut core, &child);
            beat_deadline = None;
        }
    }

    if let Some(rec) = core.try_commit_beat() {
        let mut enc = Vec::new();
        rec.encode(&mut enc);
        broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &WireFrame::Frame(enc), true);
    }
    if tombstoned {
        if let Some(sp) = &spool {
            let _ = std::fs::remove_dir_all(sp.dir.dir());
        }
    } else if let Some(sp) = &mut spool {
        for sf in sp.sync(&core, true) {
            broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &sf, false);
        }
    }
    core.hooks.on_child_exit(exit_code);
    broadcast(&mut clients, web.as_mut(), stdio.as_mut(), &WireFrame::Event(DnEvent::ChildExit(exit_code)), false);
    flush_all_clients(&mut clients, web.as_mut(), stdio.as_mut(), Duration::from_millis(250));
    if let Some(path) = &cfg.socket_path {
        let _ = std::fs::remove_file(path);
    }
    Ok((exit_code, core.rec))
}

fn flush_hook_input<H: HolderHooks>(core: &mut HolderCore<H>, child: &PtyChild) {
    while let Some(queued) = core.hooks.poll_queued_input() {
        let _ = core.input_ring.push(&queued);
    }
    core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
}

fn broadcast(clients: &mut [UnixClient], web: Option<&mut WebServer>, stdio: Option<&mut StdioCord>, frame: &WireFrame, skip_detached: bool) {
    let encoded = frame.encode();
    for c in clients {
        if c.client_caps.is_some() && !(skip_detached && c.detached) {
            c.tx.extend_from_slice(&encoded);
        }
    }
    if let Some(w) = web {
        w.broadcast(frame, skip_detached);
    }
    if let Some(s) = stdio {
        if !s.closed && !(skip_detached && s.detached) {
            s.tx.extend_from_slice(&encoded);
            s.flush_tx();
        }
    }
}

fn flush_all_clients(clients: &mut [UnixClient], mut web: Option<&mut WebServer>, mut stdio: Option<&mut StdioCord>, budget: Duration) {
    let deadline = Instant::now() + budget;
    loop {
        let mut pending = false;
        for c in clients.iter_mut() {
            if !c.closed && !c.tx.is_empty() {
                match c.stream.write(&c.tx) {
                    Ok(n) => { c.tx.drain(..n); }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => c.closed = true,
                }
                if !c.closed && !c.tx.is_empty() { pending = true; }
            }
        }
        if let Some(w) = web.as_deref_mut() {
            for c in &mut w.clients {
                if !c.closed && !c.tx.is_empty() {
                    c.flush_tx();
                    if !c.closed && !c.tx.is_empty() { pending = true; }
                }
            }
        }
        if let Some(s) = stdio.as_deref_mut() {
            if !s.closed && !s.tx.is_empty() {
                s.flush_tx();
                if !s.closed && !s.tx.is_empty() { pending = true; }
            }
        }
        if !pending || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
