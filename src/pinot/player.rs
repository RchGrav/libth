//! Stateless symmetric forward/backward Pinot v2.0 player with `O(1)` CoW
//! reverse via `UNDO_ARENA`, `O(log blocks)` `PNIX` + bitmap seek, and dynamic
//! `W_play` viewport composition with East Asian wide-grapheme wrapping.

use super::archive::PinotArchive;
use super::block::{BeatOp, BeatRecord};
use super::compose::{compose_viewport, ComposedView, LogicalView};
use super::glyphs::GlyphTable;
use super::layers::{Screen, SpatialState};
use super::logical::{LineRecord, LogicalArena};
use super::rle::apply_spatial_xor;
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
    /// Per-line CoW overlay (`line_id -> LineRecord`) so random seeks never clone `archive.logical`.
    pub line_overlay: HashMap<usize, LineRecord>,
    pub logical_head: u64,
    pub logical_tail_bytes: u32,
    pub spatial: SpatialState,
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
                    if let Some(mut line) = self.get_line(id).cloned() {
                        let p = (prefix as usize).min(line.text.len());
                        let end = p.saturating_add(new_len as usize).min(line.text.len());
                        if line.text.is_char_boundary(p) && line.text.is_char_boundary(end) {
                            line.text.replace_range(p..end, &old_bytes);
                            self.line_overlay.insert(id, line);
                        }
                    }
                }
                UndoEntry::SpatialResize { .. } => {}
            }
        }
        Ok(())
    }

    /// Apply one beat record forward across both arenas.
    pub fn apply_forward(&mut self, rec: &BeatRecord) -> Result<()> {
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
                apply_spatial_xor(&mut self.spatial.grid, &kf.spatial_snapshot)?;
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
                apply_spatial_xor(&mut self.spatial.grid, &an.anchor_prev_spatial)?;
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
        if rec.is_keyframe() && !rec.ops.iter().any(|o| matches!(o, BeatOp::SpatialResize { .. })) {
            return Err(Error::InvalidArg);
        }
        for op in rec.ops.iter().rev() {
            self.apply_op_backward(op)?;
        }
        Ok(())
    }

    /// Reconstruct `target_beat` via `O(log blocks)` `PNIX` + bitmap jump (`<= 10` ops, `<= 2` blocks).
    pub fn seek_beat(&mut self, target_beat: u64) -> Result<()> {
        if self.archive.blocks.is_empty() {
            return Ok(());
        }
        let target_blk_idx = (target_beat / u64::from(BLOCK_BEATS)) as u32;
        let target_in = (target_beat % u64::from(BLOCK_BEATS)) as u16;
        let Some(tpos) = self.archive.find_block_pos(target_blk_idx).or_else(|| {
            let p = self.archive.blocks.partition_point(|b| b.block_index < target_blk_idx);
            p.checked_sub(1)
        }) else {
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
                        self.pos = Tick::from_beat(target_beat);
                        self.last_seek_ops = 0;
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

        let kf_rec = self.archive.blocks[kf_pos].get_beat(kf_in).ok_or(Error::Corrupt)?.clone();
        let kf_beat = u64::from(self.archive.blocks[kf_pos].block_index) * u64::from(BLOCK_BEATS) + u64::from(kf_in);
        let kf_undo_off = kf_rec.keyframe.as_ref().map_or(0, |k| k.undo_arena_offset);
        self.unwind_logical_to_undo(kf_undo_off)?;
        self.apply_forward(&kf_rec)?;
        let kf_spatial_grid = self.spatial.grid.clone();
        let mut ops = 1usize;

        if target_beat <= kf_beat {
            self.pos = Tick::from_beat(kf_beat);
            self.last_seek_ops = ops;
            self.last_seek_blocks = 1;
            return Ok(());
        }

        let mut blocks_set = vec![kf_pos];
        let mut mark_block = |bp: usize| {
            if !blocks_set.contains(&bp) { blocks_set.push(bp); }
        };

        let mut prev_refs_rev: Vec<(usize, u16, u64)> = Vec::new();
        let mut prev_anchor: Option<(usize, u16, u64)> = None;
        let mut stopped = false;
        for bpos in (kf_pos..=tpos).rev() {
            let blk = &self.archive.blocks[bpos];
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            let max_in = if blk.block_index == target_blk_idx {
                target_in.min(BLOCK_BEATS - 1)
            } else if base > target_beat {
                continue;
            } else {
                BLOCK_BEATS - 1
            };
            mark_block(bpos);
            let mut cur = max_in;
            while let Some(bit) = bitmap_prev_set(&blk.active_bitmap, cur) {
                let abs = base + u64::from(bit);
                if abs <= kf_beat { stopped = true; break; }
                let r = blk.get_beat(bit).ok_or(Error::Corrupt)?;
                if r.is_anchor() {
                    prev_anchor = Some((bpos, bit, abs));
                    stopped = true;
                    break;
                }
                prev_refs_rev.push((bpos, bit, abs));
                if bit == 0 { break; }
                cur = bit - 1;
            }
            if stopped { break; }
        }
        prev_refs_rev.reverse();
        let fwd_steps = prev_refs_rev.len();

        let scan_end = target_beat.saturating_add(u64::from(ANCHOR_INTERVAL));
        let mut next_refs: Vec<(usize, u16, u64)> = Vec::new();
        let mut next_anchor: Option<(usize, u16, u64)> = None;
        let fwd_start_pos = if self.archive.blocks[tpos].block_index == target_blk_idx {
            tpos
        } else {
            (tpos + 1).min(self.archive.blocks.len())
        };
        let mut fwd_stopped = false;
        for (bpos, blk) in self.archive.blocks.iter().enumerate().skip(fwd_start_pos) {
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            if base > scan_end { break; }
            let start_in = if blk.block_index == target_blk_idx { target_in.saturating_add(1) } else { 0 };
            if start_in >= BLOCK_BEATS { continue; }
            mark_block(bpos);
            let mut cur = start_in;
            while let Some(bit) = bitmap_next_set(&blk.active_bitmap, cur) {
                let abs = base + u64::from(bit);
                if abs > scan_end { fwd_stopped = true; break; }
                let r = blk.get_beat(bit).ok_or(Error::Corrupt)?;
                if r.is_keyframe() || r.is_barrier() { fwd_stopped = true; break; }
                if r.is_anchor() { next_anchor = Some((bpos, bit, abs)); fwd_stopped = true; break; }
                next_refs.push((bpos, bit, abs));
                cur = bit.saturating_add(1);
                if cur >= BLOCK_BEATS { break; }
            }
            if fwd_stopped { break; }
        }
        let blocks_touched = blocks_set.len();

        let use_next = next_anchor.is_some_and(|(nbp, nbi, _)| {
            let nr = self.archive.blocks[nbp].get_beat(nbi);
            let can_rev = nr.and_then(|r| r.anchor.as_ref()).is_some_and(|a| !a.anchor_prev_spatial.is_empty() || a.spatial_h == 0);
            next_refs.len() < fwd_steps && can_rev
        });

        if use_next {
            let (nbp, nbi, nabs) = next_anchor.unwrap();
            let nrec = self.archive.blocks[nbp].get_beat(nbi).ok_or(Error::Corrupt)?.clone();
            if let Some(an) = &nrec.anchor {
                self.replay_glyph_adds(kf_pos, kf_beat, nbp, nabs);
                self.apply_anchor(an, &kf_spatial_grid)?;
                ops += 1;
                if nabs > target_beat {
                    apply_spatial_xor(&mut self.spatial.grid, &an.anchor_prev_spatial)?;
                    for op in nrec.ops.iter().rev() {
                        if !matches!(op, BeatOp::SpatialXor(_)) {
                            self.apply_op_backward(op)?;
                        }
                    }
                    ops += 1;
                }
            }
            for &(bp, bi, _) in next_refs.iter().rev() {
                let r = self.archive.blocks[bp].get_beat(bi).ok_or(Error::Corrupt)?.clone();
                self.apply_backward(&r)?;
                ops += 1;
            }
        } else {
            if let Some((abp, abi, aabs)) = prev_anchor {
                let arec = self.archive.blocks[abp].get_beat(abi).ok_or(Error::Corrupt)?.clone();
                if let Some(an) = &arec.anchor {
                    self.replay_glyph_adds(kf_pos, kf_beat, abp, aabs);
                    self.apply_anchor(an, &kf_spatial_grid)?;
                    ops += 1;
                }
            }
            for &(bp, bi, _) in &prev_refs_rev {
                let r = self.archive.blocks[bp].get_beat(bi).ok_or(Error::Corrupt)?.clone();
                self.apply_forward(&r)?;
                ops += 1;
            }
        }

        self.pos = Tick::from_beat(target_beat);
        self.last_seek_ops = ops;
        self.last_seek_blocks = blocks_touched;
        Ok(())
    }

    fn replay_glyph_adds(&mut self, kf_pos: usize, kf_beat: u64, end_pos: usize, end_beat: u64) {
        for bpos in kf_pos..=end_pos {
            let blk = &self.archive.blocks[bpos];
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            for rec in &blk.records {
                let abs = base + u64::from(rec.beat_in_block);
                if abs <= kf_beat || abs > end_beat { continue; }
                for (id, text) in &rec.glyph_adds {
                    self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                }
            }
        }
    }

    fn apply_anchor(&mut self, an: &super::block::AnchorMeta, kf_grid: &Screen) -> Result<()> {
        self.unwind_logical_to_undo(an.undo_arena_offset)?;
        self.logical_head = an.logical_line_head;
        self.logical_tail_bytes = an.logical_tail_bytes;
        self.spatial.term_cols = an.spatial_w;
        self.spatial.h_spatial = an.spatial_h;
        self.spatial.flags = an.spatial_flags;
        self.spatial.grid = kf_grid.clone();
        if !an.diff_from_kf.is_empty() {
            apply_spatial_xor(&mut self.spatial.grid, &an.diff_from_kf)?;
        }
        Ok(())
    }

    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        match self.speed.regime() {
            ExecRegime::BitmapJump => self.seek_beat(target.beat()),
            ExecRegime::CoalescedDelta | ExecRegime::SequentialBeat => {
                if target.beat() > self.pos.beat() {
                    for b in (self.pos.beat() + 1)..=target.beat() {
                        let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
                        let in_blk = (b % u64::from(BLOCK_BEATS)) as u16;
                        if let Some(rec) = self.archive.find_block(blk_idx).and_then(|blk| blk.get_beat(in_blk)).cloned() {
                            self.apply_forward(&rec)?;
                        }
                    }
                } else if target.beat() < self.pos.beat() {
                    self.seek_beat(target.beat())?;
                }
                self.pos = target;
                Ok(())
            }
            ExecRegime::SlowSubBeat => {
                self.seek_beat(target.beat())?;
                if target.sub() > 0 {
                    let b = target.beat();
                    let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
                    let in_blk = (b % u64::from(BLOCK_BEATS)) as u16;
                    if let Some(rec) = self.archive.find_block(blk_idx).and_then(|blk| blk.get_beat(in_blk)) {
                        for op in &rec.ops {
                            if let BeatOp::SubBeat(sbs) = op {
                                for sb in sbs {
                                    if sb.subtick <= target.sub() {
                                        apply_spatial_xor(&mut self.spatial.grid, &sb.payload)?;
                                    }
                                }
                            }
                        }
                    }
                }
                self.pos = target;
                Ok(())
            }
        }
    }

    pub fn compose(&mut self, w_play: u16, h_play: u16) -> ComposedView {
        let view = SafeLogicalView { base: &self.archive.logical, lines: &self.line_overlay };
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
