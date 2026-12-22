//! Stateless symmetric forward/backward Pinot v2.0 player with `O(1)` CoW
//! reverse via `UNDO_ARENA`, `O(log blocks)` `PNIX` + bitmap seek, and dynamic
//! `W_play` viewport composition with East Asian wide-grapheme wrapping.

use super::archive::PinotArchive;
use super::block::{BeatOp, BeatRecord, PinotBlock};
use super::compose::{compose_viewport, ComposedView, LogicalView};
use super::glyphs::GlyphTable;
use super::layers::{Screen, SpatialState};
use super::logical::{LineRecord, LogicalArena};
use super::undo::UndoEntry;
use super::{bitmap_next_set, bitmap_prev_set, ExecRegime, Speed, Tick, ANCHOR_INTERVAL, BLOCK_BEATS};
use crate::{Error, Result};
use std::collections::HashMap;

/// Safe owned-overlay adapter used by `compose_viewport`.
struct SafeLogicalView<'a> {
    base: &'a LogicalArena,
    lines: &'a HashMap<usize, LineRecord>,
}

impl LogicalView for SafeLogicalView<'_> {
    fn line_at(&self, id: usize) -> Option<&LineRecord> {
        self.lines.get(&id).or_else(|| self.base.lines.get(id))
    }
}

/// Stateless bidirectional Quad-Stream player operating on a `PinotArchive`.
pub struct PinotPlayer {
    pub archive: PinotArchive,
    pub(super) planes: super::rle::PlaneCache,
    /// Per-line CoW overlay (`line_id -> LineRecord`) so random seeks never clone `archive.logical`.
    pub line_overlay: HashMap<usize, LineRecord>,
    pub logical_head: u64,
    pub logical_tail_bytes: u32,
    pub spatial: SpatialState,
    // The archive stores cursor destinations. Retain their predecessors
    // between checkpoints for direct reversal without changing the wire.
    cursor_undo: Vec<(u16, super::layers::CursorState)>,
    pub glyphs: GlyphTable,
    pub pos: Tick,
    pub speed: Speed,
    pub mouse_mode: u8,
    pub scroll_up: usize,
    pub last_seek_ops: usize,
    pub last_seek_blocks: usize,
}

impl PinotPlayer {
    pub fn from_archive(archive: PinotArchive) -> Self {
        let rows = archive.initial_rows;
        let cols = archive.initial_cols;
        Self {
            archive,
            planes: Default::default(),
            cursor_undo: Vec::new(),
            line_overlay: HashMap::new(),
            logical_head: 0,
            logical_tail_bytes: 0,
            spatial: SpatialState::new(rows, cols),
            glyphs: GlyphTable::new(),
            pos: Tick::from_beat(0),
            speed: Speed::ONE,
            mouse_mode: 0,
            scroll_up: 0,
            last_seek_ops: 0,
            last_seek_blocks: 0,
        }
    }

    /// Borrow line `id` with overlay applied (safe, zero `unsafe`).
    pub fn get_line(&self, id: usize) -> Option<&LineRecord> {
        self.line_overlay
            .get(&id)
            .or_else(|| self.archive.logical.lines.get(id))
    }

    pub(super) fn set_line_truncated(&mut self, id: usize, truncated: bool) {
        if let Some(ov) = self.line_overlay.get_mut(&id) {
            ov.truncated = truncated;
        } else if let Some(base) = self.archive.logical.lines.get(id) {
            if base.truncated != truncated {
                let mut cloned = base.clone();
                cloned.truncated = truncated;
                self.line_overlay.insert(id, cloned);
            }
        }
    }

    /// Unwind `UNDO_ARENA` entries `>= min_undo_off` onto `self.line_overlay`
    /// so `LOGICAL_ARENA` matches checkpoint state without cloning the entire arena.
    fn unwind_logical_to_undo(&mut self, min_undo_off: u64) -> Result<()> {
        self.line_overlay.clear();
        let entries = self.archive.undo.iter_from(min_undo_off)?;
        for (_, entry) in entries.into_iter().rev() {
            match entry {
                UndoEntry::LogicalPatch { target_line_id, old_line, .. } => {
                    self.line_overlay.insert(target_line_id as usize, old_line);
                }
                UndoEntry::LogicalTruncate { old_head, new_head } => {
                    for id in new_head..old_head {
                        self.set_line_truncated(id as usize, false);
                    }
                }
                UndoEntry::LogicalSplice { target_line_id, prefix, old_bytes, new_len } => {
                    let id = target_line_id as usize;
                    if self.get_line(id).is_some() {
                        self.splice_line(id, prefix as usize, new_len as usize, &old_bytes);
                    }
                }
                UndoEntry::SpatialResize { .. } => {}
            }
        }
        Ok(())
    }

    fn remember_cursor(&mut self, rec: &BeatRecord) {
        if rec.is_keyframe() || rec.is_anchor() {
            self.cursor_undo.clear();
        } else if rec.ops.iter().any(|op| matches!(op, BeatOp::Cursor(_))) {
            if self.cursor_undo.len() >= usize::from(BLOCK_BEATS) { self.cursor_undo.clear(); }
            self.cursor_undo.push((rec.beat_in_block, self.spatial.cursor));
        }
    }

    /// Apply one beat record forward across both arenas.
    pub fn apply_forward(&mut self, rec: &BeatRecord) -> Result<()> {
        self.remember_cursor(rec);
        if let Some(m) = rec.mouse_mode {
            self.mouse_mode = m;
        }
        if let Some(snap) = &rec.glyphs {
            self.glyphs.restore_snapshot(snap);
        } else if !rec.glyph_adds.is_empty() {
            for (id, text) in &rec.glyph_adds {
                self.glyphs.apply_additions(*id, std::slice::from_ref(text));
            }
        }
        if let Some(kf) = &rec.keyframe {
            self.logical_head = kf.logical_line_head;
            self.logical_tail_bytes = kf.logical_tail_bytes;
            self.mouse_mode = kf.mouse_mode;
            self.spatial.resize_spatial(kf.term_cols, kf.spatial_h, kf.term_rows, kf.spatial_flags);
            if !kf.spatial_snapshot.is_empty() {
                self.planes.apply(&mut self.spatial.grid, &kf.spatial_snapshot)?;
            }
            // Keyframe checkpoint is post-op; on live streams (empty archive), seed
            // line_overlay from embedded visible tail LogicalAppend.
            for op in &rec.ops {
                match op {
                    BeatOp::Cursor(c) => self.spatial.cursor = *c,
                    BeatOp::LogicalAppend(ls) if self.archive.logical.lines.is_empty() => {
                        let start = (kf.logical_line_head as usize).saturating_sub(ls.len());
                        for (i, l) in ls.iter().enumerate() {
                            self.line_overlay.insert(start + i, l.clone());
                        }
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        if let Some(an) = &rec.anchor {
            if !an.anchor_prev_spatial.is_empty()
                && !rec.ops.iter().any(|o| matches!(o, BeatOp::SpatialXor(_)))
            {
                self.planes.apply(&mut self.spatial.grid, &an.anchor_prev_spatial)?;
            }
        }
        for op in &rec.ops {
            self.apply_op_forward(op)?;
        }
        Ok(())
    }

    /// Reverse one non-keyframe beat record in `O(1)` using XOR self-inverse + `UNDO_ARENA`.
    pub fn apply_backward(&mut self, rec: &BeatRecord) -> Result<()> {
        if rec.is_anchor() {
            return Err(Error::InvalidArg);
        }
        if rec.is_keyframe() {
            // Resize undo planes use the previous dictionary. Locate the barrier
            // by its unique undo offset even when apply_forward left pos unchanged.
            let resize = rec.ops.iter().find(|op| matches!(op, BeatOp::SpatialResize { .. }))
                .ok_or(Error::InvalidArg)?;
            let current = (self.pos.beat() / u64::from(BLOCK_BEATS)) as u32;
            let block = self.archive.find_block(current).into_iter()
                .chain(&self.archive.blocks)
                .find(|block| block.get_beat(rec.beat_in_block).is_some_and(|r| r.ops.contains(resize)))
                .ok_or(Error::Corrupt)?;
            let beat = u64::from(block.block_index) * u64::from(BLOCK_BEATS) + u64::from(rec.beat_in_block);
            return self.seek_beat(beat.checked_sub(1).ok_or(Error::Corrupt)?);
        }
        self.undo_picture(rec)?;
        if self.cursor_undo.last().is_some_and(|(beat, _)| *beat == rec.beat_in_block) {
            self.spatial.cursor = self.cursor_undo.pop().unwrap().1;
        }
        Ok(())
    }

    fn undo_picture(&mut self, rec: &BeatRecord) -> Result<()> {
        for op in rec.ops.iter().rev() {
            self.apply_op_backward(op)?;
        }
        Ok(())
    }

    fn seek_before_first(&mut self, beat: u64) {
        self.pos = Tick::from_beat(beat);
        self.cursor_undo.clear();
        self.logical_head = 0;
        self.logical_tail_bytes = 0;
        self.line_overlay.clear();
        self.spatial = SpatialState::new(self.archive.initial_rows, self.archive.initial_cols);
        self.mouse_mode = 0;
        self.glyphs = GlyphTable::new();
        self.last_seek_ops = 0;
        self.last_seek_blocks = 0;
    }

    /// Reconstruct `target_beat` via `O(log blocks)` `PNIX` + bitmap jump (`<= 10` ops, `<= 2` blocks).
    pub fn seek_beat(&mut self, target_beat: u64) -> Result<()> {
        let target_blk_idx = (target_beat / u64::from(BLOCK_BEATS)) as u32;
        let target_in = (target_beat % u64::from(BLOCK_BEATS)) as u16;
        let Some(tpos) = self.archive.find_block_pos(target_blk_idx).or_else(|| {
            let p = self.archive.blocks.partition_point(|b| b.block_index < target_blk_idx);
            p.checked_sub(1)
        }) else {
            self.seek_before_first(target_beat);
            return Ok(());
        };

        let mut kf_pos = tpos;
        let kf_in = if self.archive.blocks[tpos].block_index == target_blk_idx {
            if let Some(k) = bitmap_prev_set(&self.archive.blocks[tpos].keyframe_bitmap, target_in) {
                k
            } else {
                match tpos.checked_sub(1).and_then(|p| self.archive.active_kf_block_pos(p)) {
                    Some(prev_kf) => {
                        kf_pos = prev_kf;
                        bitmap_prev_set(&self.archive.blocks[kf_pos].keyframe_bitmap, BLOCK_BEATS - 1)
                            .ok_or(Error::Corrupt)?
                    }
                    None => {
                        self.seek_before_first(target_beat);
                        self.last_seek_blocks = 1;
                        return Ok(());
                    }
                }
            }
        } else {
            kf_pos = self.archive.active_kf_block_pos(tpos).ok_or(Error::Corrupt)?;
            bitmap_prev_set(&self.archive.blocks[kf_pos].keyframe_bitmap, BLOCK_BEATS - 1)
                .ok_or(Error::Corrupt)?
        };

        self.with_blocks(|player, blocks| {
            player.replay_seek(blocks, kf_pos, kf_in, tpos, target_beat)
        })
    }

    // Temporarily split record storage from mutable playback state. Replay
    // still reads the logical and undo arenas. Restore blocks even on Err.
    fn with_blocks<T>(&mut self, f: impl FnOnce(&mut Self, &[PinotBlock]) -> T) -> T {
        let blocks = std::mem::take(&mut self.archive.blocks);
        let result = f(self, &blocks);
        self.archive.blocks = blocks;
        result
    }

    fn replay_seek(&mut self, blocks: &[PinotBlock], kf_pos: usize, kf_in: u16,
                   tpos: usize, target_beat: u64) -> Result<()> {
        let kf_rec = blocks[kf_pos].get_beat(kf_in).ok_or(Error::Corrupt)?;
        let kf_beat = u64::from(blocks[kf_pos].block_index) * u64::from(BLOCK_BEATS) + u64::from(kf_in);
        let mut ops = 1;
        let mut touched = 1;
        let mut forward = Vec::new();
        let mut anchor = None;

        // Records are packed in active bitmap order. Locate the boundary
        // once per block, then retain references instead of ranking each bit.
        'previous: for bp in (kf_pos..=tpos).rev() {
            let block = &blocks[bp];
            let base = u64::from(block.block_index) * u64::from(BLOCK_BEATS);
            touched += usize::from(bp != kf_pos);
            let end = block.records.partition_point(|r| base + u64::from(r.beat_in_block) <= target_beat);
            for rec in block.records[..end].iter().rev() {
                let beat = base + u64::from(rec.beat_in_block);
                if beat <= kf_beat { break 'previous; }
                if rec.is_anchor() {
                    anchor = Some((bp, beat, rec));
                    break 'previous;
                }
                forward.push(rec);
            }
        }

        // Direct checkpoint hits need no lookahead. Stop as soon as the
        // reverse path cannot beat the forward path, including ties.
        let mut backward = Vec::new();
        let mut reverse = false;
        let scan_end = target_beat.saturating_add(u64::from(ANCHOR_INTERVAL));
        'next: for (bp, block) in blocks.iter().enumerate().skip(tpos) {
            let base = u64::from(block.block_index) * u64::from(BLOCK_BEATS);
            if forward.is_empty() || base > scan_end { break; }
            touched += usize::from(bp != tpos);
            let start = block.records.partition_point(|r| base + u64::from(r.beat_in_block) <= target_beat);
            for rec in &block.records[start..] {
                let beat = base + u64::from(rec.beat_in_block);
                if beat > scan_end || rec.is_keyframe() || rec.is_barrier() { break 'next; }
                if rec.is_anchor() {
                    let an = rec.anchor.as_ref().ok_or(Error::Corrupt)?;
                    if !an.anchor_prev_spatial.is_empty() || an.spatial_h == 0 {
                        anchor = Some((bp, beat, rec));
                        reverse = true;
                    }
                    break 'next;
                }
                backward.push(rec);
                if backward.len() >= forward.len() { break 'next; }
            }
        }

        // Restore only the selected logical checkpoint. The anchor diff
        // applies in place to the freshly decoded keyframe grid.
        if anchor.is_none() {
            let offset = kf_rec.keyframe.as_ref().map_or(0, |k| k.undo_arena_offset);
            self.unwind_logical_to_undo(offset)?;
        }
        self.apply_forward(kf_rec)?;
        if let Some((bp, beat, rec)) = anchor {
            let an = rec.anchor.as_ref().ok_or(Error::Corrupt)?;
            let (st_pos, st_beat) = if reverse { (tpos, target_beat) } else { (bp, beat) };
            self.replay_anchor_state(blocks, (kf_pos, kf_beat), (st_pos, st_beat), (bp, beat));
            self.apply_anchor(an)?;
            ops += 1;
            if reverse {
                self.planes.apply(&mut self.spatial.grid, &an.anchor_prev_spatial)?;
                for op in rec.ops.iter().rev() {
                    if !matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }) {
                        self.apply_op_backward(op)?;
                    }
                }
                ops += 1;
            }
        }
        if reverse {
            for rec in backward.into_iter().rev() {
                // replay_anchor_state already restored the target cursor.
                self.undo_picture(rec)?;
                ops += 1;
            }
        } else {
            for rec in forward.into_iter().rev() {
                self.apply_forward(rec)?;
                ops += 1;
            }
        }
        self.pos = Tick::from_beat(target_beat);
        self.last_seek_ops = ops;
        self.last_seek_blocks = touched;
        Ok(())
    }

    fn replay_anchor_state(&mut self, blocks: &[PinotBlock], (kf_pos, kf_beat): (usize, u64), (state_pos, state_beat): (usize, u64), (glyph_pos, glyph_beat): (usize, u64)) {
        for (idx, blk) in blocks.iter().enumerate().take(glyph_pos + 1).skip(kf_pos) {
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            for rec in &blk.records {
                let abs = base + u64::from(rec.beat_in_block);
                if abs <= kf_beat || abs > glyph_beat { continue; }
                if idx <= state_pos && abs <= state_beat {
                    self.remember_cursor(rec);
                    self.mouse_mode = rec.mouse_mode.unwrap_or(self.mouse_mode);
                    for op in &rec.ops {
                        if let BeatOp::Cursor(c) = op { self.spatial.cursor = *c; }
                    }
                }
                for (id, text) in &rec.glyph_adds {
                    self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                }
            }
        }
    }

    fn apply_anchor(&mut self, an: &super::block::AnchorMeta) -> Result<()> {
        self.unwind_logical_to_undo(an.undo_arena_offset)?;
        self.logical_head = an.logical_line_head;
        self.logical_tail_bytes = an.logical_tail_bytes;
        self.spatial.term_cols = an.spatial_w;
        self.spatial.h_spatial = an.spatial_h;
        self.spatial.flags = an.spatial_flags;
        if !an.diff_from_kf.is_empty() {
            self.planes.apply(&mut self.spatial.grid, &an.diff_from_kf)?;
        }
        Ok(())
    }

    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        match self.speed.regime() {
            ExecRegime::BitmapJump => self.seek_beat(target.beat()),
            ExecRegime::CoalescedDelta | ExecRegime::SequentialBeat => {
                if target.beat() > self.pos.beat() {
                    self.with_blocks(|player, blocks| -> Result<()> {
                        for b in (player.pos.beat() + 1)..=target.beat() {
                            let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
                            let in_blk = (b % u64::from(BLOCK_BEATS)) as u16;
                            if let Ok(i) = blocks.binary_search_by_key(&blk_idx, |b| b.block_index) {
                                if let Some(rec) = blocks[i].get_beat(in_blk) {
                                    player.apply_forward(rec)?;
                                }
                            }
                        }
                        Ok(())
                    })?;
                } else if target.beat() < self.pos.beat() {
                    self.seek_beat(target.beat())?;
                }
                self.pos = target;
                Ok(())
            }
            ExecRegime::SlowSubBeat => self.seek_subbeat(target.beat(), target.sub()),
        }
    }

    pub fn compose(&mut self, w_play: u16, h_play: u16) -> ComposedView {
        let view = SafeLogicalView { base: &self.archive.logical, lines: &self.line_overlay };
        // A hybrid picture scales as one unit. Only pure text reflows to an
        // arbitrary column count. Fixed-cell clients can use compose_viewport.
        let w_play = if self.spatial.h_spatial > 0 { self.spatial.term_cols } else { w_play };
        let h_play = if self.spatial.alt_screen() { self.spatial.term_rows } else { h_play };
        compose_viewport(
            &view,
            self.logical_head,
            self.logical_tail_bytes,
            &self.spatial,
            &mut self.glyphs,
            w_play,
            h_play,
            self.scroll_up,
            0,
        )
    }

    pub fn compose_native(&mut self) -> ComposedView {
        let w = self.spatial.term_cols.max(1);
        let h = self.spatial.term_rows.max(1);
        self.compose(w, h)
    }

    pub fn next_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        for blk in &self.archive.blocks {
            if blk.block_index < start_blk { continue; }
            let query = if blk.block_index == start_blk { start_in } else { 0 };
            if let Some(hit) = bitmap_next_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
    }

    pub fn prev_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        for blk in self.archive.blocks.iter().rev() {
            if blk.block_index > start_blk { continue; }
            let query = if blk.block_index == start_blk { start_in } else { BLOCK_BEATS - 1 };
            if let Some(hit) = bitmap_prev_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
    }

    /// Expose spatial screen directly for tests inspecting `SPATIAL_ARENA`.
    pub fn spatial_grid(&self) -> &Screen {
        &self.spatial.grid
    }
}
