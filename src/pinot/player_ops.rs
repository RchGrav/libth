//! Forward & `O(1)` reverse `BeatOp` execution helpers for `PinotPlayer`.

use super::block::{BeatOp, BeatRecord};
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

    fn prepare_subbeat_base(&mut self, beat: u64, rec: &BeatRecord) -> Result<()> {
        let first_is_subbeat = rec
            .ops
            .iter()
            .find(|o| matches!(o, BeatOp::SubBeat(_) | BeatOp::SpatialResize { .. }))
            .is_some_and(|o| matches!(o, BeatOp::SubBeat(_)));
        let has_resize = rec.ops.iter().any(|o| matches!(o, BeatOp::SpatialResize { .. }));
        if beat == 0 {
            self.seek_beat(0)?;
            if first_is_subbeat {
                if let Some(BeatOp::SpatialResize { prev_spatial_undo_off, .. }) =
                    rec.ops.iter().find(|o| matches!(o, BeatOp::SpatialResize { .. }))
                {
                    if *prev_spatial_undo_off != 0 {
                        if let UndoEntry::SpatialResize { old_w, old_h_spatial, old_term_rows, old_flags, .. } =
                            self.archive.undo.get(*prev_spatial_undo_off)?
                        {
                            self.spatial.resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
                        }
                    }
                }
            }
            self.spatial.grid = Screen::new(self.spatial.h_spatial, self.spatial.term_cols);
        } else if !first_is_subbeat && (rec.is_barrier() || has_resize) {
            self.seek_beat(beat)?;
            self.spatial.grid = Screen::new(self.spatial.h_spatial, self.spatial.term_cols);
        } else {
            self.seek_beat(beat - 1)?;
            if let Some(snap) = &rec.glyphs {
                if snap.epoch == self.glyphs.epoch {
                    self.glyphs.restore_snapshot(snap);
                }
            } else {
                for (id, text) in &rec.glyph_adds {
                    self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                }
            }
        }
        Ok(())
    }

    fn step_subbeat_ops(
        &mut self,
        rec: &BeatRecord,
        stop_at: Option<usize>,
        mut out: Option<&mut Vec<Screen>>,
    ) -> Result<()> {
        let mut seen = 0usize;
        for op in &rec.ops {
            match op {
                BeatOp::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, .. } => {
                    self.spatial.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                }
                BeatOp::SubBeat(sbs) => {
                    if self.spatial.h_spatial == 0 && !sbs.is_empty() {
                        let (r, c) = (self.spatial.term_rows, self.spatial.term_cols);
                        self.spatial.resize_spatial(c, r, r, 0);
                    }
                    for sb in sbs {
                        self.planes.apply(&mut self.spatial.grid, &sb.payload)?;
                        if let Some(vec) = out.as_deref_mut() {
                            vec.push(self.spatial.grid.clone());
                        }
                        if stop_at == Some(seen) {
                            return Ok(());
                        }
                        seen += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Seek chronologically within `beat` across all `SubBeat` pictures and the beat-end picture.
    pub(super) fn seek_subbeat(&mut self, beat: u64, sub: u8) -> Result<()> {
        let blk_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let in_blk = (beat % u64::from(BLOCK_BEATS)) as u16;
        let rec = self
            .archive
            .find_block(blk_idx)
            .and_then(|blk| blk.get_beat(in_blk))
            .cloned();
        let Some(rec) = rec else {
            return self.seek_beat(beat);
        };
        let sb_count: usize = rec.ops.iter().map(|o| match o {
            BeatOp::SubBeat(s) => s.len(),
            _ => 0,
        }).sum();
        if sb_count == 0 {
            return self.seek_beat(beat);
        }
        let total = sb_count + 1;
        let sub = sub & 63;
        let idx = if sub == 63 {
            total - 1
        } else {
            (usize::from(sub) * total) / 64
        };
        if idx >= sb_count {
            return self.seek_beat(beat);
        }
        self.prepare_subbeat_base(beat, &rec)?;
        self.at_beat = false;
        self.step_subbeat_ops(&rec, Some(idx), None)?;
        self.pos = super::Tick::new(beat, sub);
        Ok(())
    }

    /// Reconstruct every observable spatial picture in `beat` in exact order
    /// (all intermediate `BeatOp::SubBeat` pictures followed by the beat-end picture).
    pub fn beat_pictures(&mut self, beat: u64) -> Result<Vec<Screen>> {
        let blk_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let in_blk = (beat % u64::from(BLOCK_BEATS)) as u16;
        let rec = self
            .archive
            .find_block(blk_idx)
            .and_then(|blk| blk.get_beat(in_blk))
            .cloned();
        let Some(rec) = rec else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let has_sb = rec.ops.iter().any(|o| matches!(o, BeatOp::SubBeat(s) if !s.is_empty()));
        if has_sb {
            self.prepare_subbeat_base(beat, &rec)?;
            self.step_subbeat_ops(&rec, None, Some(&mut out))?;
        }
        self.seek_beat(beat)?;
        out.push(self.spatial.grid.clone());
        Ok(out)
    }
}
