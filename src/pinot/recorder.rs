//! Publish only changes. Every recorded picture is either a Full Keyframe
//! (defining its active non-ASCII glyphs inline via `0xF5` and establishing
//! the XOR barrier) or relative to that Full Keyframe. Exactly two `Screen`
//! buffers (`spatial_curr` and `spatial_kf`) are owned at any time.
use super::block::{BeatOp, PinotBlock, SubBeatEntry};
use super::glyphs::GlyphTable;
use super::layers::SpatialState;
use super::logical::{LineRecord, LogicalArena, StyleSpan};
use super::mouse::MouseCoalescer;
use super::undo::{UndoArena, UndoEntry};
use super::Codec;
use std::collections::BTreeMap;

/// Pure-Rust stateful 16 Hz Quad-Stream Pinot recorder.
pub struct PinotRecorder {
    pub logical: LogicalArena,
    pub(super) active_thalt: u32,
    pub(super) thalt_slots: Vec<Vec<LineRecord>>,
    pub(super) thalt_lru: super::thalt_fp::ThaltLruCache,
    pub undo: UndoArena,
    pub spatial_curr: SpatialState,
    pub(super) spatial_kf: SpatialState,
    pub(super) kf_meta: (u16, u16, u8),
    pub(super) committed_glyph_len: usize,
    pub glyphs: GlyphTable,
    pub(super) kf_newcomers: Vec<Vec<String>>,
    pub mouse: MouseCoalescer,
    pub mouse_mode: u8,
    pub beat: u64,
    pub(super) band_compared: bool,
    pub changed_cells: Option<(usize, usize)>,
    pub(super) committed_logical_len: u64,
    pub(super) committed_tail_bytes: u32,
    pub(super) committed_tail_hard_nl: bool,
    pub(super) pending_patches: BTreeMap<u64, LineRecord>,
    pub(super) erased: Vec<(u64, u64)>,
    pub(super) pending_logical_ops: Vec<BeatOp>,
    pub(super) pending_spatial_resize: Option<UndoEntry>,
    pub(super) overwrite_row: bool,
    pub(super) initial_order: Vec<(u16, u16)>,
    pub(super) pending_picture_ops: Vec<BeatOp>,
    pub(super) pending_subbeats: Vec<SubBeatEntry>,
    pub(super) pending_subbeats_burst: bool,
    pub(super) spinners: super::spinner::SpinnerTracker,
    pub(super) mono_ns: u64,
    pub(super) last_band_top: u16,
    /// Deferred `(active, vt_row, col, glyph_id)` updates synced back into `PinotVt`.
    pub(super) vt_cell_sync: Vec<(u8, u16, u16, u32)>,
    pub(super) pending_resize_barrier: bool,
    pub(super) pending_alt_barrier: bool,
    pub(super) last_mouse_mode: u8,
    pub(super) logical_gen: u64,
    pub(super) undo_gen: u64,
    pub(super) initial_rows: u16,
    pub(super) initial_cols: u16,
    pub(super) codec: Codec,
    pub(super) blocks: Vec<PinotBlock>,
    pub(super) cur_block: PinotBlock,
    pub(super) committed_any: bool,
    pub(super) full_locations: Vec<(u64, usize, usize)>,
    pub(super) base_bytes: usize,
    pub(super) stream_bytes: usize,
    pub(super) steps_since_anchor: u32,
    pub(super) last_direct_len: usize,
    pub(super) cells_since_direct: usize,
    pub(super) last_rotate_kf: Option<Vec<u8>>,
    pub(super) held: std::collections::HashMap<(usize, usize), (usize, usize)>,
    pub(super) last_spatial: Option<(usize, usize)>,
    pub(super) diff_bounds: Option<(usize, usize)>,
}

impl PinotRecorder {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        let initial = SpatialState::new(rows, cols);
        Self {
            logical: LogicalArena::default(),
            active_thalt: 0,
            thalt_slots: Vec::new(),
            thalt_lru: super::thalt_fp::ThaltLruCache::default(),
            undo: UndoArena::new(),
            spatial_curr: initial.clone(),
            spatial_kf: initial,
            kf_meta: (cols, 0, 0),
            committed_glyph_len: 0,
            glyphs: GlyphTable::new(),
            kf_newcomers: Vec::new(),
            mouse: MouseCoalescer::default(),
            mouse_mode: 0,
            beat: 0,
            band_compared: false,
            changed_cells: None,
            committed_logical_len: 0,
            committed_tail_bytes: 0,
            committed_tail_hard_nl: true,
            pending_patches: BTreeMap::new(),
            erased: Vec::new(),
            pending_logical_ops: Vec::new(),
            initial_order: Vec::new(),
            pending_spatial_resize: None,
            overwrite_row: false,
            pending_picture_ops: Vec::new(),
            pending_subbeats: Vec::new(),
            pending_subbeats_burst: false,
            spinners: super::spinner::SpinnerTracker::default(),
            mono_ns: 0,
            last_band_top: 0,
            vt_cell_sync: Vec::new(),
            pending_resize_barrier: false,
            pending_alt_barrier: false,
            last_mouse_mode: 0,
            logical_gen: 0,
            undo_gen: 0,
            initial_rows: rows,
            initial_cols: cols,
            codec,
            blocks: Vec::new(),
            cur_block: PinotBlock::new(0, cols, 0, 0),
            committed_any: false,
            full_locations: Vec::new(),
            base_bytes: 0,
            stream_bytes: 0,
            steps_since_anchor: 0,
            last_direct_len: 0,
            cells_since_direct: 0,
            last_rotate_kf: None,
            held: Default::default(),
            last_spatial: None,
            diff_bounds: None,
        }
    }

    pub fn set_inherited_rows(&mut self, inherited: u16) {
        self.logical.inherited_rows = inherited;
    }

    pub fn mark_dirty_rows(&mut self, r0: u16, r1: u16) {
        let cols = usize::from(self.spatial_curr.grid.cols);
        self.mark_cells(
            usize::from(r0.min(r1)) * cols,
            (usize::from(r0.max(r1)) + 1) * cols,
        );
    }

    pub(super) fn mark_cells(&mut self, lo: usize, hi: usize) {
        self.changed_cells = Some(
            self.changed_cells
                .map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))),
        );
    }

    pub fn logical_append(&mut self, line: LineRecord) -> u64 {
        self.logical_gen = self.logical_gen.wrapping_add(1);
        self.logical.append(line)
    }

    pub fn snapshot_for_patch(&mut self, line_id: u64) {
        if line_id < self.committed_logical_len && !self.pending_patches.contains_key(&line_id) {
            if let Some(orig) = self.logical.lines.get(line_id as usize) {
                self.pending_patches.insert(line_id, orig.clone());
            }
        }
    }

    pub fn logical_patch(&mut self, line_id: u64, new_line: LineRecord) {
        self.snapshot_for_patch(line_id);
        if let Some(slot) = self.logical.lines.get_mut(line_id as usize) {
            let (ver, prev_u) = (slot.version, slot.prev_undo_off);
            *slot = new_line;
            slot.version = ver;
            slot.prev_undo_off = prev_u;
            self.logical_gen = self.logical_gen.wrapping_add(1);
        }
    }

    pub fn logical_append_tail(&mut self, text: &str, style: StyleSpan, hard_newline: bool) {
        if self.logical.lines.is_empty()
            || self.logical.lines.last().is_some_and(|l| l.hard_newline)
        {
            let mut l = LineRecord::plain("", false);
            l.push_styled(text, style);
            l.hard_newline = hard_newline;
            self.logical.append(l);
            self.logical_gen = self.logical_gen.wrapping_add(1);
            return;
        }
        if let Some(tail) = self.logical.lines.last_mut() {
            tail.push_styled(text, style);
            if hard_newline {
                tail.hard_newline = true;
            }
            self.logical_gen = self.logical_gen.wrapping_add(1);
        }
    }

    pub fn logical_truncate(&mut self, new_count: u64) {
        let mut start = None;
        for (i, line) in self.logical.lines.iter_mut().enumerate().skip(new_count as usize) {
            if !line.truncated {
                start.get_or_insert(i as u64);
                line.truncated = true;
            } else if let Some(lo) = start.take() {
                self.erased.push((lo, i as u64));
            }
        }
        if let Some(lo) = start {
            self.erased.push((lo, self.logical.len() as u64));
        }
        self.logical_gen = self.logical_gen.wrapping_add(1);
    }

    pub fn resize_spatial(
        &mut self,
        new_w: u16,
        new_h_spatial: u16,
        new_term_rows: u16,
        new_flags: u8,
        is_alt: bool,
    ) {
        let clamped_h = new_h_spatial.min(new_term_rows);
        if self.spatial_curr.term_cols == new_w
            && self.spatial_curr.h_spatial == clamped_h
            && self.spatial_curr.term_rows == new_term_rows
            && self.spatial_curr.flags == new_flags
        {
            return;
        }
        let steps = self.close_steps(true);
        if !steps.is_empty() {
            if self.pending_spatial_resize.is_some() {
                let g = &self.spatial_curr;
                self.pending_picture_ops.push(BeatOp::SpatialResize {
                    new_w: g.term_cols,
                    new_h_spatial: g.h_spatial,
                    new_term_rows: g.term_rows,
                    flags: g.flags,
                    prev_spatial_undo_off: 0,
                    kf_planes: Vec::new(),
                });
            }
            self.pending_picture_ops.push(BeatOp::SubBeat(steps));
        }
        if self.pending_spatial_resize.is_none()
            && (self.committed_any || !self.pending_picture_ops.is_empty())
        {
            let base = if self.committed_any {
                &self.spatial_kf
            } else {
                &self.spatial_curr
            };
            self.pending_spatial_resize = Some(UndoEntry::SpatialResize {
                old_w: base.term_cols,
                old_h_spatial: base.h_spatial,
                old_term_rows: base.term_rows,
                old_flags: base.flags,
                old_planes: Vec::new(),
            });
        }
        let term_resized = self.spatial_curr.term_cols != new_w
            || self.spatial_curr.term_rows != new_term_rows;
        if self.spatial_curr.h_spatial != clamped_h || term_resized || is_alt {
            self.spinners.clear_all();
            self.vt_cell_sync.clear();
        }
        self.spatial_kf
            .resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        self.spatial_curr
            .resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        if is_alt {
            self.pending_alt_barrier = true;
        } else if term_resized {
            self.pending_resize_barrier = true;
        }
        self.changed_cells = Some((0, self.spatial_curr.grid.cells()));
    }

    pub fn current_tail_bytes(&self) -> u32 {
        self.logical.lines.last().map_or(0, |l| l.text.len() as u32)
    }

    pub fn has_active_spinners(&self) -> bool {
        self.spinners.has_active()
    }

    #[cfg(all(unix, not(target_arch = "wasm32")))]
    pub(super) fn set_monotonic_ns(&mut self, elapsed_ns: u64) {
        self.mono_ns = self.mono_ns.max(elapsed_ns);
    }

    #[cfg(all(unix, not(target_arch = "wasm32")))]
    pub(crate) fn will_force_keyframe(&self) -> bool {
        !self.committed_any
            || self.pending_resize_barrier
            || self.pending_alt_barrier
            || self.keyframe_geometry_differs()
    }
}
