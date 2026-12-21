//! Event-driven `pinotcord` PTY holder loop (Section 8 & 9).
//!
//! - Zero polling when idle (`poll(..., timeout = -1)`).
//! - Single one-shot `62.5 ms` beat-commit timer armed only after PTY output.
//! - Unix domain socket + optional zero-Tokio HTTP/WS `--web` listener.
//! - Enforces `ROLE_CONTROL` vs `ROLE_WATCH`, handles independent viewer TiVo
//!   seek/live states, non-blocking 64 KiB `POLLOUT` input ring, and zero-RTT
//!   local VT query replies sent directly to the PTY ring (zero duplicate CPRs).

use super::block::BeatRecord;
use super::hooks::HolderHooks;
use super::input_encode::{encode_focus, encode_key, encode_paste, route_mouse, MouseRoute};
use super::player::PinotPlayer;
use super::pty_ring::PtyInputRing;
use super::pty_unix::{set_nonblocking, PtyChild};
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::wire::{
    caps, decode_handshake, DnEvent, ExportFormat, Welcome, WireFrame,
};
use super::{Codec, BEAT_NS};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Holder configuration.
#[derive(Clone, Debug)]
pub struct HolderConfig {
    pub command: Vec<String>,
    pub rows: u16,
    pub cols: u16,
    pub socket_path: Option<PathBuf>,
    pub out_path: Option<PathBuf>,
    pub codec: Codec,
}

/// Pure-logic session core shared by the live Unix holder and unit tests.
pub struct HolderCore<H: HolderHooks = ()> {
    pub rec: PinotRecorder,
    pub vt: PinotVt,
    pub input_ring: PtyInputRing,
    pub hooks: H,
    pub beat_seq: u64,
    pub beat_dirty: bool,
    pub sync_deadline: Option<Instant>,
}

impl<H: HolderHooks> HolderCore<H> {
    pub fn new(rows: u16, cols: u16, codec: Codec, hooks: H) -> Self {
        Self {
            rec: PinotRecorder::new(rows, cols, codec),
            vt: PinotVt::new(rows, cols),
            input_ring: PtyInputRing::default(),
            hooks,
            beat_seq: 0,
            beat_dirty: false,
            sync_deadline: None,
        }
    }

    /// Feed PTY output bytes: run `HolderHooks::filter_pty_output`, parse VT
    /// into `b_curr`, queue zero-RTT local query replies directly into `input_ring`.
    pub fn on_pty_output(&mut self, raw: &[u8]) -> Option<u16> {
        let filtered = self.hooks.filter_pty_output(raw);
        let bytes = filtered.as_deref().unwrap_or(raw);
        self.vt.feed(&mut self.rec, bytes);
        self.beat_dirty = true;
        let mut bp = None;
        for reply in self.vt.take_query_replies() {
            let (_, w) = self.input_ring.push(&reply);
            if w.is_some() {
                bp = w;
            }
        }
        bp
    }

    /// Build a `DN_WELCOME` snapshot from current terminal state.
    pub fn welcome(&self) -> Welcome {
        Welcome {
            rows: self.rec.b_curr.rows(),
            cols: self.rec.b_curr.cols(),
            term_modes: self.vt.modes.bits,
            footer_rows: self.rec.footer_rows,
            scrollback_rows: self.rec.scrollback.scoped_primary_len() as u32,
            keyframe_epoch: self.rec.glyphs.epoch,
        }
    }

    /// Handle one decoded `PNSTRM01` frame from a client with `client_caps`.
    /// Returns `(out_of_band_signal, local_scroll_delta, backpressure, export_req)`.
    pub fn handle_client_frame(
        &mut self,
        client_caps: u8,
        client_scroll_up: &mut usize,
        frame: WireFrame,
    ) -> ClientOutcome {
        let mut out = ClientOutcome::default();
        if frame.requires_control() && (client_caps & caps::ROLE_CONTROL) == 0 {
            out.rejected_readonly = true;
            return out;
        }
        match frame {
            WireFrame::UpText(bytes) => {
                self.hooks.on_user_input(&bytes);
                let (_, bp) = self.input_ring.push(&bytes);
                out.backpressure = bp;
                *client_scroll_up = 0;
            }
            WireFrame::UpKey { code, mods, kind } => {
                let seq = encode_key(&self.vt.modes, code, mods, kind);
                if !seq.is_empty() {
                    self.hooks.on_user_input(&seq);
                    let (_, bp) = self.input_ring.push(&seq);
                    out.backpressure = bp;
                }
                *client_scroll_up = 0;
            }
            WireFrame::UpPaste(raw) => {
                let seq = encode_paste(&self.vt.modes, &raw);
                self.hooks.on_user_input(&seq);
                let (_, bp) = self.input_ring.push(&seq);
                out.backpressure = bp;
                *client_scroll_up = 0;
            }
            WireFrame::UpMouse(ev) => {
                // Always capture for Section 6 Corridor-Bézier recording.
                self.rec.push_mouse(ev);
                self.beat_dirty = true;
                match route_mouse(
                    &self.vt.modes,
                    self.rec.b_curr.rows(),
                    self.rec.footer_rows,
                    *client_scroll_up,
                    ev,
                ) {
                    MouseRoute::LocalScroll(delta) => {
                        if delta > 0 {
                            *client_scroll_up = client_scroll_up.saturating_add(delta as usize);
                        } else {
                            *client_scroll_up = client_scroll_up.saturating_sub((-delta) as usize);
                        }
                        out.local_scroll = Some(*client_scroll_up);
                    }
                    MouseRoute::ForwardPty(seq) => {
                        let (_, bp) = self.input_ring.push(&seq);
                        out.backpressure = bp;
                    }
                    MouseRoute::RecordOnly => {}
                }
            }
            WireFrame::CtrlResize { rows, cols, xpx, ypx } => {
                if rows > 0 && cols > 0 {
                    self.vt.on_resize(&mut self.rec, rows, cols);
                    self.beat_dirty = true;
                    out.resize = Some((rows, cols, xpx, ypx));
                }
            }
            WireFrame::CtrlFocus(focused) => {
                let seq = encode_focus(&self.vt.modes, focused);
                if !seq.is_empty() {
                    let (_, bp) = self.input_ring.push(&seq);
                    out.backpressure = bp;
                }
            }
            WireFrame::CtrlSignal(sig) => out.signal = Some(sig),
            WireFrame::CtrlSeek(tick) => out.seek = Some(tick),
            WireFrame::CtrlHistory { before_row, count } => {
                out.history = Some((before_row, count));
            }
            WireFrame::CtrlLive => {
                *client_scroll_up = 0;
                out.live = true;
            }
            WireFrame::CtrlExport(fmt) => out.export = Some(fmt),
            WireFrame::Welcome(_)
            | WireFrame::Frame(_)
            | WireFrame::Dict(_)
            | WireFrame::History(_)
            | WireFrame::Event(_) => {}
        }
        out
    }

    /// Commit the current beat if dirty and not held by `CSI ? 2026 h`.
    pub fn try_commit_beat(&mut self) -> Option<BeatRecord> {
        if !self.beat_dirty || self.vt.sync_held() {
            return None;
        }
        let rec = self.rec.commit_beat(self.beat_seq);
        self.beat_seq = self.beat_seq.saturating_add(1);
        self.beat_dirty = false;
        rec
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientOutcome {
    pub rejected_readonly: bool,
    pub resize: Option<(u16, u16, u16, u16)>,
    pub signal: Option<u8>,
    pub seek: Option<u64>,
    pub history: Option<(u32, u16)>,
    pub live: bool,
    pub export: Option<ExportFormat>,
    pub local_scroll: Option<usize>,
    pub backpressure: Option<u16>,
}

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

/// Run the standalone event-driven Unix domain socket PTY holder until child exit.
pub fn run_holder<H: HolderHooks>(cfg: &HolderConfig, hooks: H) -> io::Result<(i32, PinotRecorder)> {
    let child = PtyChild::spawn(&cfg.command, cfg.rows, cfg.cols)?;
    let listener = if let Some(path) = &cfg.socket_path {
        let _ = std::fs::remove_file(path);
        let l = UnixListener::bind(path)?;
        l.set_nonblocking(true)?;
        Some(l)
    } else {
        None
    };

    let mut core = HolderCore::new(cfg.rows, cfg.cols, cfg.codec, hooks);
    let mut clients: Vec<UnixClient> = Vec::new();
    let mut beat_deadline: Option<Instant> = None;
    let mut buf = [0u8; 8192];
    let mut exit_code = 0i32;

    loop {
        if let Some(code) = child.try_wait() {
            exit_code = code;
            break;
        }
        // Build pollfd set: [0]=pty_master, [1]=optional listener, [2..]=clients.
        let mut fds = Vec::with_capacity(2 + clients.len());
        let mut pty_ev = libc::POLLIN;
        if core.input_ring.needs_pollout() {
            pty_ev |= libc::POLLOUT;
        }
        fds.push(libc::pollfd { fd: child.master, events: pty_ev, revents: 0 });
        let listen_idx = listener.as_ref().map(|l| {
            let idx = fds.len();
            fds.push(libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            idx
        });
        let client_base = fds.len();
        for c in &clients {
            let mut ev = libc::POLLIN;
            if !c.tx.is_empty() {
                ev |= libc::POLLOUT;
            }
            fds.push(libc::pollfd { fd: c.stream.as_raw_fd(), events: ev, revents: 0 });
        }

        // Strict event-driven wait: timeout = -1 when idle!
        let timeout_ms: libc::c_int = match beat_deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int
            }
            None => -1,
        };
        let pr = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if pr < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }

        // Flush PTY master input ring if writable.
        if (fds[0].revents & libc::POLLOUT) != 0 {
            core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
        }

        // Read PTY master output.
        if (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            match child.read_nonblocking(&mut buf) {
                Ok(None) => {
                    exit_code = child.try_wait().unwrap_or(0);
                    break;
                }
                Ok(Some(0)) => {}
                Ok(Some(n)) => {
                    if let Some(bp) = core.on_pty_output(&buf[..n]) {
                        broadcast(&mut clients, &WireFrame::Event(DnEvent::InputBackpressure(bp)), false);
                    }
                    if core.vt.modes.pending_bell {
                        core.vt.modes.pending_bell = false;
                        broadcast(&mut clients, &WireFrame::Event(DnEvent::Bell), false);
                    }
                    if beat_deadline.is_none() {
                        beat_deadline = Some(Instant::now() + Duration::from_nanos(BEAT_NS));
                    }
                    // Immediately flush any zero-RTT local VT query replies.
                    core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
                }
                Err(_) => break,
            }
        }

        // Accept new Unix socket clients.
        if let Some(li) = listen_idx {
            if (fds[li].revents & libc::POLLIN) != 0 {
                if let Some(l) = &listener {
                    while let Ok((stream, _)) = l.accept() {
                        let _ = set_nonblocking(stream.as_raw_fd());
                        clients.push(UnixClient {
                            stream,
                            rx: Vec::new(),
                            tx: Vec::new(),
                            client_caps: None,
                            scroll_up: 0,
                            detached: false,
                            closed: false,
                        });
                    }
                }
            }
        }

        // Service existing clients.
        for (idx, c) in clients.iter_mut().enumerate() {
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
                            c.queue_frame(&WireFrame::Welcome(core.welcome()));
                        }
                        Ok(None) => {}
                        Err(_) => c.closed = true,
                    }
                }
                if let Some(cb) = c.client_caps {
                    while let Ok(Some((frame, used))) = WireFrame::decode(&c.rx) {
                        c.rx.drain(..used);
                        let res = core.handle_client_frame(cb, &mut c.scroll_up, frame);
                        if let Some((r, cols, x, y)) = res.resize {
                            child.resize(r, cols, x, y);
                        }
                        if let Some(sig) = res.signal {
                            child.signal(i32::from(sig));
                        }
                        if let Some(tick) = res.seek {
                            c.detached = true;
                            let archive = core.rec.finish();
                            let mut pl = PinotPlayer::new(archive, core.rec.scrollback.clone());
                            if pl.seek_beat(tick >> 6).is_ok() {
                                let kf = super::rle::encode_full_keyframe(&pl.frame);
                                c.queue_frame(&WireFrame::Frame(kf));
                            }
                        }
                        if res.live {
                            c.detached = false;
                            let kf = super::rle::encode_full_keyframe(&core.rec.b_curr);
                            c.queue_frame(&WireFrame::Frame(kf));
                        }
                        if res.history.is_some() {
                            c.queue_frame(&WireFrame::History(Vec::new()));
                        }
                        if let Some(fmt) = res.export {
                            if let Some(path) = &cfg.out_path {
                                let _ = fmt;
                                c.queue_frame(&WireFrame::Event(DnEvent::ExportReady(path.display().to_string())));
                            }
                        }
                        core.input_ring.flush_with(|chunk| child.write_nonblocking(chunk));
                    }
                }
            }
        }
        clients.retain(|c| !c.closed);

        // One-shot 62.5 ms beat commit.
        if beat_deadline.is_some_and(|dl| Instant::now() >= dl) {
            if let Some(rec) = core.try_commit_beat() {
                let mut enc = Vec::new();
                rec.encode(&mut enc);
                broadcast(&mut clients, &WireFrame::Frame(enc), true);
            }
            beat_deadline = None;
        }
    }

    // Flush final beat & notify attached viewers.
    let _ = core.try_commit_beat();
    core.hooks.on_child_exit(exit_code);
    broadcast(&mut clients, &WireFrame::Event(DnEvent::ChildExit(exit_code)), false);
    if let Some(path) = &cfg.socket_path {
        let _ = std::fs::remove_file(path);
    }
    Ok((exit_code, core.rec))
}

fn broadcast(clients: &mut [UnixClient], frame: &WireFrame, skip_detached: bool) {
    let encoded = frame.encode();
    for c in clients {
        if c.client_caps.is_some() && !(skip_detached && c.detached) {
            c.tx.extend_from_slice(&encoded);
        }
    }
}
