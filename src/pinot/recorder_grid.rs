//! Two-buffer spatial state (`spatial_curr` + `spatial_kf`) cascade and
//! intra-beat sub-beat / logical collection for `PinotRecorder`.
use super::{
    block::{opcode, SubBeatEntry},
    glyphs::{GlyphTable, GLYPH_FIRST_NON_ASCII},
    layers::L_GLYPH,
    recorder::PinotRecorder,
    rle::{apply_spatial_xor, encode_cell_xor, encode_spatial_keyframe, read_full},
    undo::UndoEntry,
};

pub(super) struct CascadeDecision {
    pub promote: bool,
    pub emit_direct_anchor: bool,
    pub direct: Vec<u8>,
    pub prev_synced: bool,
}

impl PinotRecorder {
    pub(super) fn flush_pending_logical_ops(&mut self) {
        let cur_len = self.logical.lines.len() as u64;
        let stage = self.collect_logical_ops(cur_len);
        if !stage.is_empty() {
            self.pending_logical_ops.extend(stage);
        }
        self.committed_logical_len = cur_len;
        self.committed_tail_bytes = self.current_tail_bytes();
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
    }

    pub(super) fn apply_reflow(&mut self, hunk: super::logical_reflow::LogicalReflowOp) {
        let start = hunk.start_line as usize;
        let old_end = start + hunk.old_lines as usize;
        if old_end > self.logical.lines.len() {
            return;
        }
        self.flush_pending_logical_ops();
        let Ok(replaced) = hunk.apply(&self.logical.lines[start..old_end], false) else {
            return;
        };
        self.logical.lines.splice(start..old_end, replaced);
        let undo_off = self.undo.push(&UndoEntry::LogicalReflow(hunk.inverted()));
        self.undo_gen = self.undo_gen.wrapping_add(1);
        self.pending_logical_ops
            .push(super::block::BeatOp::LogicalReflow { undo_off, op: hunk });
        self.committed_logical_len = self.logical.lines.len() as u64;
        self.committed_tail_bytes = self.current_tail_bytes();
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
        self.logical_gen = self.logical_gen.wrapping_add(1);
    }

    pub(super) fn resident_thalt_slots(&self) -> Vec<u32> {
        let mut slots = self.thalt_lru.resident_slots().to_vec();
        if !slots.contains(&self.active_thalt) {
            slots.push(self.active_thalt);
        }
        slots
    }

    pub(super) fn next_thalt_slot(&self) -> u32 {
        self.thalt_slots.len().max(self.active_thalt as usize + 1) as u32
    }

    pub(super) fn refresh_thalt_fingerprint(&mut self, rows: u16, cols: u16) {
        let cap = super::thalt_fp::half_buffer_cap(rows, cols);
        let fp = super::thalt_fp::Fingerprint1D::from_lines(&self.logical.lines, cap);
        self.thalt_lru.touch_with_fp(self.active_thalt, fp);
    }

    /// Switch the active resident `thalt` buffer, emitting self-inverse
    /// `BeatOp::ThaltSwitch` (`[0x09][prev ^ next]`) and `UndoEntry::ThaltSwitch` (`0x06`).
    pub(super) fn switch_thalt(&mut self, next: u32) {
        if next == self.active_thalt {
            self.thalt_lru.touch(next);
            return;
        }
        self.flush_pending_logical_ops();
        let prev = self.active_thalt;
        let need = (prev.max(next) as usize) + 1;
        if self.thalt_slots.len() < need {
            self.thalt_slots.resize_with(need, Vec::new);
        }
        let cap = super::thalt_fp::half_buffer_cap(
            self.spatial_curr.term_rows,
            self.spatial_curr.term_cols,
        );
        let prev_fp = super::thalt_fp::Fingerprint1D::from_lines(&self.logical.lines, cap);
        self.thalt_lru.touch_with_fp(prev, prev_fp);
        std::mem::swap(&mut self.logical.lines, &mut self.thalt_slots[prev as usize]);
        std::mem::swap(&mut self.logical.lines, &mut self.thalt_slots[next as usize]);
        self.active_thalt = next;
        let next_fp = super::thalt_fp::Fingerprint1D::from_lines(&self.logical.lines, cap);
        self.thalt_lru.touch_with_fp(next, next_fp);
        let delta = prev ^ next;
        self.undo.push(&UndoEntry::ThaltSwitch { delta });
        self.undo_gen = self.undo_gen.wrapping_add(1);
        self.pending_logical_ops.push(super::block::BeatOp::ThaltSwitch { delta });
        self.committed_logical_len = self.logical.lines.len() as u64;
        self.committed_tail_bytes = self.current_tail_bytes();
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
        self.logical_gen = self.logical_gen.wrapping_add(1);
    }

    pub(super) fn previous_height(&self) -> u16 {
        match &self.pending_spatial_resize {
            Some(UndoEntry::SpatialResize { old_h_spatial, .. }) => *old_h_spatial,
            _ if !self.committed_any => 0,
            _ => self.spatial_kf.h_spatial,
        }
    }

    pub(super) fn keyframe_geometry_differs(&self) -> bool {
        if self.full_locations.is_empty() {
            return true;
        }
        (
            self.spatial_curr.term_cols,
            self.spatial_curr.h_spatial,
            self.spatial_curr.flags,
        ) != self.kf_meta
    }

    /// Evaluate the RLE cascade using only the two owned `Screen` grids:
    /// 1. Promote to a Full Keyframe iff `2 * diff_rle > kf_rle` (`> 50%`).
    /// 2. Otherwise emit a Diff Frame iff `diff_rle < stream_since_last_diff`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_cascade(
        &mut self,
        force_kf: bool,
        geometry: bool,
        hold: bool,
        spatial_changed: bool,
        step_bytes: usize,
        sub_bytes: usize,
        next_stream: usize,
        diff_cells: usize,
        rotated: bool,
    ) -> CascadeDecision {
        let mut out = CascadeDecision {
            promote: force_kf || geometry,
            emit_direct_anchor: false,
            direct: Vec::new(),
            prev_synced: false,
        };
        if out.promote || hold || self.spatial_curr.h_spatial == 0 || self.diff_bounds.is_none() {
            return out;
        }
        if self.steps_since_anchor == 0
            && self.last_direct_len == 0
            && sub_bytes == 0
            && !rotated
            && !spatial_changed
        {
            self.last_direct_len = step_bytes;
            self.cells_since_direct = 0;
            if self.base_bytes > 0 && 2 * step_bytes > self.base_bytes {
                out.promote = true;
            }
            return out;
        }

        self.cells_since_direct = self.cells_since_direct.saturating_add(diff_cells);
        let swing = 24usize.saturating_mul(self.cells_since_direct);
        let min_possible_direct = self.last_direct_len.saturating_sub(swing);
        let max_possible_direct = self.last_direct_len.saturating_add(swing);
        let could_promote =
            self.base_bytes > 0 && 2usize.saturating_mul(max_possible_direct) > self.base_bytes;
        let can_beat_direct = rotated || spatial_changed || next_stream > min_possible_direct;
        if !could_promote && !can_beat_direct {
            return out;
        }

        let Some(&(_, kf_b, kf_i)) = self.full_locations.last() else {
            out.promote = true;
            return out;
        };
        let kf_block = self.blocks.get(kf_b).unwrap_or(&self.cur_block);
        let kf = kf_block.records[kf_i].keyframe.as_ref().expect("keyframe");
        self.spatial_kf.grid.clear();
        read_full(&mut self.spatial_kf.grid, &kf.spatial_snapshot)
            .expect("recorder's own keyframe");
        let d = super::rotation::direct(
            &mut self.spatial_kf.grid,
            &self.spatial_curr.grid,
            self.diff_bounds,
            rotated,
            self.last_rotate_kf.as_deref(),
        );
        self.last_direct_len = d.len();
        self.cells_since_direct = 0;
        self.last_rotate_kf = (d.first() == Some(&opcode::SPATIAL_ROTATE)).then(|| d.clone());
        if self.base_bytes > 0 && 2 * d.len() > self.base_bytes {
            out.promote = true;
        } else if d.len() < next_stream {
            out.emit_direct_anchor = true;
            out.direct = d;
        }
        self.sync_prev_grid(self.diff_bounds);
        out.prev_synced = true;
        out
    }

    pub(super) fn sync_prev_grid(&mut self, range: Option<(usize, usize)>) {
        let s = &self.spatial_curr;
        let k = &mut self.spatial_kf;
        k.term_rows = s.term_rows;
        k.term_cols = s.term_cols;
        k.h_spatial = s.h_spatial;
        k.flags = s.flags;
        k.cursor = s.cursor;
        if let Some((lo, hi)) = range {
            if k.grid.data.len() == s.grid.data.len() && hi <= s.grid.data.len() {
                k.grid.data[lo..hi].copy_from_slice(&s.grid.data[lo..hi]);
                return;
            }
        }
        k.grid.copy_from(&s.grid);
    }

    /// Snapshot the exact committed state for mid-beat `LiveResync` / `bootstrap_frames`
    /// so the very next committed beat's XOR delta aligns cell-for-cell.
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    pub(crate) fn committed_resync_state(&self) -> (super::layers::SpatialState, GlyphTable, u64, u32, u8) {
        if !self.committed_any {
            return (
                self.spatial_curr.clone(),
                self.glyphs.clone(),
                self.logical.len() as u64,
                self.current_tail_bytes(),
                self.mouse_mode,
            );
        }
        let mut sp = self.spatial_kf.clone();
        for step in self.pending_subbeats.iter().rev() {
            let _ = apply_spatial_xor(&mut sp.grid, &step.payload);
        }
        let mut gl = self.glyphs.clone();
        if self.committed_glyph_len < gl.len() {
            let mut snap = gl.snapshot();
            snap.entries.truncate(self.committed_glyph_len);
            gl.restore_snapshot(&snap);
        }
        (
            sp,
            gl,
            self.committed_logical_len,
            self.committed_tail_bytes,
            self.last_mouse_mode,
        )
    }

    /// Re-encode a `SubBeatEntry` group ending at `end_grid` when `repack_from_grid`
    /// renumbered substitutes on a promoted Full Keyframe.
    pub(super) fn remap_subbeat_group(
        &mut self,
        mut end_grid: super::layers::Screen,
        old_glyphs: &GlyphTable,
        subbeats: &mut [SubBeatEntry],
        transients: &mut Vec<String>,
    ) {
        if subbeats.is_empty() {
            return;
        }
        let mut frames = Vec::with_capacity(subbeats.len() + 1);
        frames.push(end_grid.clone());
        for step in subbeats.iter().rev() {
            let _ = apply_spatial_xor(&mut end_grid, &step.payload);
            frames.push(end_grid.clone());
        }
        frames.reverse();
        for frame in &mut frames {
            for cell in &mut frame.data {
                let id = cell[L_GLYPH];
                if id >= GLYPH_FIRST_NON_ASCII {
                    let text = old_glyphs.resolve(id);
                    if !text.is_empty() {
                        let before = self.glyphs.len();
                        cell[L_GLYPH] = self.glyphs.intern_silent(text);
                        if self.glyphs.len() > before {
                            transients.push(text.to_owned());
                        }
                    }
                }
            }
        }
        for (i, step) in subbeats.iter_mut().enumerate() {
            step.payload = encode_cell_xor(&frames[i], &frames[i + 1], None);
        }
    }

    pub fn pending_subbeat_count(&self) -> usize {
        self.pending_subbeats.len()
    }

    pub fn capture_subbeat(&mut self, subtick: u8) -> Option<SubBeatEntry> {
        if self.spatial_curr.h_spatial == 0 || (self.band_compared && self.changed_cells.is_none())
        {
            return None;
        }
        let payload = encode_cell_xor(
            &self.spatial_kf.grid,
            &self.spatial_curr.grid,
            self.changed_cells,
        );
        if payload.is_empty() {
            return None;
        }
        apply_spatial_xor(&mut self.spatial_kf.grid, &payload).expect("recorder's own sub-beat");
        let entry = SubBeatEntry { subtick, payload };
        self.pending_subbeats.push(entry.clone());
        Some(entry)
    }

    pub(super) fn collect_logical_ops(&mut self, cur_len: u64) -> Vec<super::block::BeatOp> {
        use super::{block::BeatOp, logical::StyleSpan, undo::UndoEntry};
        let mut ops: Vec<BeatOp> = Vec::new();
        let patches = std::mem::take(&mut self.pending_patches);
        for (line_id, orig) in patches {
            let Some(curr) = self.logical.lines.get_mut(line_id as usize) else {
                continue;
            };
            let is_prev_open_tail =
                line_id + 1 == self.committed_logical_len && !self.committed_tail_hard_nl;
            if curr.text == orig.text
                && curr.spans == orig.spans
                && curr.hard_newline == orig.hard_newline
            {
                continue;
            }
            if is_prev_open_tail
                && curr.text.starts_with(&orig.text)
                && curr.spans.len() >= orig.spans.len()
                && curr.spans[..orig.spans.len()] == orig.spans[..]
            {
                let base = orig.text.len() as u32;
                let utf8 = curr.text[orig.text.len()..].to_owned();
                let spans: Vec<StyleSpan> = curr.spans[orig.spans.len()..]
                    .iter()
                    .map(|sp| StyleSpan {
                        offset: sp.offset.saturating_sub(base),
                        ..*sp
                    })
                    .collect();
                ops.push(BeatOp::LogicalExtend {
                    utf8,
                    spans,
                    hard_newline: curr.hard_newline,
                });
                continue;
            }
            if orig.spans == curr.spans && orig.hard_newline == curr.hard_newline {
                let next_uo = self.undo.byte_len() + 1;
                if let Some((p, old_mid, new_mid)) =
                    super::logical::compact_splice(line_id, next_uo, &orig, curr)
                {
                    let (old_bytes, new_bytes) = (old_mid.to_owned(), new_mid.to_owned());
                    let undo_off = self.undo.push(&UndoEntry::LogicalSplice {
                        target_line_id: line_id,
                        prefix: p as u32,
                        old_bytes: old_bytes.clone(),
                        new_len: new_bytes.len() as u32,
                    });
                    self.undo_gen = self.undo_gen.wrapping_add(1);
                    curr.version = curr.version.saturating_add(1);
                    curr.prev_undo_off = undo_off;
                    ops.push(BeatOp::LogicalSplice {
                        target_line_id: line_id,
                        undo_off,
                        prefix: p as u32,
                        old_bytes,
                        new_bytes,
                    });
                    continue;
                }
            }
            let prev_undo = self.undo.push(&UndoEntry::LogicalPatch {
                target_line_id: line_id,
                old_version: orig.version,
                prev_undo_off: orig.prev_undo_off,
                old_line: orig,
            });
            self.undo_gen = self.undo_gen.wrapping_add(1);
            curr.version = curr.version.saturating_add(1);
            curr.prev_undo_off = prev_undo;
            ops.push(BeatOp::LogicalPatch {
                target_line_id: line_id,
                prev_undo_off: prev_undo,
                version: curr.version,
                line: curr.clone(),
            });
        }

        if !self.committed_tail_hard_nl
            && self.committed_logical_len > 0
            && cur_len >= self.committed_logical_len
        {
            let tid = (self.committed_logical_len - 1) as usize;
            let tail = &self.logical.lines[tid];
            let already_handled = ops.iter().any(|o| match o {
                BeatOp::LogicalExtend { .. } => true,
                BeatOp::LogicalPatch { target_line_id, .. }
                | BeatOp::LogicalSplice { target_line_id, .. } => *target_line_id == tid as u64,
                _ => false,
            });
            if !already_handled
                && (tail.text.len() as u32 > self.committed_tail_bytes || tail.hard_newline)
            {
                let base = self.committed_tail_bytes;
                let utf8 = tail.text[base as usize..].to_owned();
                let spans: Vec<StyleSpan> = tail
                    .spans
                    .iter()
                    .filter_map(|s| {
                        let start = s.offset.max(base);
                        let end = s.offset.saturating_add(s.byte_len);
                        (end > start).then(|| StyleSpan {
                            offset: start - base,
                            byte_len: end - start,
                            ..*s
                        })
                    })
                    .collect();
                ops.push(BeatOp::LogicalExtend {
                    utf8,
                    spans,
                    hard_newline: tail.hard_newline,
                });
            }
        }

        if cur_len > self.committed_logical_len {
            let start = self.committed_logical_len as usize;
            ops.push(BeatOp::LogicalAppend(self.logical.lines[start..].to_vec()));
        }

        for (new_count, old_count) in self.erased.drain(..) {
            let undo_off = self.undo.push(&UndoEntry::LogicalTruncate {
                old_head: old_count,
                new_head: new_count,
            });
            self.undo_gen = self.undo_gen.wrapping_add(1);
            ops.push(BeatOp::LogicalTruncate {
                old_count,
                new_count,
                undo_off,
            });
        }
        ops
    }

    pub(super) fn close_steps(&mut self, resizing: bool) -> Vec<SubBeatEntry> {
        let mut steps = std::mem::take(&mut self.pending_subbeats);
        if steps.is_empty() {
            return steps;
        }
        let g = &mut self.spatial_kf.grid;
        let end = if resizing {
            encode_spatial_keyframe(g)
        } else {
            encode_cell_xor(g, &self.spatial_curr.grid, self.changed_cells)
        };
        if self.pending_spatial_resize.is_none() {
            for step in steps.iter().rev() {
                apply_spatial_xor(g, &step.payload).expect("undo sub-beat");
            }
        }
        super::subbeat::close(&mut steps, end);
        steps
    }
}

impl super::block::BeatRecord {
    pub(super) fn live_transition(&mut self, adds: Vec<(u32, String)>, repacked: bool) {
        use super::block::{flags, Differential};
        let k = self.keyframe.take().expect("promoted picture");
        self.flags = flags::DIFFERENTIAL
            | flags::LIVE_STEP
            | if repacked { flags::REPACK_GLYPHS } else { 0 };
        self.mouse_mode = (k.mouse_mode != 0).then_some(k.mouse_mode);
        self.differential = Some(Differential {
            spatial_w: k.term_cols,
            spatial_h: k.spatial_h,
            spatial_flags: k.spatial_flags,
            logical_line_head: k.logical_line_head,
            logical_tail_bytes: k.logical_tail_bytes,
            undo_arena_offset: k.undo_arena_offset,
            diff_from_kf: Vec::new(),
        });
        self.glyphs = None;
        self.glyph_adds = adds;
    }
}
