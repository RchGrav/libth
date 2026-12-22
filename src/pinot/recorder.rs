//! Publish only changes. Every recorded picture is full or directly relative to the full base.
use super::block::{flags, Differential, BeatOp, BeatRecord, KeyframeHeader, PinotBlock, SubBeatEntry};
use super::glyphs::GlyphTable;
use super::layers::SpatialState;
use super::mouse::MouseCoalescer;
use super::rle::{detect_spatial_rotate, encode_cell_xor_counted, encode_spatial_keyframe};
use super::undo::{UndoArena, UndoEntry};
use super::logical::{LineRecord, LogicalArena, StyleSpan};
use super::{Codec, BLOCK_BEATS};
use std::collections::BTreeMap;

/// Pure-Rust stateful 16fps Quad-Stream Pinot recorder.
pub struct PinotRecorder {
    pub logical: LogicalArena,
    pub undo: UndoArena,
    pub spatial_curr: SpatialState,
    pub(super) spatial_kf: SpatialState,
    pub glyphs: GlyphTable,
    pub mouse: MouseCoalescer,
    pub mouse_mode: u8,
    pub beat: u64,
    pub(super) band_compared: bool,
    pub changed_cells: Option<(usize, usize)>, // half-open, in spatial cell offsets
    pub(super) committed_logical_len: u64,
    pub(super) committed_tail_bytes: u32,
    pub(super) committed_tail_hard_nl: bool,
    pub(super) pending_patches: BTreeMap<u64, LineRecord>,
    pub(super) erased: Vec<(u64, u64)>,
    pub(super) pending_reflows: Vec<super::logical_reflow::LogicalReflowOp>,
    pub(super) pending_spatial_resize: Option<UndoEntry>,
    pub(super) overwrite_row: bool,
    // Cell addresses only. Deferred until an overstrike makes order observable.
    pub(super) initial_order: Vec<(u16,u16)>,
    pending_picture_ops: Vec<BeatOp>,
    pub(super) pending_subbeats: Vec<SubBeatEntry>,
    pending_resize_barrier: bool,
    pending_alt_barrier: bool,
    last_mouse_mode: u8,
    pub(super) logical_gen: u64,
    pub(super) undo_gen: u64,
    pub(super) initial_rows: u16,
    pub(super) initial_cols: u16,
    pub(super) codec: Codec,
    pub(super) blocks: Vec<PinotBlock>,
    pub(super) cur_block: PinotBlock,
    committed_any: bool,
    pub(super) full_locations: Vec<(u64, usize, usize)>,
    pub(super) dict_events: Vec<(usize, usize)>,
    published_epoch: u32,
    pub(super) base_bytes: usize,
    pub(super) stream_bytes: usize,
    pub(super) steps_since_anchor: u32,
    pub(super) last_direct_len: usize,
    pub(super) cells_since_direct: usize,
    pub(super) epoch_remapped_this_beat: bool,
    pub(super) epoch_changed_since_kf: bool,
    pub(super) last_rotate_kf: Option<Vec<u8>>,
    pub(super) last_spatial_window: Option<u64>,
    pub(super) held: std::collections::HashMap<(usize, usize), (usize, usize)>,
    pub(super) last_spatial: Option<(usize, usize)>,
    pub(super) diff_bounds: Option<(usize, usize)>,
}

impl PinotRecorder {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        let initial = SpatialState::new(rows, cols);
        Self {
            logical: LogicalArena::default(), undo: UndoArena::new(),
            spatial_curr: initial.clone(),
            spatial_kf: initial,
            glyphs: GlyphTable::new(), mouse: MouseCoalescer::default(),
            mouse_mode: 0, beat: 0, band_compared: false, changed_cells: None,
            committed_logical_len: 0, committed_tail_bytes: 0, committed_tail_hard_nl: true,
            pending_patches: BTreeMap::new(), erased: Vec::new(), pending_reflows: Vec::new(),
            initial_order: Vec::new(), pending_spatial_resize: None, overwrite_row: false,
            pending_picture_ops: Vec::new(), pending_subbeats: Vec::new(),
            pending_resize_barrier: false, pending_alt_barrier: false,
            last_mouse_mode: 0, logical_gen: 0, undo_gen: 0, initial_rows: rows, initial_cols: cols, codec,
            blocks: Vec::new(), cur_block: PinotBlock::new(0, cols, 0, 0), committed_any: false,
            full_locations: Vec::new(), dict_events: Vec::new(), published_epoch: 0,
            base_bytes: 0, stream_bytes: 0, steps_since_anchor: 0,
            last_direct_len: 0, cells_since_direct: 0,
            epoch_remapped_this_beat: false, epoch_changed_since_kf: false,
            last_rotate_kf: None, last_spatial_window: None, held: Default::default(), last_spatial: None, diff_bounds: None,
        }
    }

    pub fn set_inherited_rows(&mut self, inherited: u16) {
        self.logical.inherited_rows = inherited;
    }

    pub fn mark_dirty_rows(&mut self, r0: u16, r1: u16) {
        let cols = usize::from(self.spatial_curr.grid.cols);
        self.mark_cells(usize::from(r0.min(r1)) * cols, (usize::from(r0.max(r1)) + 1) * cols);
    }

    pub(super) fn mark_cells(&mut self, lo: usize, hi: usize) {
        self.changed_cells = Some(self.changed_cells.map_or((lo, hi), |(a,b)| (a.min(lo), b.max(hi))));
    }

    /// Append a new unwrapped `LineRecord` to `LOGICAL_ARENA`.
    pub fn logical_append(&mut self, line: LineRecord) -> u64 {
        self.logical_gen = self.logical_gen.wrapping_add(1);
        self.logical.append(line)
    }

    /// Save the pre-beat snapshot of committed `line_id` once so intra-beat `\r`
    /// overwrites coalesce into a single `0x03 LOGICAL_PATCH` (or 0 B if unchanged).
    pub fn snapshot_for_patch(&mut self, line_id: u64) {
        if line_id < self.committed_logical_len && !self.pending_patches.contains_key(&line_id) {
            if let Some(orig) = self.logical.lines.get(line_id as usize) {
                self.pending_patches.insert(line_id, orig.clone());
            }
        }
    }

    /// Replace `line_id` with `new_line`, coalescing multiple intra-beat writes.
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

    /// Append text/style onto the open tail line (starting a new line if empty or sealed).
    pub fn logical_append_tail(&mut self, text: &str, style: StyleSpan, hard_newline: bool) {
        if self.logical.lines.is_empty() || self.logical.lines.last().is_some_and(|l| l.hard_newline) {
            let mut l = LineRecord::plain("", false);
            l.push_styled(text, style);
            l.hard_newline = hard_newline;
            self.logical.append(l);
            self.logical_gen = self.logical_gen.wrapping_add(1);
            return;
        }
        if let Some(tail) = self.logical.lines.last_mut() {
            tail.push_styled(text, style);
            if hard_newline { tail.hard_newline = true; }
            self.logical_gen = self.logical_gen.wrapping_add(1);
        }
    }

    /// Truncate logical lines starting at `new_count` (marking them `truncated = true`).
    pub fn logical_truncate(&mut self, new_count: u64) {
        // Capture exactly the visible runs at the time of ED3 or inline
        // withdrawal. Later appends in this beat are outside these ranges.
        let mut start = None;
        for (i, line) in self.logical.lines.iter_mut().enumerate().skip(new_count as usize) {
            if !line.truncated {
                start.get_or_insert(i as u64);
                line.truncated = true;
            } else if let Some(lo) = start.take() {
                self.erased.push((lo, i as u64));
            }
        }
        if let Some(lo) = start { self.erased.push((lo, self.logical.len() as u64)); }
        self.logical_gen = self.logical_gen.wrapping_add(1);
    }

    /// Resize or mode-switch `SPATIAL_ARENA`, saving pre-beat snapshot once for `O(1)` reverse.
    pub fn resize_spatial(&mut self, new_w: u16, new_h_spatial: u16, new_term_rows: u16, new_flags: u8, is_alt: bool) {
        let clamped_h = new_h_spatial.min(new_term_rows);
        if self.spatial_curr.term_cols == new_w && self.spatial_curr.h_spatial == clamped_h && self.spatial_curr.term_rows == new_term_rows && self.spatial_curr.flags == new_flags { return; }
        let steps = self.close_steps(true);
        if !steps.is_empty() {
            if self.pending_spatial_resize.is_some() {
                let g = &self.spatial_curr;
                self.pending_picture_ops.push(BeatOp::SpatialResize {
                    new_w: g.term_cols, new_h_spatial: g.h_spatial,
                    new_term_rows: g.term_rows, flags: g.flags,
                    prev_spatial_undo_off: 0, kf_planes: Vec::new(),
                });
            }
            self.pending_picture_ops.push(BeatOp::SubBeat(steps));
        }
        if self.pending_spatial_resize.is_none() && (self.committed_any || !self.pending_picture_ops.is_empty()) {
            // The previous picture is already addressable. Only the old
            // dimensions are needed to decode a burst ending at this barrier.
            let base=if self.committed_any {&self.spatial_kf} else {&self.spatial_curr};
            self.pending_spatial_resize = Some(UndoEntry::SpatialResize {
                old_w: base.term_cols, old_h_spatial: base.h_spatial,
                old_term_rows: base.term_rows, old_flags: base.flags, old_planes: Vec::new(),
            });
        }
        let term_resized = self.spatial_curr.term_cols != new_w || self.spatial_curr.term_rows != new_term_rows;
        self.spatial_kf.resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        self.spatial_curr.resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        if is_alt {
            self.pending_alt_barrier = true;
        } else if term_resized {
            self.pending_resize_barrier = true;
        }
        self.changed_cells = Some((0, self.spatial_curr.grid.cells()));
    }

    fn sample_glyphs(&mut self, beat: u64) {
        let epoch = self.glyphs.epoch;
        self.glyphs.sample(beat, &mut self.spatial_curr.grid);
        if epoch != self.glyphs.epoch {
            if self.spatial_kf.grid.data.len() == self.spatial_curr.grid.data.len() {
                self.spatial_kf.grid.data.copy_from_slice(&self.spatial_curr.grid.data);
            } else {
                self.spatial_kf.grid.copy_from(&self.spatial_curr.grid);
            }
            self.epoch_remapped_this_beat = true;
            self.epoch_changed_since_kf = true;
            self.diff_bounds = Some((0, self.spatial_curr.grid.cells()));
        }
    }

    /// Current logical tail byte length (0 if empty).
    pub fn current_tail_bytes(&self) -> u32 {
        self.logical.lines.last().map_or(0, |l| l.text.len() as u32)
    }

    /// Commit beat `beat`, emitting `None` (0 bytes!) for silent / blink-only beats.
    pub fn commit_beat(&mut self, beat: u64) -> Option<BeatRecord> {
        self.commit(beat, false)
    }

    pub(super) fn commit(&mut self, beat:u64, live:bool) -> Option<BeatRecord> {
        self.initial_order.clear();
        let block_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in_block = (beat % u64::from(BLOCK_BEATS)) as u16;

        let cur_len = self.logical.lines.len() as u64;
        let mut ops: Vec<BeatOp> = self.collect_logical_ops(cur_len);

        let force_kf = !self.committed_any || self.pending_resize_barrier || self.pending_alt_barrier;
        // A completed VT comparison with no mutations leaves the
        // base untouched. None still permits unsignalled direct edits.
        let unchanged = std::mem::take(&mut self.band_compared) && self.changed_cells.is_none() && self.pending_subbeats.is_empty()
            && self.pending_spatial_resize.is_none() && !force_kf;
        let subbeats = if unchanged { Vec::new() } else { self.close_steps(false) };
        let pending_resize = self.pending_spatial_resize.take();
        let spatial_changed = pending_resize.is_some();
        let range = if force_kf || spatial_changed {
            None
        } else {
            self.changed_cells
        };

        let (spatial_delta, diff_cells) = if unchanged || force_kf || self.spatial_curr.h_spatial == 0 {
            (Vec::new(), 0)
        } else if spatial_changed {
            (encode_spatial_keyframe(&self.spatial_curr.grid), self.spatial_curr.grid.cells())
        } else {
            encode_cell_xor_counted(&self.spatial_kf.grid, &self.spatial_curr.grid, range)
        };

        let cursor_changed = self.spatial_curr.cursor != self.cur_block.records.last().map(|r|r.cursor).unwrap_or_default();
        let mouse_events = self.mouse.take();
        let picture_ops = std::mem::take(&mut self.pending_picture_ops);
        // A rotation candidate needs three matching displaced rows.
        let width = usize::from(self.spatial_curr.term_cols).max(1);
        let rotation = if !spatial_changed && !force_kf && range.is_none_or(|(a, b)|
            b > a && (b - 1) / width >= a / width + 3) {
            detect_spatial_rotate(&mut self.spatial_kf.grid, &self.spatial_curr.grid, spatial_delta.len())
        } else { None };
        let mouse_mode_changed = self.mouse_mode != self.last_mouse_mode;

        if !self.pending_resize_barrier && !self.pending_alt_barrier && picture_ops.is_empty() && subbeats.is_empty()
            && ops.is_empty() && !spatial_changed && spatial_delta.is_empty()
            && !cursor_changed && mouse_events.is_empty() && !mouse_mode_changed
            && (self.committed_any || self.spatial_curr.h_spatial == 0 || self.spatial_curr.grid.data.iter().all(|c| *c == [0; 6]))
        {
            self.changed_cells = None;
            self.sample_glyphs(beat);
            return None;
        }

        let mut rec_flags = 0u8;
        if self.pending_resize_barrier { rec_flags |= flags::IS_RESIZE_BARRIER; }
        if self.pending_alt_barrier { rec_flags |= flags::IS_ALT_BARRIER; }

        let resize_undo_off = pending_resize.as_ref().map(|e| { self.undo_gen = self.undo_gen.wrapping_add(1); self.undo.push(e) });
        let undo_watermark = self.undo.byte_len() + 1;
        let tail_bytes = self.current_tail_bytes();
        let mut keyframe = None;
        let mut differential = None;
        let mut glyphs = None;
        let mut glyph_adds = Vec::new();

        let geometry = self.keyframe_geometry_differs();
        let step_bytes = rotation.as_ref().map_or(spatial_delta.len(), |&(top, bot, k, ref d)| {
            super::rotation::cost(top, bot, k, d.len())
        });
        let sub_bytes: usize = subbeats.iter().map(|s| s.payload.len()).sum();
        let next_stream = self.stream_bytes.saturating_add(step_bytes).saturating_add(sub_bytes);
        if let Some((lo, hi)) = range {
            self.diff_bounds = Some(self.diff_bounds.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
        } else if !spatial_delta.is_empty() {
            self.diff_bounds = Some((0, self.spatial_curr.grid.cells()));
        }
        let hold = !geometry && !spatial_changed && spatial_delta.is_empty() && !self.epoch_remapped_this_beat;
        let cascade = self.evaluate_cascade(
            beat,
            force_kf,
            geometry,
            hold,
            spatial_changed,
            step_bytes,
            next_stream,
            diff_cells,
            rotation.is_some(),
        );
        let promote = cascade.promote;
        let emit_direct_anchor = cascade.emit_direct_anchor;
        let direct = cascade.direct;
        let s = &self.spatial_curr;
        let mut wire_additions = None;
        if promote {
            rec_flags |= flags::KEYFRAME;
            let adds = self.glyphs.take_additions();
            if live && !force_kf && !geometry && !spatial_changed {
                wire_additions = Some(adds);
            }
            if !self.glyphs.is_empty() || self.glyphs.epoch != self.published_epoch { glyphs = Some(self.glyphs.snapshot()); }
            keyframe = Some(KeyframeHeader {
                logical_line_head: cur_len, logical_tail_bytes: tail_bytes, undo_arena_offset: undo_watermark,
                term_rows: s.term_rows, term_cols: s.term_cols, spatial_h: s.h_spatial,
                spatial_flags: s.flags, mouse_mode: self.mouse_mode,
                spatial_snapshot: encode_spatial_keyframe(&s.grid),
            });
            self.spatial_kf.copy_from(s);
            self.stream_bytes = 0;
            self.steps_since_anchor = 0;
            self.last_direct_len = 0;
            self.cells_since_direct = 0;
            self.epoch_changed_since_kf = false;
            self.last_rotate_kf = None;
            self.last_spatial_window = Some(beat / 3840);
            self.diff_bounds = None;
        } else {
            rec_flags |= flags::DIFFERENTIAL | flags::LIVE_STEP;
            differential = Some(Differential {
                logical_line_head: cur_len, logical_tail_bytes: tail_bytes, undo_arena_offset: undo_watermark,
                spatial_w: s.term_cols, spatial_h: s.h_spatial, spatial_flags: s.flags,
                diff_from_kf: Vec::new(),
            });
            if !hold && s.h_spatial > 0 {
                self.stream_bytes = if emit_direct_anchor { 0 } else { next_stream };
                self.steps_since_anchor = if emit_direct_anchor { 1 } else { self.steps_since_anchor.saturating_add(1) };
                self.last_spatial_window = Some(beat / 3840);
            }
            if !cascade.prev_synced && !unchanged {
                self.sync_prev_grid(range);
            }
            if self.glyphs.epoch != self.published_epoch {
                glyphs = Some(self.glyphs.snapshot());
                self.glyphs.take_additions();
            } else { glyph_adds = self.glyphs.take_additions(); }
        }
        let is_kf = keyframe.is_some();
        if block_idx != self.cur_block.block_index { self.rotate_block(block_idx); }
        let mut picture_ops = picture_ops;
        if let Some(undo_off) = resize_undo_off {
            for mut op in picture_ops.drain(..) {
                if let BeatOp::SpatialResize { prev_spatial_undo_off, .. } = &mut op {
                    *prev_spatial_undo_off = undo_off;
                }
                ops.push(op);
            }
            ops.push(BeatOp::SpatialResize {
                new_w: self.spatial_curr.term_cols, new_h_spatial: self.spatial_curr.h_spatial,
                new_term_rows: self.spatial_curr.term_rows, flags: self.spatial_curr.flags,
                prev_spatial_undo_off: undo_off, kf_planes: if is_kf { Vec::new() } else { spatial_delta },
            });
        } else if !spatial_delta.is_empty() && (!is_kf || wire_additions.is_some() || rotation.is_some()) {
            if let Some((top, bot, k, xor_payload)) = rotation {
                ops.push(BeatOp::SpatialRotate { top, bot, k, xor_payload });
            } else {
                ops.push(BeatOp::SpatialXor(spatial_delta));
            }
        }
        ops.extend(picture_ops);
        if !subbeats.is_empty() {
            ops.push(BeatOp::SubBeat(subbeats));
        }
        super::subbeat::resolve_times_with_dims(
            &mut ops,
            self.spatial_curr.term_cols,
            self.spatial_curr.h_spatial,
        );
        if !mouse_events.is_empty() {
            ops.push(BeatOp::Mouse(mouse_events));
        }

        let mut rec = BeatRecord {
            beat_in_block,
            cursor: self.spatial_curr.cursor,
            flags: rec_flags,
            mouse_mode: (!is_kf && self.mouse_mode != 0).then_some(self.mouse_mode),
            keyframe,
            differential,
            glyphs,
            glyph_adds,
            ops,
        };

        let mut archived = rec.archived_copy();
        if emit_direct_anchor && !is_kf {
            archived.flags &= !flags::LIVE_STEP;
            archived.ops.retain(|op| !matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }));
            if let Some(d) = archived.differential.as_mut() {
                d.diff_from_kf = direct;
            }
        }
        if !is_kf && hold && self.spatial_curr.h_spatial>0 {
            archived.flags|=flags::LIVE_STEP;
            if let Some(prior)=self.last_spatial {
                self.held.insert((self.blocks.len(),self.cur_block.records.len()),prior);
            }
        } else {
            self.last_spatial=Some((self.blocks.len(),self.cur_block.records.len()));
        }
        if is_kf {
            let mut data=Vec::new();
            archived.encode(&mut data);
            self.base_bytes=data.len();
            self.full_locations.push((beat,self.blocks.len(),self.cur_block.records.len()));
        }
        if !is_kf && (rec.glyphs.is_some() || !rec.glyph_adds.is_empty()){
            self.dict_events.push((self.blocks.len(),self.cur_block.records.len()));
        }
        self.cur_block.push(archived);
        if let Some(adds) = wire_additions {
            rec.live_transition(adds, self.glyphs.epoch != self.published_epoch);
        }
        self.epoch_remapped_this_beat = false;
        self.committed_logical_len = cur_len;
        self.committed_tail_bytes = tail_bytes;
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
        self.changed_cells = None;
        self.pending_resize_barrier = false;
        self.pending_alt_barrier = false;
        self.last_mouse_mode = self.mouse_mode;
        self.committed_any = true;
        self.beat = beat;
        self.published_epoch=self.glyphs.epoch;
        self.sample_glyphs(beat);
        Some(rec)
    }

}
