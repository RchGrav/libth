//! Block rotation, archive finalization, and accessors for `PinotRecorder`.

use super::archive::PinotArchive;
use super::block::PinotBlock;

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
        if let Some((first, last)) = self.spatial_curr.grid.sync_band(screen, top_row, h_spatial,0..self.spatial_curr.grid.cells()) {
            self.mark_cells(first, last);
        }
        self.band_compared = true;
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

    pub(super) fn rotate_block(&mut self, next_idx: u32) {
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
    #[inline]
    pub const fn active_thalt(&self) -> u32 { self.active_thalt }

    pub fn finish(&self) -> PinotArchive {
        let mut archive = PinotArchive::new(self.initial_rows, self.initial_cols, self.codec);
        archive.total_beats = self.beat.saturating_add(1);
        archive.blocks = self.blocks.clone();
        if !self.cur_block.records.is_empty() {
            archive.blocks.push(self.cur_block.clone());
        }
        // Keyframe newcomer glyphs live once in `PNGL` (`archive.kf_newcomers`);
        // clear them from finalized block records so `finish()` matches `chunks::open`.
        for blk in &mut archive.blocks {
            for rec in &mut blk.records {
                if rec.is_keyframe() {
                    rec.glyph_adds.clear();
                }
            }
        }
        archive.logical = self.logical.clone();
        archive.active_thalt = self.active_thalt;
        if !self.thalt_slots.is_empty() || self.active_thalt != 0 {
            let count = self.thalt_slots.len().max(self.active_thalt as usize + 1);
            let mut slots: Vec<Vec<super::logical::LineRecord>> = (0..count)
                .map(|i| {
                    if i == self.active_thalt as usize {
                        self.logical.lines.clone()
                    } else {
                        self.thalt_slots.get(i).cloned().unwrap_or_default()
                    }
                })
                .collect();
            archive.logical.lines = slots.remove(0);
            archive.alts = slots
                .into_iter()
                .map(|lines| super::logical::LogicalArena {
                    lines,
                    inherited_rows: 0,
                    sparse_offsets: Vec::new(),
                    osc8: self.logical.osc8.clone(),
                })
                .collect();
        }
        archive.undo = self.undo.clone();
        archive.kf_newcomers = self.kf_newcomers.clone();
        archive
    }
}
