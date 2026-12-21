//! Forward & `O(1)` reverse `BeatOp` execution helpers for `PinotPlayer`.

use super::block::BeatOp;
use super::player::PinotPlayer;
use super::undo::UndoEntry;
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
        let line = self.line_overlay.entry(id).or_insert_with(|| {
            self.archive.logical.lines.get(id).cloned().unwrap_or_default()
        });
        line.text.replace_range(start..end, text);
        Some(line.text.len() as u32)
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
            BeatOp::LogicalExtend { utf8, spans, hard_newline } => {
                if self.logical_head > 0 {
                    let id = (self.logical_head - 1) as usize;
                    let line = self.line_overlay.entry(id).or_insert_with(|| {
                        self.archive.logical.lines.get(id).cloned().unwrap_or_default()
                    });
                    let base = line.text.len() as u32;
                    line.text.push_str(utf8);
                    line.append_spans(spans, base);
                    if *hard_newline { line.hard_newline = true; }
                    self.logical_tail_bytes = line.text.len() as u32;
                }
            }
            BeatOp::LogicalPatch { target_line_id, line, .. } => {
                self.line_overlay.insert(*target_line_id as usize, line.clone());
                if *target_line_id + 1 == self.logical_head {
                    self.logical_tail_bytes = line.text.len() as u32;
                }
            }
            BeatOp::LogicalTruncate { old_count, new_count, .. } => {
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
            BeatOp::LogicalSplice { target_line_id, prefix, old_bytes, new_bytes, .. } => {
                if let Some(len) = self.splice_line(
                    *target_line_id as usize, *prefix as usize, old_bytes.len(), new_bytes,
                ) {
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = len;
                    }
                }
            }
            BeatOp::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, kf_planes, .. } => {
                self.spatial.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                if !kf_planes.is_empty() {
                    self.planes.apply(&mut self.spatial.grid, kf_planes)?;
                }
            }
            BeatOp::SpatialXor(payload) => {
                self.planes.apply(&mut self.spatial.grid, payload)?;
            }
            BeatOp::SpatialRotate { top, bot, k, xor_payload } => {
                self.spatial.grid.rotate_rows(*top, *bot, i32::from(*k));
                if !xor_payload.is_empty() {
                    self.planes.apply(&mut self.spatial.grid, xor_payload)?;
                }
            }
            BeatOp::Cursor(c) => { self.spatial.cursor = *c; }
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
            BeatOp::LogicalExtend { utf8, spans, hard_newline } => {
                if self.logical_head > 0 {
                    let id = (self.logical_head - 1) as usize;
                    let line = self.line_overlay.entry(id).or_insert_with(|| {
                        self.archive.logical.lines.get(id).cloned().unwrap_or_default()
                    });
                    let new_len = line.text.len().saturating_sub(utf8.len());
                    line.text.truncate(new_len);
                    let keep = line.spans.len().saturating_sub(spans.len());
                    line.spans.truncate(keep);
                    if *hard_newline { line.hard_newline = false; }
                    self.logical_tail_bytes = new_len as u32;
                }
            }
            BeatOp::LogicalPatch { target_line_id, prev_undo_off, .. } => {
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
            BeatOp::LogicalSplice { target_line_id, prefix, old_bytes, new_bytes, .. } => {
                if let Some(len) = self.splice_line(
                    *target_line_id as usize, *prefix as usize, new_bytes.len(), old_bytes,
                ) {
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = len;
                    }
                }
            }
            BeatOp::SpatialResize { prev_spatial_undo_off, .. } => {
                if *prev_spatial_undo_off == 0 { return Err(Error::Corrupt); }
                if let UndoEntry::SpatialResize { old_w, old_h_spatial, old_term_rows, old_flags, old_planes } =
                    self.archive.undo.get(*prev_spatial_undo_off)?
                {
                    self.spatial.resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
                    if !old_planes.is_empty() {
                        self.planes.apply(&mut self.spatial.grid, &old_planes)?;
                    }
                } else {
                    return Err(Error::Corrupt);
                }
            }
            BeatOp::SpatialXor(payload) => { self.planes.apply(&mut self.spatial.grid, payload)?; }
            BeatOp::SpatialRotate { top, bot, k, xor_payload } => {
                if !xor_payload.is_empty() { self.planes.apply(&mut self.spatial.grid, xor_payload)?; }
                self.spatial.grid.rotate_rows(*top, *bot, -i32::from(*k));
            }
            BeatOp::Cursor(_) | BeatOp::SubBeat(_) | BeatOp::Mouse(_) => {}
        }
        Ok(())
    }
}
