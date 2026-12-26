//! Forward & `O(1)` reverse `BeatOp` execution helpers for `PinotPlayer`.

use super::block::BeatOp;
use super::layers::Screen;
use super::player::PinotPlayer;
use super::undo::UndoEntry;
use super::BLOCK_BEATS;
use crate::{Error, Result};

impl PinotPlayer {
    /// Clone a base line only on its first edit. Invalid UTF-8 boundaries
    /// must leave even the presence of an overlay unchanged.
    pub(super) fn splice_line(&mut self, id: usize, prefix: usize, remove: usize, text: &str) -> Option<u32> {
        let original = self.get_line(id).map_or("", |l| l.text.as_str());
        let start = prefix.min(original.len());
        let end = start.saturating_add(remove).min(original.len());
        if !original.is_char_boundary(start) || !original.is_char_boundary(end) {
            return None;
        }
        let fallback = if !self.line_overlay.contains_key(&id) {
            self.base_arena(self.active_thalt).and_then(|a| a.lines.get(id)).cloned()
        } else {
            None
        };
        let line = self.line_overlay.entry(id).or_insert_with(|| fallback.unwrap_or_default());
        line.text.replace_range(start..end, text);
        Some(line.text.len() as u32)
    }

    pub(super) fn apply_reflow_overlay(
        &mut self,
        op: &super::logical_reflow::LogicalReflowOp,
        reverse: bool,
        unwind_head: Option<&mut usize>,
    ) -> Result<()> {
        let start = op.start_line as usize;
        let old_count = if reverse { op.new_lines } else { op.old_lines } as usize;
        let new_count = if reverse { op.old_lines } else { op.new_lines } as usize;
        let old_slice: Vec<_> = (start..start + old_count)
            .map(|id| self.get_line(id).cloned().unwrap_or_default())
            .collect();
        let replaced = op.apply(&old_slice, reverse)?;
        if new_count == old_count {
            for (i, line) in replaced.into_iter().enumerate() {
                self.line_overlay.insert(start + i, line);
            }
        } else {
            let old_head = unwind_head
                .as_deref()
                .copied()
                .unwrap_or(self.logical_head as usize);
            let tail: Vec<_> = (start + old_count..old_head)
                .map(|id| self.get_line(id).cloned().unwrap_or_default())
                .collect();
            for (i, line) in replaced.into_iter().enumerate() {
                self.line_overlay.insert(start + i, line);
            }
            for (i, line) in tail.into_iter().enumerate() {
                self.line_overlay.insert(start + new_count + i, line);
            }
            let new_head = start + new_count + old_head.saturating_sub(start + old_count);
            for id in new_head..old_head {
                self.line_overlay.remove(&id);
            }
            if let Some(vh) = unwind_head {
                *vh = new_head;
            } else {
                self.logical_head = new_head as u64;
                self.logical_tail_bytes = self
                    .logical_head
                    .checked_sub(1)
                    .and_then(|id| self.get_line(id as usize))
                    .map_or(0, |l| l.text.len() as u32);
            }
        }
        Ok(())
    }

    pub(super) fn apply_op_forward(&mut self, op: &BeatOp) -> Result<()> {
        match op {
            BeatOp::LogicalAppend(lines) => {
                for l in lines {
                    let id = self.logical_head as usize;
                    self.line_overlay.insert(id, l.clone());
                    self.logical_head = self.logical_head.saturating_add(1);
                    self.logical_tail_bytes = l.text.len() as u32;
                }
            }
            BeatOp::LogicalExtend {
                utf8,
                spans,
                hard_newline,
            } => {
                if self.logical_head > 0 {
                    let id = (self.logical_head - 1) as usize;
                    let fallback = (!self.line_overlay.contains_key(&id))
                        .then(|| self.base_arena(self.active_thalt).and_then(|a| a.lines.get(id)).cloned())
                        .flatten();
                    let line = self
                        .line_overlay
                        .entry(id)
                        .or_insert_with(|| fallback.unwrap_or_default());
                    let base = line.text.len() as u32;
                    line.text.push_str(utf8);
                    line.append_spans(spans, base);
                    if *hard_newline {
                        line.hard_newline = true;
                    }
                    self.logical_tail_bytes = line.text.len() as u32;
                }
            }
            BeatOp::LogicalPatch {
                target_line_id, line, ..
            } => {
                self.line_overlay.insert(*target_line_id as usize, line.clone());
                if *target_line_id + 1 == self.logical_head {
                    self.logical_tail_bytes = line.text.len() as u32;
                }
            }
            BeatOp::LogicalTruncate {
                old_count, new_count, ..
            } => {
                for id in *new_count..*old_count {
                    self.set_line_truncated(id as usize, true);
                }
            }
            BeatOp::LogicalAdvance { count, open_tail_bytes } => {
                self.logical_head = self.logical_head.saturating_add(*count);
                self.logical_tail_bytes = open_tail_bytes.unwrap_or_else(|| {
                    self.logical_head
                        .checked_sub(1)
                        .and_then(|id| self.get_line(id as usize))
                        .map_or(0, |l| l.text.len() as u32)
                });
            }
            BeatOp::LogicalTailAdvance { delta_bytes, .. } => {
                self.logical_tail_bytes = self.logical_tail_bytes.saturating_add(*delta_bytes);
            }
            BeatOp::LogicalSplice {
                target_line_id,
                prefix,
                old_bytes,
                new_bytes,
                ..
            } => {
                if let Some(len) =
                    self.splice_line(*target_line_id as usize, *prefix as usize, old_bytes.len(), new_bytes)
                {
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = len;
                    }
                }
            }
            BeatOp::LogicalReflow { op, .. } => {
                self.apply_reflow_overlay(op, false, None)?;
            }
            BeatOp::ThaltSwitch { delta } => {
                self.switch_thalt_slot(*delta);
            }
            BeatOp::SpatialResize {
                new_w,
                new_h_spatial,
                new_term_rows,
                flags,
                kf_planes,
                ..
            } => {
                self.spatial
                    .resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                if !kf_planes.is_empty() {
                    super::rle::apply_spatial_xor(&mut self.spatial.grid, kf_planes)?;
                }
            }
            BeatOp::SpatialXor(payload) => {
                super::rle::apply_spatial_xor(&mut self.spatial.grid, payload)?;
            }
            BeatOp::SpatialRotate {
                top,
                bot,
                k,
                xor_payload,
            } => {
                self.spatial.grid.rotate_rows(*top, *bot, i32::from(*k));
                if !xor_payload.is_empty() {
                    super::rle::apply_spatial_xor(&mut self.spatial.grid, xor_payload)?;
                }
            }
            BeatOp::Cursor(c) => {
                self.spatial.cursor = *c;
            }
            BeatOp::SubBeat(_) | BeatOp::Mouse(_) => {}
        }
        Ok(())
    }

    pub(super) fn apply_op_backward(&mut self, op: &BeatOp) -> Result<()> {
        match op {
            BeatOp::LogicalAppend(lines) => {
                self.logical_head = self.logical_head.saturating_sub(lines.len() as u64);
                for i in 0..lines.len() {
                    self.line_overlay.remove(&((self.logical_head as usize) + i));
                }
                self.logical_tail_bytes = self
                    .logical_head
                    .checked_sub(1)
                    .and_then(|id| self.get_line(id as usize))
                    .map_or(0, |l| l.text.len() as u32);
            }
            BeatOp::LogicalExtend {
                utf8,
                spans,
                hard_newline,
            } => {
                if self.logical_head > 0 {
                    let id = (self.logical_head - 1) as usize;
                    let fallback = (!self.line_overlay.contains_key(&id))
                        .then(|| self.base_arena(self.active_thalt).and_then(|a| a.lines.get(id)).cloned())
                        .flatten();
                    let line = self
                        .line_overlay
                        .entry(id)
                        .or_insert_with(|| fallback.unwrap_or_default());
                    let new_len = line.text.len().saturating_sub(utf8.len());
                    line.text.truncate(new_len);
                    let keep = line.spans.len().saturating_sub(spans.len());
                    line.spans.truncate(keep);
                    if *hard_newline {
                        line.hard_newline = false;
                    }
                    self.logical_tail_bytes = new_len as u32;
                }
            }
            BeatOp::LogicalPatch {
                target_line_id,
                prev_undo_off,
                ..
            } => {
                if let UndoEntry::LogicalPatch { old_line, .. } = self.archive.undo.get(*prev_undo_off)? {
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = old_line.text.len() as u32;
                    }
                    self.line_overlay.insert(*target_line_id as usize, old_line);
                } else {
                    return Err(Error::Corrupt);
                }
            }
            BeatOp::LogicalTruncate { undo_off, .. } => {
                if let UndoEntry::LogicalTruncate { old_head, new_head } = self.archive.undo.get(*undo_off)? {
                    for id in new_head..old_head {
                        self.set_line_truncated(id as usize, false);
                    }
                } else {
                    return Err(Error::Corrupt);
                }
            }
            BeatOp::LogicalAdvance { count, .. } => {
                self.logical_head = self.logical_head.saturating_sub(*count);
                self.logical_tail_bytes = self
                    .logical_head
                    .checked_sub(1)
                    .and_then(|id| self.get_line(id as usize))
                    .map_or(0, |l| l.text.len() as u32);
            }
            BeatOp::LogicalTailAdvance { delta_bytes, .. } => {
                self.logical_tail_bytes = self.logical_tail_bytes.saturating_sub(*delta_bytes);
            }
            BeatOp::LogicalSplice {
                target_line_id,
                prefix,
                old_bytes,
                new_bytes,
                ..
            } => {
                if let Some(len) =
                    self.splice_line(*target_line_id as usize, *prefix as usize, new_bytes.len(), old_bytes)
                {
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = len;
                    }
                }
            }
            BeatOp::LogicalReflow { op, .. } => {
                self.apply_reflow_overlay(op, true, None)?;
            }
            BeatOp::ThaltSwitch { delta } => {
                self.switch_thalt_slot(*delta);
            }
            BeatOp::SpatialResize {
                prev_spatial_undo_off, ..
            } => {
                if *prev_spatial_undo_off == 0 {
                    return Err(Error::Corrupt);
                }
                if let UndoEntry::SpatialResize {
                    old_w,
                    old_h_spatial,
                    old_term_rows,
                    old_flags,
                    old_planes,
                } = self.archive.undo.get(*prev_spatial_undo_off)?
                {
                    self.spatial
                        .resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
                    if !old_planes.is_empty() {
                        super::rle::apply_spatial_xor(&mut self.spatial.grid, &old_planes)?;
                    }
                } else {
                    return Err(Error::Corrupt);
                }
            }
            BeatOp::SpatialXor(payload) => {
                super::rle::apply_spatial_xor(&mut self.spatial.grid, payload)?;
            }
            BeatOp::SpatialRotate {
                top,
                bot,
                k,
                xor_payload,
            } => {
                if !xor_payload.is_empty() {
                    super::rle::apply_spatial_xor(&mut self.spatial.grid, xor_payload)?;
                }
                self.spatial.grid.rotate_rows(*top, *bot, -i32::from(*k));
            }
            BeatOp::Cursor(_) | BeatOp::SubBeat(_) | BeatOp::Mouse(_) => {}
        }
        Ok(())
    }

    pub(super) fn seek_subbeat(
        &mut self,
        beat: u64,
        sub: u8,
        clock: Option<(&super::clock::PlaybackClock, u64)>,
    ) -> Result<()> {
        self.seek_beat(beat)?;
        if let Some(frame) = self
            .archive
            .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
        {
            let withdrawn=super::subbeat::reverse(&mut self.spatial, frame, &self.archive.undo, Some(sub), clock, None)?;
            // Before the terminating LF the inline row has not graduated.
            if withdrawn>0 {
                self.logical_head=self.logical_head.saturating_sub(withdrawn);
                self.logical_tail_bytes=self.logical_head.checked_sub(1)
                    .and_then(|id|self.get_line(id as usize)).map_or(0,|l|l.text.len() as u32);
            }
        }
        self.pos = super::Tick::new(beat, sub);
        self.at_beat = false;
        Ok(())
    }

    /// Return reverse `SubBeatEntry` unwind counts in chronological order before the beat's final state.
    pub fn beat_subbeat_unwind_counts(&self, beat: u64) -> Vec<usize> {
        let Some(frame) = self
            .archive
            .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
        else {
            return Vec::new();
        };
        let mut total = 0usize;
        let mut first_is_run = false;
        let mut seen_first = false;
        for op in &frame.ops {
            if let super::block::BeatOp::SubBeat(group) = op {
                for entry in group {
                    if !seen_first {
                        first_is_run = (entry.subtick & super::beat_op::SUBBEAT_RUN_FLAG) != 0;
                        seen_first = true;
                    }
                    total += 1;
                }
            }
        }
        if total == 0 {
            return Vec::new();
        }
        let max_k = if first_is_run { total.saturating_sub(1) } else { total };
        (1..=max_k).rev().collect()
    }

    /// Position the player at `beat` using chronological step `op` (`0` = final beat state,
    /// `1..=max_k` = earlier sub-beat states oldest-first, `max_k + 1` = final beat state).
    pub fn seek_beat_step(&mut self, beat: u64, op: u64) -> Result<()> {
        if op == 0 {
            return self.seek_beat(beat);
        }
        let max_k = self.beat_subbeat_unwind_counts(beat).len();
        let unwind = (max_k + 1).saturating_sub(op as usize);
        self.seek_beat_unwind(beat, unwind)
    }

    /// Position the player at `beat` unwound by exactly `unwind_ops` `SubBeatEntry` items from the end.
    pub fn seek_beat_unwind(&mut self, beat: u64, unwind_ops: usize) -> Result<()> {
        self.seek_beat(beat)?;
        if unwind_ops == 0 {
            return Ok(());
        }
        if let Some(frame) = self
            .archive
            .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
        {
            let withdrawn = super::subbeat::reverse_count(&mut self.spatial, frame, &self.archive.undo, unwind_ops)?;
            if withdrawn > 0 {
                self.logical_head = self.logical_head.saturating_sub(withdrawn);
                self.logical_tail_bytes = self
                    .logical_head
                    .checked_sub(1)
                    .and_then(|id| self.get_line(id as usize))
                    .map_or(0, |l| l.text.len() as u32);
            }
        }
        self.at_beat = false;
        Ok(())
    }

    /// Enumerate pictures in transmission order, preserving same-tick writes.
    pub fn beat_pictures(&mut self, beat: u64) -> Result<Vec<Screen>> {
        self.seek_beat(beat)?;
        let Some(frame) = self
            .archive
            .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
        else {
            return Ok(Vec::new());
        };
        let mut pictures = vec![self.spatial.grid.clone()];
        let mut state = self.spatial.clone();
        super::subbeat::reverse(&mut state, frame, &self.archive.undo, None, None, Some(&mut pictures))?;
        pictures.reverse();
        Ok(pictures)
    }

    /// Number of resident `thalt` buffers (`1` = primary only, `1 + alts.len()` or live max).
    pub fn thalt_slot_count(&self) -> u32 {
        let base = 1 + self.archive.alts.len() as u32;
        let max_seen = self.thalt_heads.keys().copied().map(|k| k + 1).max().unwrap_or(0);
        base.max(self.active_thalt + 1).max(max_seen)
    }

    /// Line count of resident `thalt` buffer `slot` at the player's current position.
    pub fn thalt_slot_len(&self, slot: u32) -> usize {
        let base_len = self.base_arena(slot).map_or(0, |a| a.lines.len());
        if slot == self.active_thalt {
            (self.logical_head as usize).max(base_len)
        } else {
            self.thalt_heads.get(&slot).map_or(base_len, |&(h, _)| (h as usize).max(base_len))
        }
    }
}
