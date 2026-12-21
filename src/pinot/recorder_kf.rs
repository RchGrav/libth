//! Block rotation, archive finalization, and accessors for `PinotRecorder`.

use super::archive::PinotArchive;
use super::block::PinotBlock;
use super::recorder::PinotRecorder;
use super::Codec;

impl PinotRecorder {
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

    pub fn finish(&self) -> PinotArchive {
        let mut archive = PinotArchive::new(self.initial_rows, self.initial_cols, self.codec);
        archive.total_beats = self.beat.saturating_add(1);
        archive.blocks = self.blocks.clone();
        if !self.cur_block.records.is_empty() {
            archive.blocks.push(self.cur_block.clone());
        }
        archive.logical = self.logical.clone();
        archive.undo = self.undo.clone();
        archive
    }
}
