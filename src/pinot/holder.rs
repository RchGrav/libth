//! Pure-logic `HolderCore`, `HolderConfig`, and `ClientOutcome` for `pinotcord`
//! (Unix domain socket + zero-Tokio `--web` `poll` loop lives in `holder_loop.rs`).

pub use super::holder_loop::run_holder;

use super::block::{flags, BeatRecord, ExtraMeta};
use super::glyphs::GlyphTable;
use super::hooks::HolderHooks;
use super::input_encode::{encode_focus, encode_key, encode_paste, route_mouse, MouseRoute};
use super::layers::FrameState;
use super::pty_ring::PtyInputRing;
use super::recorder::PinotRecorder;
use super::rle::encode_full_keyframe;
use super::vt::PinotVt;
use super::web_http::WebKeys;
use super::wire::{caps, encode_history_slice, ExportFormat, Welcome, WireFrame};
use super::{Codec, RecordMode};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Instant;

/// Startup readiness notice (used by tests & CLI `--web` banner).
#[derive(Clone, Debug)]
pub struct HolderReady {
    pub web_addr: Option<SocketAddr>,
    pub web_keys: Option<WebKeys>,
    pub socket_ready: bool,
    pub child_pid: i32,
}

/// Holder configuration.
#[derive(Clone, Debug)]
pub struct HolderConfig {
    pub command: Vec<String>,
    pub rows: u16,
    pub cols: u16,
    pub socket_path: Option<PathBuf>,
    pub out_path: Option<PathBuf>,
    pub web_bind: Option<String>,
    pub ready_notify: Option<Sender<HolderReady>>,
    pub codec: Codec,
    pub stdio_cord: bool,
    pub spool_dir: Option<PathBuf>,
    pub orphan_ttl_ms: Option<u64>,
    pub wake_fd: Option<i32>,
}

impl Default for HolderConfig {
    fn default() -> Self {
        Self {
            command: vec!["/bin/sh".into()],
            rows: 24,
            cols: 80,
            socket_path: None,
            out_path: None,
            web_bind: None,
            ready_notify: None,
            codec: Codec::Zstd,
            stdio_cord: false,
            spool_dir: None,
            orphan_ttl_ms: None,
            wake_fd: None,
        }
    }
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
            WireFrame::CtrlSpoolAck(off) => out.spool_ack = Some(off),
            WireFrame::CtrlTombstoneReap(r) => out.tombstone_reap = Some(r),
            WireFrame::Welcome(_)
            | WireFrame::Frame(_)
            | WireFrame::Dict(_)
            | WireFrame::History(_)
            | WireFrame::Event(_)
            | WireFrame::SpoolChunk { .. } => {}
        }
        out
    }

    /// Build a canonical `BeatRecord` Full Keyframe encoding `frame` for `DN_FRAME`.
    pub fn build_frame_keyframe_bytes(
        frame: &FrameState,
        glyphs: &GlyphTable,
        footer_rows: u16,
        mouse_mode: u8,
    ) -> Vec<u8> {
        let mode = if frame.active != 0 {
            RecordMode::FixedFrame
        } else if footer_rows > 0 {
            RecordMode::HybridComposer
        } else {
            RecordMode::ScrollbackSplit
        };
        let rec = BeatRecord {
            beat_in_block: 0,
            flags: flags::KEYFRAME | ((mode as u8) << flags::MODE_SHIFT),
            flags2: 0,
            cursor: Some((frame.cursor_row, frame.cursor_col, frame.cursor_flags)),
            scrolls: Vec::new(),
            extra: Some(ExtraMeta {
                mouse_mode: Some(mouse_mode),
                footer_rows: Some(footer_rows),
                inherited_rows: None,
                rows: Some(frame.rows()),
                cols: Some(frame.cols()),
                active_screen: Some(frame.active),
            }),
            glyphs: Some(glyphs.snapshot()),
            glyph_adds: Vec::new(),
            payload: encode_full_keyframe(frame),
            anchor_prev_payload: Vec::new(),
            subbeats: Vec::new(),
            mouse: Vec::new(),
        };
        let mut enc = Vec::new();
        rec.encode(&mut enc);
        enc
    }

    /// Bootstrap frames sent on mid-session attach: `DN_WELCOME`, `DN_DICT`, Keyframe `DN_FRAME`.
    pub fn bootstrap_frames(&self) -> [WireFrame; 3] {
        let mut dict_bytes = Vec::new();
        self.rec.glyphs.snapshot().encode(&mut dict_bytes);
        let frame_bytes = Self::build_frame_keyframe_bytes(
            &self.rec.b_curr,
            &self.rec.glyphs,
            self.rec.footer_rows,
            self.rec.mouse_mode,
        );
        [
            WireFrame::Welcome(self.welcome()),
            WireFrame::Dict(dict_bytes),
            WireFrame::Frame(frame_bytes),
        ]
    }

    /// Build a real `DN_HISTORY` frame for `CTRL_HISTORY`.
    pub fn history_frame(&self, before_row: u32, count: u16) -> WireFrame {
        let total = self.rec.scrollback.scoped_primary_len();
        let end = if before_row == 0 { total } else { (before_row as usize).min(total) };
        let rows = self.rec.scrollback.primary_slice(end, usize::from(count));
        let start_row = end.saturating_sub(rows.len()) as u32;
        WireFrame::History(encode_history_slice(start_row, self.rec.glyphs.epoch, rows))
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
    pub spool_ack: Option<u64>,
    pub tombstone_reap: Option<u8>,
}
