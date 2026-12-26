//! Stateless symmetric forward/backward Pinot v2.0 player with `O(1)` CoW
//! reverse via `UNDO_ARENA`, `O(log blocks)` `PNIX` + bitmap seek, and dynamic
//! `W_play` viewport composition with East Asian wide-grapheme wrapping.

use super::archive::PinotArchive;
use super::block::{flags, BeatOp, BeatRecord, PinotBlock};
use super::compose::{compose_viewport, ComposedView, LogicalView};
use super::glyphs::GlyphTable;
use super::layers::{Screen, SpatialState};
use super::logical::{LineRecord, LogicalArena};
use super::undo::UndoEntry;
use super::{bitmap_next_set, bitmap_prev_set, Speed, Tick, BLOCK_BEATS};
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
    pub(super) base: Option<(u16, u16, Vec<u8>, Screen)>,
    undo_index: super::undo::LogicalIndex,
    pub(super) held: HashMap<(usize,u16),(usize,u16)>,
    pub(super) kf_ordinals: HashMap<(usize, u16), usize>,
    /// Active resident `thalt` buffer index (`0` = primary `archive.logical`).
    pub active_thalt: u32,
    pub(super) alt_overlays: HashMap<u32, HashMap<usize, LineRecord>>,
    pub(super) thalt_heads: HashMap<u32, (u64, u32)>,
    /// Per-line CoW overlay (`line_id -> LineRecord`) so random seeks never clone `archive.logical`.
    pub line_overlay: HashMap<usize, LineRecord>,
    pub logical_head: u64,
    pub logical_tail_bytes: u32,
    pub spatial: SpatialState,
    pub glyphs: GlyphTable,
    pub pos: Tick,
    pub(super) at_beat: bool,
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
        let mut kf_ordinals = HashMap::new();
        let mut ord = 0usize;
        for (b, block) in archive.blocks.iter().enumerate() {
            for rec in &block.records {
                if rec.is_keyframe() {
                    kf_ordinals.insert((b, rec.beat_in_block), ord);
                    ord += 1;
                }
            }
        }
        let mut held=HashMap::new();
        let mut last=None;
        for (b,block) in archive.blocks.iter().enumerate(){
            for rec in &block.records {
                let at=(b,rec.beat_in_block);
                if rec.holds_picture(){if let Some(prev)=last{held.insert(at,prev);}}
                else {last=Some(at);}
            }
        }
        Self {
            held,
            archive,
            base: None,
            kf_ordinals,
            undo_index: Default::default(),
            active_thalt: 0,
            alt_overlays: HashMap::new(),
            thalt_heads: HashMap::new(),
            line_overlay: HashMap::new(),
            logical_head: 0,
            logical_tail_bytes: 0,
            spatial: SpatialState::new(rows, cols),
            glyphs: GlyphTable::new(),
            pos: Tick::from_beat(0),
            at_beat: false,
            speed: Speed::ONE,
            mouse_mode: 0,
            scroll_up: 0,
            last_seek_ops: 0,
            last_seek_blocks: 0,
        }
    }

    pub(super) fn base_arena(&self, slot: u32) -> Option<&LogicalArena> {
        if slot == 0 { Some(&self.archive.logical) }
        else { self.archive.alts.get((slot - 1) as usize) }
    }

    pub(super) fn switch_thalt_slot(&mut self, delta: u32) {
        if delta == 0 { return; }
        let (prev, next) = (self.active_thalt, self.active_thalt ^ delta);
        self.alt_overlays.insert(prev, std::mem::take(&mut self.line_overlay));
        self.thalt_heads.insert(prev, (self.logical_head, self.logical_tail_bytes));
        self.active_thalt = next;
        self.line_overlay = self.alt_overlays.remove(&next).unwrap_or_default();
        if let Some((h, tb)) = self.thalt_heads.get(&next).copied() {
            (self.logical_head, self.logical_tail_bytes) = (h, tb);
        } else if let Some((h, tb)) = self.base_arena(next).map(|a| {
            (a.lines.len() as u64, a.lines.last().map_or(0, |l| l.text.len() as u32))
        }) {
            (self.logical_head, self.logical_tail_bytes) = (h, tb);
        } else {
            (self.logical_head, self.logical_tail_bytes) = (0, 0);
        }
    }

    /// Borrow line `id` on the active `thalt` buffer with overlay applied (safe, zero `unsafe`).
    pub fn get_line(&self, id: usize) -> Option<&LineRecord> {
        self.line_overlay
            .get(&id)
            .or_else(|| self.base_arena(self.active_thalt).and_then(|a| a.lines.get(id)))
    }

    /// Borrow line `id` from a specific resident `thalt` buffer (`0` = primary).
    pub fn get_thalt_line(&self, slot: u32, id: usize) -> Option<&LineRecord> {
        if slot == self.active_thalt { self.get_line(id) }
        else {
            self.alt_overlays.get(&slot).and_then(|m| m.get(&id))
                .or_else(|| self.base_arena(slot).and_then(|a| a.lines.get(id)))
        }
    }

    pub(super) fn set_line_truncated(&mut self, id: usize, truncated: bool) {
        if let Some(ov) = self.line_overlay.get_mut(&id) {
            ov.truncated = truncated;
        } else if let Some(base) = self.base_arena(self.active_thalt).and_then(|a| a.lines.get(id)) {
            if base.truncated != truncated {
                let mut cloned = base.clone();
                cloned.truncated = truncated;
                self.line_overlay.insert(id, cloned);
            }
        }
    }

    /// Unwind `UNDO_ARENA` entries `>= min_undo_off` onto `self.line_overlay`
    /// so `LOGICAL_ARENA` matches checkpoint state without cloning the entire arena.
    pub(super) fn unwind_logical_to_undo(&mut self, min_undo_off: u64) -> Result<()> {
        self.active_thalt = self.archive.active_thalt;
        self.alt_overlays.clear();
        self.thalt_heads.clear();
        self.line_overlay.clear();
        let mut head = self.base_arena(self.active_thalt).map_or(0, |a| a.lines.len());
        let offsets = self.undo_index.offsets(&self.archive.undo, min_undo_off)?;
        for off in offsets.into_iter().rev() {
            let entry = self.archive.undo.get(off)?;
            match entry {
                UndoEntry::LogicalPatch { target_line_id, old_line, .. } => {
                    self.line_overlay.insert(target_line_id as usize, old_line);
                }
                UndoEntry::LogicalTruncate { old_head, new_head } => {
                    head = head.max(old_head as usize);
                    for id in new_head..old_head { self.set_line_truncated(id as usize, false); }
                }
                UndoEntry::LogicalSplice { target_line_id, prefix, old_bytes, new_len } => {
                    let id = target_line_id as usize;
                    if self.get_line(id).is_some() {
                        self.splice_line(id, prefix as usize, new_len as usize, &old_bytes);
                    }
                }
                UndoEntry::LogicalReflow(inv) => {
                    self.apply_reflow_overlay(&inv, false, Some(&mut head))?;
                }
                UndoEntry::ThaltSwitch { delta } => {
                    self.logical_head = head as u64;
                    self.switch_thalt_slot(delta);
                    head = self.logical_head as usize;
                }
                UndoEntry::SpatialResize { .. } => {}
            }
        }
        Ok(())
    }

    /// Apply one beat record forward across both arenas.
    pub fn apply_forward(&mut self, rec: &BeatRecord) -> Result<()> {
        if let Some(k) = &rec.keyframe {
            if !self.archive.undo.is_empty()
                && (!self.archive.logical.lines.is_empty() || !self.archive.alts.is_empty())
            {
                self.unwind_logical_to_undo(k.undo_arena_offset)?;
            }
        }
        self.apply_picture_with_ord(rec, None)
    }

    pub(super) fn apply_picture_with_ord(&mut self, rec: &BeatRecord, kf_ord: Option<usize>) -> Result<()> {
        self.at_beat = false;
        self.spatial.cursor = rec.cursor;
        self.mouse_mode = rec.mouse_mode.unwrap_or(0);
        let explicit_snap = rec.glyphs.is_some();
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
            self.spatial.term_cols = kf.term_cols;
            self.spatial.term_rows = kf.term_rows;
            self.spatial.flags = kf.spatial_flags;
            self.spatial.h_spatial = kf.spatial_h;
            let cached = self
                .base
                .as_ref()
                .is_some_and(|(w, h, data, _)| (*w, *h) == (kf.term_cols, kf.spatial_h) && *data == kf.spatial_snapshot);
            if !cached || !explicit_snap {
                let mut data = self.base.take().map(|(_, _, bytes, _)| bytes).unwrap_or_default();
                let mut grid = Screen::new(kf.spatial_h, kf.term_cols);
                if explicit_snap {
                    super::rle::read_full(&mut grid, &kf.spatial_snapshot)?;
                } else {
                    self.glyphs.clear_for_keyframe();
                    super::rle::read_full_with_glyphs(&mut grid, &kf.spatial_snapshot, &mut self.glyphs)?;
                }
                data.clone_from(&kf.spatial_snapshot);
                self.base = Some((kf.term_cols, kf.spatial_h, data, grid));
            }
            self.glyphs.kf_major = kf.kf_major;
            self.glyphs.kf_minor = kf.kf_minor;
            self.glyphs.epoch = kf.kf_major;
            if !explicit_snap {
                if let Some(list) = kf_ord.and_then(|m| self.archive.kf_newcomers.get(m)) {
                    self.glyphs.append_newcomers(list);
                }
                for (id, text) in &rec.glyph_adds {
                    self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                }
            }
            self.spatial.grid.copy_from(&self.base.as_ref().unwrap().3);
            if self.archive.logical.lines.is_empty() && self.archive.alts.is_empty() {
                let has_switch = rec.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { .. }));
                if !has_switch && self.active_thalt != kf.active_thalt {
                    self.switch_thalt_slot(self.active_thalt ^ kf.active_thalt);
                }
                if !has_switch {
                    let head_delta: i64 = rec.ops.iter().map(|op| match op {
                        BeatOp::LogicalAppend(ls) => ls.len() as i64,
                        BeatOp::LogicalReflow { op, .. } => i64::from(op.new_lines) - i64::from(op.old_lines),
                        _ => 0,
                    }).sum();
                    self.logical_head = (kf.logical_line_head as i64 - head_delta).max(0) as u64;
                }
                for op in &rec.ops {
                    if matches!(op, BeatOp::LogicalAppend(_) | BeatOp::LogicalExtend { .. }
                        | BeatOp::LogicalPatch { .. } | BeatOp::LogicalTruncate { .. }
                        | BeatOp::LogicalSplice { .. } | BeatOp::LogicalReflow { .. }
                        | BeatOp::ThaltSwitch { .. }) {
                        self.apply_op_forward(op)?;
                    }
                }
                self.logical_head = kf.logical_line_head;
                self.logical_tail_bytes = kf.logical_tail_bytes;
            }
            for op in &rec.ops {
                if let BeatOp::Cursor(c) = op { self.spatial.cursor = *c; }
            }
            return Ok(());
        }
        let can_restore_direct = (rec.flags & flags::LIVE_STEP) == 0 && self.base.is_some()
            && rec.differential.as_ref().is_some_and(|d| d.base_kf_major == self.glyphs.kf_major && self.glyphs.kf_minor == 0);
        for op in &rec.ops {
            if can_restore_direct && matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }) { continue; }
            self.apply_op_forward(op)?;
        }
        if can_restore_direct { self.restore_spatial(rec)?; }
        Ok(())
    }

    /// Both directions address the destination from the same full picture.
    pub(super) fn restore_spatial(&mut self, rec: &BeatRecord) -> Result<()> {
        if self.spatial.h_spatial == 0 { return Ok(()) }
        let base = &self.base.as_ref().ok_or(Error::Corrupt)?.3;
        self.spatial.grid.copy_from(base);
        if let Some(d) = &rec.differential {
            super::rotation::apply(&mut self.spatial.grid, &d.diff_from_kf, false)?;
        }
        Ok(())
    }

    /// Recover the record for a remote open block after applying a live
    /// transition. Retains `LIVE_STEP` reversible transport ops directly.
    pub fn retain_current(&self, frame: &BeatRecord) -> Result<BeatRecord> {
        let retained = frame.archived_copy();
        if frame.flags & flags::LIVE_STEP != 0
            && self.spatial.h_spatial != 0
            && !frame.holds_picture()
            && self.base.is_none()
        {
            return Err(Error::Corrupt);
        }
        Ok(retained)
    }

    /// Restore the previous complete state, including its dictionary and cursor.
    pub fn apply_backward(&mut self, rec: &BeatRecord) -> Result<()> {
        self.at_beat = false;
        let current = (self.pos.beat() / u64::from(BLOCK_BEATS)) as u32;
        let b = self
            .archive
            .find_block(current)
            .into_iter()
            .chain(&self.archive.blocks)
            .find(|b| {
                b.get_beat(rec.beat_in_block).is_some_and(|r| {
                    if (r.flags & flags::LIVE_STEP) == 0 && !r.is_keyframe() {
                        let mut anchor_copy = rec.archived_copy();
                        anchor_copy.flags = r.flags;
                        if let (Some(cd), Some(rd)) =
                            (anchor_copy.differential.as_mut(), r.differential.as_ref())
                        {
                            cd.diff_from_kf.clone_from(&rd.diff_from_kf);
                        }
                        *r == anchor_copy
                    } else {
                        let mut copy = rec.archived_copy();
                        copy.flags = r.flags;
                        *r == copy
                    }
                })
            })
            .ok_or(Error::InvalidArg)?;
        let at = u64::from(b.block_index) * u64::from(BLOCK_BEATS) + u64::from(rec.beat_in_block);
        if at == 0 {
            self.seek_before_first(0);
            return Ok(());
        }
        self.seek_beat(at - 1)
    }

    fn seek_before_first(&mut self, beat: u64) {
        self.pos = Tick::from_beat(beat);
        self.logical_head = 0;
        self.logical_tail_bytes = 0;
        self.active_thalt = 0;
        self.alt_overlays.clear();
        self.thalt_heads.clear();
        self.line_overlay.clear();
        self.spatial = SpatialState::new(self.archive.initial_rows, self.archive.initial_cols);
        self.mouse_mode = 0;
        self.glyphs = GlyphTable::new();
        self.last_seek_ops = 0;
        self.last_seek_blocks = 0;
    }

    /// Reconstruct `target_beat` via `O(log blocks)` `PNIX` + bitmap jump (one full frame and at most one direct differential).
    pub fn seek_beat(&mut self, target_beat: u64) -> Result<()> {
        self.at_beat = false;
        self.seek_checkpoint(target_beat)?;
        self.at_beat = true;
        Ok(())
    }

    fn seek_checkpoint(&mut self, target_beat: u64) -> Result<()> {
        let Some(active) = self.prev_active_beat(target_beat) else {
            self.seek_before_first(target_beat);
            return Ok(());
        };
        let target_blk_idx = (active / u64::from(BLOCK_BEATS)) as u32;
        let target_in = (active % u64::from(BLOCK_BEATS)) as u16;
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
            bitmap_prev_set(&self.archive.blocks[kf_pos].keyframe_bitmap, BLOCK_BEATS - 1).ok_or(Error::Corrupt)?
        };

        self.with_blocks(|player, blocks| player.replay_seek(blocks, (kf_pos, kf_in), (tpos, target_in), target_beat))
    }

    // Temporarily split record storage from mutable playback state. Replay
    // still reads the logical and undo arenas. Restore blocks even on Err.
    pub(super) fn with_blocks<T>(&mut self, f: impl FnOnce(&mut Self, &[PinotBlock]) -> T) -> T {
        let blocks = std::mem::take(&mut self.archive.blocks);
        let result = f(self, &blocks);
        self.archive.blocks = blocks;
        result
    }

    pub fn compose(&mut self, w_play: u16, h_play: u16) -> ComposedView {
        let base = if self.active_thalt == 0 {
            &self.archive.logical
        } else {
            self.archive.alts.get((self.active_thalt - 1) as usize).unwrap_or(&self.archive.logical)
        };
        let view = SafeLogicalView { base, lines: &self.line_overlay };
        // A hybrid picture scales as one unit. Only pure text reflows to an
        // arbitrary column count. Fixed-cell clients can use compose_viewport.
        let w_play = if self.spatial.h_spatial > 0 {
            self.spatial.term_cols
        } else {
            w_play
        };
        let h_play = if self.spatial.alt_screen() {
            self.spatial.term_rows
        } else {
            h_play
        };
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
        let start = self.archive.blocks.partition_point(|b| b.block_index < start_blk);
        for blk in &self.archive.blocks[start..] {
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
        let end = self.archive.blocks.partition_point(|b| b.block_index <= start_blk);
        for blk in self.archive.blocks[..end].iter().rev() {
            let query = if blk.block_index == start_blk {
                start_in
            } else {
                BLOCK_BEATS - 1
            };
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
