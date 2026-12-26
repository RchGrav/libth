//! Pure-logic `HolderCore`, `HolderConfig`, and `ClientOutcome` for `pinotcord` v2.0.

pub use super::holder_loop::run_holder;
pub use super::stdio_cord::{drain_pty_final, SpoolTracker};

use super::hooks::HolderHooks;
use super::input_encode::{encode_focus, encode_key, encode_paste, route_mouse_stateful, MouseDragState, MouseRoute};
use super::pty_ring::PtyInputRing;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::web_http::WebKeys;
use super::wire::{caps, ExportFormat, Welcome, WireFrame};
use super::Codec;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct HolderReady {
    pub web_addr: Option<SocketAddr>,
    pub web_keys: Option<WebKeys>,
    pub socket_ready: bool,
    pub child_pid: i32,
}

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

pub struct HolderCore<H: HolderHooks = ()> {
    pub rec: PinotRecorder,
    pub vt: PinotVt,
    pub input_ring: PtyInputRing,
    pub hooks: H,
    pub beat_seq: u64,
    pub snapshot_gen: u64,
    pub beat_dirty: bool,
    pub start_time: Instant,
    has_committed: bool,
    last_subbeat_ns: Option<u64>,
    pub sync_deadline: Option<Instant>,
    default_drag: MouseDragState,
}

impl<H: HolderHooks> HolderCore<H> {
    pub fn new(rows: u16, cols: u16, codec: Codec, hooks: H) -> Self {
        Self {
            rec: PinotRecorder::new(rows, cols, codec),
            vt: PinotVt::new(rows, cols),
            input_ring: PtyInputRing::default(),
            hooks,
            beat_seq: 0,
            snapshot_gen: 1,
            beat_dirty: false,
            start_time: Instant::now(),
            has_committed: false,
            last_subbeat_ns: None,
            sync_deadline: None,
            default_drag: MouseDragState::default(),
        }
    }

    pub fn on_pty_output(&mut self, raw: &[u8]) -> Option<u16> {
        let elapsed_ns = self.start_time.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.on_pty_output_at(raw, elapsed_ns)
    }

    pub fn on_pty_output_at(&mut self, raw: &[u8], elapsed_ns: u64) -> Option<u16> {
        self.feed_subbeat_vt_at(raw, elapsed_ns);
        let mut bp = None;
        for reply in self.vt.take_query_replies() {
            let (_, w) = self.input_ring.enqueue(&reply);
            if w.is_some() { bp = w; }
        }
        bp
    }

    /// Feed PTY bytes while coalescing intra-beat bursts inside monotonic
    /// `SUBBEAT_NS` windows into unindexed ordered sub-beats.
    pub(crate) fn feed_subbeat_vt_at(&mut self, raw: &[u8], elapsed_ns: u64) {
        if let Some(prev_ns) = self.last_subbeat_ns {
            if elapsed_ns.saturating_sub(prev_ns) >= super::SUBBEAT_NS
                && self.beat_dirty
                && !self.vt.hold_active()
                && self.rec.spatial_curr.h_spatial > 0
            {
                self.vt.flush_spatial_sync(&mut self.rec);
                self.rec.capture_burst_subbeat();
                self.last_subbeat_ns = Some(elapsed_ns);
            }
        } else {
            self.last_subbeat_ns = Some(elapsed_ns);
        }
        let filtered = self.hooks.filter_pty_output(raw);
        let bytes = filtered.as_deref().unwrap_or(raw);
        self.rec.set_monotonic_ns(elapsed_ns);
        self.vt.feed(&mut self.rec, bytes);
        self.beat_dirty = true;
    }

    pub fn welcome(&self) -> Welcome {
        Welcome {
            rows: self.rec.spatial_curr.term_rows,
            cols: self.rec.spatial_curr.term_cols,
            term_modes: self.vt.modes.bits,
            h_spatial: self.rec.spatial_curr.h_spatial,
            logical_lines: self.rec.logical.len() as u64,
            epoch: self.rec.glyphs.epoch,
            active_thalt: self.rec.active_thalt,
        }
    }

    fn current_y_spatial(&self) -> u16 {
        let h_sp = self.rec.spatial_curr.h_spatial;
        if h_sp == 0 {
            return self.rec.spatial_curr.term_rows;
        }
        if self.rec.spatial_curr.alt_screen() {
            return 0;
        }
        let h_log = self.rec.spatial_curr.term_rows.saturating_sub(h_sp);
        if self.rec.spatial_curr.pinned_bottom() {
            h_log
        } else {
            self.vt.band().map_or(h_log, |(start, _)| start).min(h_log)
        }
    }

    pub fn handle_client_frame(
        &mut self,
        client_caps: u8,
        client_scroll_up: &mut usize,
        frame: WireFrame,
    ) -> ClientOutcome {
        let mut drag = self.default_drag;
        let out = self.handle_client_frame_with_drag(client_caps, client_scroll_up, &mut drag, frame);
        self.default_drag = drag;
        out
    }

    pub fn handle_client_frame_with_drag(
        &mut self,
        client_caps: u8,
        client_scroll_up: &mut usize,
        client_drag: &mut MouseDragState,
        frame: WireFrame,
    ) -> ClientOutcome {
        let mut out = ClientOutcome::default();
        if frame.requires_control() && (client_caps & caps::ROLE_CONTROL) == 0 {
            out.rejected_readonly = true;
            return out;
        }
        match frame {
            WireFrame::UpText(bytes) => {
                let (ok, bp) = self.input_ring.enqueue_all_or_none(&bytes);
                out.backpressure = bp;
                if ok {
                    self.hooks.on_user_input(&bytes);
                    *client_scroll_up = 0;
                }
            }
            WireFrame::UpKey { code, mods, kind } => {
                let seq = encode_key(&self.vt.modes, code, mods, kind);
                if !seq.is_empty() {
                    let (ok, bp) = self.input_ring.enqueue_all_or_none(&seq);
                    out.backpressure = bp;
                    if ok {
                        self.hooks.on_user_input(&seq);
                        *client_scroll_up = 0;
                    }
                } else {
                    *client_scroll_up = 0;
                }
            }
            WireFrame::UpPaste(raw) => {
                let seq = encode_paste(&self.vt.modes, &raw);
                let (ok, bp) = self.input_ring.enqueue_all_or_none(&seq);
                out.backpressure = bp;
                if ok {
                    self.hooks.on_user_input(&seq);
                    *client_scroll_up = 0;
                }
            }
            WireFrame::UpMouse(ev) => {
                self.rec.push_mouse(ev);
                self.beat_dirty = true;
                match route_mouse_stateful(
                    client_drag,
                    &self.vt.modes,
                    self.rec.spatial_curr.h_spatial,
                    self.current_y_spatial(),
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
                        let (_, bp) = self.input_ring.enqueue_all_or_none(&seq);
                        out.backpressure = bp;
                    }
                    MouseRoute::RecordOnly => {}
                }
            }
            WireFrame::CtrlResize { rows, cols, xpx, ypx } => {
                if super::valid_terminal_size(rows, cols) {
                    self.vt.on_resize(&mut self.rec, rows, cols);
                    self.snapshot_gen = self.snapshot_gen.saturating_add(1);
                    self.beat_dirty = true;
                    out.resize = Some((rows, cols, xpx, ypx));
                }
            }
            WireFrame::CtrlFocus(focused) => {
                let seq = encode_focus(&self.vt.modes, focused);
                if !seq.is_empty() {
                    let (_, bp) = self.input_ring.enqueue(&seq);
                    out.backpressure = bp;
                }
            }
            WireFrame::CtrlSignal(sig) => out.signal = Some(sig),
            WireFrame::CtrlSeek(tick) => out.seek = Some(tick),
            WireFrame::CtrlHistory { thalt_slot, before_line, count } => {
                out.history = Some((thalt_slot, before_line, count))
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
            | WireFrame::TimedFrame { .. }
            | WireFrame::SpoolChunk { .. }
            | WireFrame::Frag { .. } => {}
        }
        out
    }

    /// Compose current live screen for log export / diagnostics.
    pub fn compose_current(&mut self) -> super::compose::ComposedView {
        let w = self.rec.spatial_curr.term_cols.max(1);
        let h = self.rec.spatial_curr.term_rows.max(1);
        let mut gl = self.rec.glyphs.clone();
        super::compose::compose_viewport(
            &self.rec.logical,
            self.rec.logical.len() as u64,
            self.rec.current_tail_bytes(),
            &self.rec.spatial_curr,
            &mut gl,
            w,
            h,
            0,
            0,
        )
    }

    #[inline]
    pub fn needs_beat_timer(&self) -> bool {
        (self.beat_dirty || self.rec.spinners.has_active()) && !self.vt.sync_held()
    }

    pub fn try_commit_beat(&mut self) -> Option<super::block::BeatRecord> {
        let elapsed_ns = self.start_time.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.try_commit_beat_at(elapsed_ns)
    }

    /// Commit any dirty beat at wall-clock `elapsed_ns`, advancing monotonically
    /// (`>= prev + 1`) without emitting empty filler records across idle gaps.
    pub fn try_commit_beat_at(&mut self, elapsed_ns: u64) -> Option<super::block::BeatRecord> {
        if !self.beat_dirty && !self.rec.spinners.has_active() {
            return None;
        }
        let wall_beat = elapsed_ns / super::BEAT_NS;
        let target_beat = if self.has_committed {
            wall_beat.max(self.beat_seq)
        } else {
            wall_beat
        };
        let at = self.vt.publication_beat(&mut self.rec, target_beat);
        let Some(beat) = at else {
            self.has_committed = true;
            self.beat_seq = target_beat.saturating_add(1);
            return None;
        };
        let prev_epoch = self.rec.glyphs.epoch;
        let rec = self.rec.commit(beat, true);
        self.beat_dirty = false;
        self.last_subbeat_ns = None;
        if self.rec.glyphs.epoch != prev_epoch || rec.as_ref().is_some_and(super::block::BeatRecord::is_keyframe) {
            self.snapshot_gen = self.snapshot_gen.saturating_add(1);
        }
        if rec.is_some() {
            self.has_committed = true;
            self.beat_seq = beat.saturating_add(1);
        }
        rec
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientOutcome {
    pub rejected_readonly: bool,
    pub resize: Option<(u16, u16, u16, u16)>,
    pub signal: Option<u8>,
    pub seek: Option<u64>,
    pub history: Option<(u32, u64, u16)>,
    pub live: bool,
    pub export: Option<ExportFormat>,
    pub local_scroll: Option<usize>,
    pub backpressure: Option<u16>,
    pub spool_ack: Option<u64>,
    pub tombstone_reap: Option<u8>,
}
