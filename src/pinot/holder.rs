//! Pure-logic `HolderCore`, `HolderConfig`, and `ClientOutcome` for `pinotcord` v2.0.

pub use super::holder_loop::run_holder;
pub use super::stdio_cord::{drain_pty_final, SpoolTracker};

use super::block::{flags, BeatOp, BeatRecord, KeyframeHeader};
use super::compose::compose_viewport;
use super::glyphs::GlyphTable;
use super::hooks::HolderHooks;
use super::input_encode::{encode_focus, encode_key, encode_paste, route_mouse_stateful, MouseDragState, MouseRoute};
use super::layers::SpatialState;
use super::logical::LogicalArena;
use super::pty_ring::PtyInputRing;
use super::recorder::PinotRecorder;
use super::rle::encode_spatial_keyframe;
use super::vt::PinotVt;
use super::web_http::WebKeys;
use super::wire::{caps, encode_history_slice, ExportFormat, TimedFrameKind, Welcome, WireFrame};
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
            sync_deadline: None,
            default_drag: MouseDragState::default(),
        }
    }

    pub fn on_pty_output(&mut self, raw: &[u8]) -> Option<u16> {
        let filtered = self.hooks.filter_pty_output(raw);
        let bytes = filtered.as_deref().unwrap_or(raw);
        self.vt.feed(&mut self.rec, bytes);
        self.beat_dirty = true;
        let mut bp = None;
        for reply in self.vt.take_query_replies() {
            let (_, w) = self.input_ring.enqueue(&reply);
            if w.is_some() { bp = w; }
        }
        bp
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
            | WireFrame::Sidecar { .. }
            | WireFrame::SpoolChunk { .. }
            | WireFrame::Frag { .. } => {}
        }
        out
    }

    /// Build a canonical `BeatRecord` Full Keyframe encoding `(spatial, visible logical tail)`.
    pub fn build_frame_keyframe_bytes(
        spatial: &SpatialState,
        glyphs: &GlyphTable,
        logical: &LogicalArena,
        logical_head: u64,
        tail_bytes: u32,
        mouse_mode: u8,
    ) -> Vec<u8> {
        let mut ops = Vec::new();
        let take = usize::from(spatial.term_rows).min(logical_head as usize);
        let start = (logical_head as usize).saturating_sub(take);
        if start < logical_head as usize {
            // Send visible logical tail lines cleanly as a single LogicalAppend
            // preceded by KeyframeHeader pointing at `start`.
            let lines = logical.lines[start..logical_head as usize].to_vec();
            ops.push(BeatOp::LogicalAppend(lines));
        }
        let rec = BeatRecord {
            beat_in_block: 0,
            cursor: spatial.cursor,
            flags: flags::KEYFRAME,
            mouse_mode: Some(mouse_mode),
            keyframe: Some(KeyframeHeader {
                logical_line_head: logical_head,
                logical_tail_bytes: tail_bytes,
                undo_arena_offset: 0,
                active_thalt: 0,
                term_rows: spatial.term_rows,
                term_cols: spatial.term_cols,
                spatial_h: spatial.h_spatial,
                spatial_flags: spatial.flags,
                mouse_mode,
                spatial_snapshot: encode_spatial_keyframe(&spatial.grid),
            }),
            differential: None,
            glyphs: Some(glyphs.snapshot()),
            glyph_adds: Vec::new(),
            ops,
        };
        let mut enc = Vec::new();
        rec.encode(&mut enc);
        enc
    }

    /// Bootstrap frames sent on mid-session attach: `DN_WELCOME`, `DN_DICT`, Keyframe `DN_FRAME`.
    /// Uses committed beat state whenever a mid-beat edit is in flight so the next
    /// committed `SpatialXor` delta aligns cell-for-cell.
    pub fn bootstrap_frames(&self) -> [WireFrame; 3] {
        let (sp, gl, lh, tb, mm) = if self.beat_dirty && !self.rec.will_force_keyframe() {
            self.rec.committed_resync_state()
        } else {
            (
                self.rec.spatial_curr.clone(),
                self.rec.glyphs.clone(),
                self.rec.logical.len() as u64,
                self.rec.current_tail_bytes(),
                self.rec.mouse_mode,
            )
        };
        let mut dict_bytes = Vec::new();
        gl.snapshot().encode(&mut dict_bytes);
        let frame_bytes =
            Self::build_frame_keyframe_bytes(&sp, &gl, &self.rec.logical, lh, tb, mm);
        let mut welcome = self.welcome();
        welcome.rows = sp.term_rows;
        welcome.cols = sp.term_cols;
        welcome.h_spatial = sp.h_spatial;
        welcome.logical_lines = lh;
        welcome.epoch = gl.epoch;
        [
            WireFrame::Welcome(welcome),
            WireFrame::Dict(dict_bytes),
            WireFrame::Frame(frame_bytes),
        ]
    }

    pub fn current_abs_tick(&self) -> u64 {
        super::Tick::from_beat(self.rec.beat).0
    }

    pub fn timed_resync_frame(&self, kind: TimedFrameKind) -> WireFrame {
        let (sp, gl, lh, tb, mm) = if self.beat_dirty && !self.rec.will_force_keyframe() {
            self.rec.committed_resync_state()
        } else {
            (
                self.rec.spatial_curr.clone(),
                self.rec.glyphs.clone(),
                self.rec.logical.len() as u64,
                self.rec.current_tail_bytes(),
                self.rec.mouse_mode,
            )
        };
        let mut dict_bytes = Vec::new();
        gl.snapshot().encode(&mut dict_bytes);
        let frame_bytes =
            Self::build_frame_keyframe_bytes(&sp, &gl, &self.rec.logical, lh, tb, mm);
        WireFrame::TimedFrame {
            kind,
            abs_tick: self.current_abs_tick(),
            snapshot_gen: self.snapshot_gen,
            dict_bytes,
            frame_bytes,
        }
    }

    pub fn catchup_frames(&self) -> Vec<WireFrame> {
        super::catchup::build_catchup_wire_frames(
            &self.rec.finish(),
            self.welcome(),
            self.snapshot_gen,
            self.timed_resync_frame(TimedFrameKind::LiveResync),
        )
    }

    pub fn timed_live_frame(&self, abs_beat: u64, rec_bytes: Vec<u8>) -> WireFrame {
        WireFrame::TimedFrame {
            kind: TimedFrameKind::Live,
            abs_tick: super::Tick::from_beat(abs_beat).0,
            snapshot_gen: self.snapshot_gen,
            dict_bytes: Vec::new(),
            frame_bytes: rec_bytes,
        }
    }

    pub fn timed_seek_frame(&self, tick: u64) -> crate::Result<WireFrame> {
        let sf = super::live_seek::seek_recorder_tick(&self.rec, super::Tick(tick))?;
        Ok(WireFrame::TimedFrame {
            kind: TimedFrameKind::SeekPreview,
            abs_tick: tick,
            snapshot_gen: self.snapshot_gen,
            dict_bytes: sf.dict_bytes,
            frame_bytes: sf.frame_bytes,
        })
    }

    /// Build a real `DN_HISTORY` slice for `thalt_slot`.
    pub fn history_frame(&self, thalt_slot: u32, before_line: u64, count: u16) -> WireFrame {
        let lines = if thalt_slot == self.rec.active_thalt {
            self.rec.logical.lines.as_slice()
        } else {
            self.rec.thalt_slots.get(thalt_slot as usize).map_or(&[][..], Vec::as_slice)
        };
        let total = lines.len();
        let skip = if thalt_slot == 0 {
            usize::from(self.rec.logical.inherited_rows).min(total)
        } else {
            0
        };
        let end = if before_line == 0 { total } else { (before_line as usize).min(total) };
        let start = end.saturating_sub(usize::from(count)).max(skip);
        WireFrame::History(encode_history_slice(thalt_slot, start as u64, &self.rec.logical.osc8, &lines[start..end]))
    }

    pub fn pre_switch_history_frame(&self, rec: &BeatRecord) -> Option<WireFrame> {
        rec.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { .. })).then(|| {
            let slot = self.rec.active_thalt;
            let skip = if slot == 0 { usize::from(self.rec.logical.inherited_rows).min(self.rec.logical.len()) } else { 0 };
            WireFrame::History(encode_history_slice(slot, skip as u64, &self.rec.logical.osc8, &self.rec.logical.lines[skip..]))
        })
    }

    /// Compose current live screen for log export / diagnostics.
    pub fn compose_current(&mut self) -> super::compose::ComposedView {
        let w = self.rec.spatial_curr.term_cols.max(1);
        let h = self.rec.spatial_curr.term_rows.max(1);
        let mut gl = self.rec.glyphs.clone();
        compose_viewport(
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
        self.beat_dirty && !self.vt.sync_held()
    }

    pub fn try_commit_beat(&mut self) -> Option<BeatRecord> {
        let elapsed_ns = self.start_time.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.try_commit_beat_at(elapsed_ns)
    }

    /// Commit any dirty beat at wall-clock `elapsed_ns`, advancing monotonically
    /// (`>= prev + 1`) without emitting empty filler records across idle gaps.
    pub fn try_commit_beat_at(&mut self, elapsed_ns: u64) -> Option<BeatRecord> {
        if !self.beat_dirty {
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
        if self.rec.glyphs.epoch != prev_epoch || rec.as_ref().is_some_and(BeatRecord::is_keyframe) {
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
