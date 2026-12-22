//! The recorder owns a working picture (`spatial_curr`) and one comparison grid
//! (`spatial_kf`) that holds the immediately preceding committed spatial state
//! between beats. Sub-beat writes borrow that same grid until the group closes.
//! The active Full Keyframe is decoded in place into `spatial_kf` only when the
//! §4.1 two-step cascade actually needs a direct differential (`kf ^ curr`).
use super::{
    block::{opcode, SubBeatEntry},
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
    /// Apply one non-destructive `ED 3` scrollback reflow hunk in place and
    /// queue its self-inverse wire op, keeping `committed_logical_len` aligned.
    pub(super) fn apply_reflow(&mut self, hunk: super::logical_reflow::LogicalReflowOp) {
        let start = hunk.start_line as usize;
        let old_end = start + hunk.old_lines as usize;
        if old_end > self.logical.lines.len() {
            return;
        }
        let Ok(replaced) = hunk.apply(&self.logical.lines[start..old_end], false) else {
            return;
        };
        let delta = i64::from(hunk.new_lines) - i64::from(hunk.old_lines);
        self.logical.lines.splice(start..old_end, replaced);
        self.committed_logical_len = self.committed_logical_len.saturating_add_signed(delta);
        self.logical_gen = self.logical_gen.wrapping_add(1);
        self.pending_reflows.push(hunk);
    }

    pub(super) fn previous_height(&self) -> u16 {
        match &self.pending_spatial_resize {
            Some(UndoEntry::SpatialResize { old_h_spatial, .. }) => *old_h_spatial,
            _ if self.cur_block.records.is_empty() => 0,
            _ => self.spatial_kf.h_spatial,
        }
    }

    pub(super) fn keyframe_geometry_differs(&self) -> bool {
        let Some(&(_, kf_b, kf_i)) = self.full_locations.last() else {
            return true;
        };
        let blk = self.blocks.get(kf_b).unwrap_or(&self.cur_block);
        let Some(kf) = blk.records[kf_i].keyframe.as_ref() else {
            return true;
        };
        self.spatial_curr.h_spatial != kf.spatial_h
            || self.spatial_curr.term_cols != kf.term_cols
            || self.spatial_curr.flags != kf.spatial_flags
    }

    /// Evaluate the §4.1 two-step cascade without allocating a third grid.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate_cascade(
        &mut self,
        beat: u64,
        force_kf: bool,
        geometry: bool,
        hold: bool,
        spatial_changed: bool,
        step_bytes: usize,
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
        // Start each new 4-minute chunk window with a Direct Differential Anchor
        // so chunks depend only on `header.base` and survive missing neighbors.
        let cross_window = self.last_spatial_window.is_some_and(|w| w != beat / 3840);
        // First spatial step directly after a Full Keyframe: `prev == kf`,
        // so the direct differential length equals `step_bytes` (zero decode).
        if !cross_window
            && self.steps_since_anchor == 0
            && self.last_direct_len == 0
            && !self.epoch_changed_since_kf
            && !self.epoch_remapped_this_beat
            && !rotated
            && !spatial_changed
        {
            self.last_direct_len = step_bytes;
            self.cells_since_direct = 0;
            if self.base_bytes > 0
                && next_stream > self.base_bytes / 2
                && step_bytes > self.base_bytes / 2
            {
                out.promote = true;
            }
            return out;
        }

        self.cells_since_direct = self.cells_since_direct.saturating_add(diff_cells);
        let near_half = self.base_bytes > 0 && next_stream > self.base_bytes / 2;
        let min_possible_direct = self
            .last_direct_len
            .saturating_sub(16usize.saturating_mul(self.cells_since_direct));
        let can_beat_direct = cross_window
            || self.epoch_remapped_this_beat
            || self.epoch_changed_since_kf
            || rotated
            || spatial_changed
            || next_stream > min_possible_direct;
        if !near_half && !can_beat_direct {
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
        self.last_rotate_kf =
            (d.first() == Some(&opcode::SPATIAL_ROTATE)).then(|| d.clone());
        if near_half && d.len() > self.base_bytes / 2 {
            out.promote = true;
        } else if cross_window || next_stream > d.len() {
            out.emit_direct_anchor = true;
            out.direct = d;
        }
        self.spatial_kf.copy_from(&self.spatial_curr);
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
        use super::{
            block::BeatOp,
            logical::StyleSpan,
            undo::UndoEntry,
        };
        let mut ops: Vec<BeatOp> = Vec::new();
        // 0. Non-destructive ED3 scrollback reflow ops (self-inverse on wire).
        for reflow in self.pending_reflows.drain(..) {
            let undo_off = self.undo.push(&UndoEntry::LogicalReflow(reflow.inverted()));
            self.undo_gen = self.undo_gen.wrapping_add(1);
            ops.push(BeatOp::LogicalReflow { undo_off, op: reflow });
        }

        // 1. Collect coalesced logical patches (skipping A -> 0 -> A no-op rewrites).
        let patches = std::mem::take(&mut self.pending_patches);
        for (line_id, orig) in patches {
            let Some(curr) = self.logical.lines.get_mut(line_id as usize) else { continue };
            let is_prev_open_tail = line_id + 1 == self.committed_logical_len && !self.committed_tail_hard_nl;
            if curr.text == orig.text && curr.spans == orig.spans && curr.hard_newline == orig.hard_newline {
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
                    .map(|sp| StyleSpan { offset: sp.offset.saturating_sub(base), ..*sp })
                    .collect();
                ops.push(BeatOp::LogicalExtend { utf8, spans, hard_newline: curr.hard_newline });
                continue;
            }
            if orig.spans == curr.spans && orig.hard_newline == curr.hard_newline {
                let next_uo = self.undo.byte_len() + 1;
                if let Some((p, old_mid, new_mid)) = super::logical::compact_splice(line_id, next_uo, &orig, curr) {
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

        // 2. Append-only growth on committed open tail line (if not already in patches).
        if !self.committed_tail_hard_nl && self.committed_logical_len > 0 && cur_len >= self.committed_logical_len {
            let tid = (self.committed_logical_len - 1) as usize;
            let tail = &self.logical.lines[tid];
            let already_handled = ops.iter().any(|o| match o {
                BeatOp::LogicalExtend { .. } => true,
                BeatOp::LogicalPatch { target_line_id, .. }
                | BeatOp::LogicalSplice { target_line_id, .. } => *target_line_id == tid as u64,
                _ => false,
            });
            if !already_handled && (tail.text.len() as u32 > self.committed_tail_bytes || tail.hard_newline) {
                let base = self.committed_tail_bytes;
                let utf8 = tail.text[base as usize..].to_owned();
                let spans: Vec<StyleSpan> = tail.spans.iter()
                    .filter_map(|s| {
                        let start = s.offset.max(base);
                        let end = s.offset.saturating_add(s.byte_len);
                        (end > start).then(|| StyleSpan { offset: start - base, byte_len: end - start, ..*s })
                    })
                    .collect();
                ops.push(BeatOp::LogicalExtend { utf8, spans, hard_newline: tail.hard_newline });
            }
        }

        // 3. Newly appended lines (`committed_logical_len .. cur_len`).
        if cur_len > self.committed_logical_len {
            let start = self.committed_logical_len as usize;
            ops.push(BeatOp::LogicalAppend(self.logical.lines[start..].to_vec()));
        }

        // 4. Truncation marker (if any).
        for (new_count, old_count) in self.erased.drain(..) {
            let undo_off = self.undo.push(&UndoEntry::LogicalTruncate { old_head: old_count, new_head: new_count });
            self.undo_gen = self.undo_gen.wrapping_add(1);
            ops.push(BeatOp::LogicalTruncate { old_count, new_count, undo_off });
        }
        ops
    }

    /// Restore the comparison grid (`prev`) before discarding an untimed first
    /// transition. The returned group is reversible from its end picture.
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
    // A storage promotion leaves the receiver's picture intact. Carry
    // the original cell instructions and just the new glyphs. A changed
    // dictionary generation still requires the matching remap.
    pub(super) fn live_transition(&mut self, adds: Vec<(u32, String)>, epoch_changed: bool) {
        use super::block::{flags, Differential};
        let k = self.keyframe.take().expect("promoted picture");
        self.flags = flags::DIFFERENTIAL | flags::LIVE_STEP;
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
        if !epoch_changed {
            self.glyphs = None;
            self.glyph_adds = adds;
        }
    }
}
