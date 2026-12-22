//! Block rotation, archive finalization, and accessors for `PinotRecorder`.

use super::archive::PinotArchive;
use super::block::{flags, AnchorMeta, BeatOp, PinotBlock};
use super::rle::encode_spatial_xor;
use super::recorder::PinotRecorder;
use super::layers::Screen;
use super::mouse::MouseEvent;
use super::Codec;

impl PinotRecorder {
    /// Sync rows `top_row .. top_row + h_spatial` from a live VT screen into `spatial_curr.grid`.
    pub fn sync_spatial_from(&mut self, screen: &Screen, top_row: u16, h_spatial: u16) {
        if h_spatial == 0 {
            return;
        }
        if let Some((first, last)) = self.spatial_curr.grid.sync_band(screen, top_row, h_spatial) {
            self.mark_cells(first, last);
        }
    }

    /// Sync dirty spatial rows `dst_r0 ..= dst_r1` from `screen[top_row + dst_r0 ..]`.
    pub fn sync_spatial_rows(&mut self, screen: &Screen, top_row: u16, dst_r0: u16, dst_r1: u16) {
        let count = dst_r1.saturating_sub(dst_r0).saturating_add(1);
        if count == 0 || self.spatial_curr.h_spatial == 0 { return; }
        self.spatial_curr.grid.copy_rows_window(screen, top_row.saturating_add(dst_r0), dst_r0, count);
        self.mark_dirty_rows(dst_r0, dst_r1);
    }

    pub fn push_mouse(&mut self, ev: MouseEvent) {
        self.mouse.push(ev);
    }

    // Ordinarily the next anchor can be played backwards. Keep a candidate at
    // the ninth change for intervals cut short by EOF or a keyframe. Only
    // sealed archive records need it, never the live forward stream.
    fn close_gap(block: &mut PinotBlock, fallback: Option<(usize, AnchorMeta)>) {
        if let Some((i, anchor)) = fallback {
            let r = &mut block.records[i];
            r.ops.retain(|op| !matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }));
            r.flags |= flags::ANCHOR;
            r.anchor = Some(anchor);
        }
    }

    pub(super) fn checkpoint_gap(&mut self, kf: bool, anchor: Option<&AnchorMeta>,
        state: (u64, u32, u64, u64), delta: &[u8]) {
        let (head, tail, undo, beat) = state;
        if kf || anchor.is_some() {
            let fallback = self.fallback.take();
            let beyond_lookahead = fallback.as_ref().is_some_and(|(i, _)| {
                let block = &self.cur_block;
                let candidate = u64::from(block.block_index) * u64::from(super::BLOCK_BEATS)
                    + u64::from(block.records[*i].beat_in_block);
                beat > candidate + u64::from(super::ANCHOR_INTERVAL)
            });
            if kf || beyond_lookahead || anchor.is_some_and(|a| a.spatial_h > 0 && a.anchor_prev_spatial.is_empty()) {
                Self::close_gap(&mut self.cur_block, fallback);
            }
            self.since_checkpoint = 0;
            return;
        }
        self.since_checkpoint += 1;
        if self.since_checkpoint != 9 { return; }
        let s = &self.spatial_curr;
        self.fallback = Some((self.cur_block.records.len(), AnchorMeta {
            logical_line_head: head,
            logical_tail_bytes: tail,
            undo_arena_offset: undo,
            spatial_w: s.term_cols,
            spatial_h: s.h_spatial,
            spatial_flags: s.flags,
            diff_from_kf: encode_spatial_xor(&self.spatial_kf.grid, &s.grid, None),
            anchor_prev_spatial: delta.to_vec(),
        }));
    }

    pub(super) fn rotate_block(&mut self, next_idx: u32) {
        Self::close_gap(&mut self.cur_block, self.fallback.take());
        if !self.cur_block.records.is_empty() {
            let done = std::mem::replace(
                &mut self.cur_block,
                PinotBlock::new(
                    next_idx,
                    self.spatial_curr.term_cols,
                    self.spatial_curr.h_spatial,
                    self.logical.lines.len() as u64,
                ),
            );
            self.blocks.push(done);
        } else {
            self.cur_block.block_index = next_idx;
            self.cur_block.initial_w = self.spatial_curr.term_cols;
            self.cur_block.initial_h_spatial = self.spatial_curr.h_spatial;
            self.cur_block.logical_head = self.logical.lines.len() as u64;
        }
    }

    pub fn sealed_block_count(&self) -> usize { self.blocks.len() }
    pub fn sealed_block(&self, idx: usize) -> Option<&PinotBlock> { self.blocks.get(idx) }
    pub fn sealed_blocks(&self) -> &[PinotBlock] { &self.blocks }
    pub fn current_block(&self) -> &PinotBlock { &self.cur_block }
    pub const fn logical_generation(&self) -> u64 { self.logical_gen }
    pub const fn undo_generation(&self) -> u64 { self.undo_gen }
    pub const fn codec(&self) -> Codec { self.codec }
    pub const fn initial_rows(&self) -> u16 { self.initial_rows }
    pub const fn initial_cols(&self) -> u16 { self.initial_cols }

    pub fn finish(&self) -> PinotArchive {
        let mut archive = PinotArchive::new(self.initial_rows, self.initial_cols, self.codec);
        archive.total_beats = self.beat.saturating_add(1);
        archive.blocks = self.blocks.clone();
        if !self.cur_block.records.is_empty() {
            let mut block = self.cur_block.clone();
            Self::close_gap(&mut block, self.fallback.clone());
            archive.blocks.push(block);
        }
        archive.logical = self.logical.clone();
        archive.undo = self.undo.clone();
        archive
    }
}
