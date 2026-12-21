//! Zero-clone live `CTRL_SEEK` reconstructing any `(beat, sub_tick)` directly
//! from a borrowed `PinotRecorder` without calling `finish()` (Res #3, G18).

use super::block::{flags, BeatOp, BeatRecord, KeyframeHeader, PinotBlock};
use super::glyphs::GlyphTable;
use super::layers::SpatialState;
use super::logical::{LineRecord, LogicalArena};
use super::recorder::PinotRecorder;
use super::rle::{apply_spatial_xor, encode_spatial_keyframe};
use super::undo::{UndoArena, UndoEntry};
use super::{bitmap_prev_set, Tick, BLOCK_BEATS};
use crate::{Error, Result};
use std::collections::HashMap;

/// Encoded `DN_DICT` + keyframe `DN_FRAME` response produced without cloning the archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSeekFrame {
    pub dict_bytes: Vec<u8>,
    pub frame_bytes: Vec<u8>,
}

struct LiveCursor<'a> {
    logical: &'a LogicalArena,
    undo: &'a UndoArena,
    overlay: HashMap<usize, LineRecord>,
    logical_head: u64,
    logical_tail_bytes: u32,
    spatial: SpatialState,
    glyphs: GlyphTable,
    mouse_mode: u8,
}

impl<'a> LiveCursor<'a> {
    fn line(&self, id: usize) -> Option<&LineRecord> {
        self.overlay.get(&id).or_else(|| self.logical.lines.get(id))
    }

    fn set_truncated(&mut self, id: usize, truncated: bool) {
        if let Some(ov) = self.overlay.get_mut(&id) {
            ov.truncated = truncated;
        } else if let Some(base) = self.logical.lines.get(id) {
            if base.truncated != truncated {
                let mut cloned = base.clone();
                cloned.truncated = truncated;
                self.overlay.insert(id, cloned);
            }
        }
    }

    fn unwind_undo(&mut self, min_off: u64) -> Result<()> {
        self.overlay.clear();
        for (_, entry) in self.undo.iter_from(min_off)?.into_iter().rev() {
            match entry {
                UndoEntry::LogicalPatch { target_line_id, old_line, .. } => {
                    self.overlay.insert(target_line_id as usize, old_line);
                }
                UndoEntry::LogicalTruncate { old_head, new_head } => {
                    for id in new_head..old_head {
                        self.set_truncated(id as usize, false);
                    }
                }
                UndoEntry::LogicalSplice { target_line_id, prefix, old_bytes, new_len } => {
                    let id = target_line_id as usize;
                    if let Some(mut line) = self.line(id).cloned() {
                        let p = (prefix as usize).min(line.text.len());
                        let end = p.saturating_add(new_len as usize).min(line.text.len());
                        if line.text.is_char_boundary(p) && line.text.is_char_boundary(end) {
                            line.text.replace_range(p..end, &old_bytes);
                            self.overlay.insert(id, line);
                        }
                    }
                }
                UndoEntry::SpatialResize { .. } => {}
            }
        }
        Ok(())
    }

    fn apply_record(&mut self, rec: &BeatRecord, defer_spatial_xor: bool) -> Result<()> {
        if let Some(m) = rec.mouse_mode {
            self.mouse_mode = m;
        }
        if let Some(snap) = &rec.glyphs {
            self.glyphs.restore_snapshot(snap);
        } else {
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
            for op in &rec.ops {
                if let BeatOp::Cursor(c) = op {
                    self.spatial.cursor = *c;
                }
            }
            return Ok(());
        }
        if let Some(an) = &rec.anchor {
            if !defer_spatial_xor
                && !an.anchor_prev_spatial.is_empty()
                && !rec.ops.iter().any(|o| matches!(o, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }))
            {
                apply_spatial_xor(&mut self.spatial.grid, &an.anchor_prev_spatial)?;
            }
        }
        for op in &rec.ops {
            if defer_spatial_xor && matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. }) {
                continue;
            }
            self.apply_op(op)?;
        }
        Ok(())
    }

    fn apply_op(&mut self, op: &BeatOp) -> Result<()> {
        match op {
            BeatOp::LogicalAppend(lines) => {
                for l in lines {
                    self.overlay.insert(self.logical_head as usize, l.clone());
                    self.logical_head = self.logical_head.saturating_add(1);
                    self.logical_tail_bytes = l.text.len() as u32;
                }
            }
            BeatOp::LogicalExtend { utf8, spans, hard_newline } => {
                if self.logical_head > 0 {
                    let id = (self.logical_head - 1) as usize;
                    let mut line = self.line(id).cloned().unwrap_or_default();
                    let base = line.text.len() as u32;
                    line.text.push_str(utf8);
                    line.append_spans(spans, base);
                    if *hard_newline { line.hard_newline = true; }
                    self.logical_tail_bytes = line.text.len() as u32;
                    self.overlay.insert(id, line);
                }
            }
            BeatOp::LogicalPatch { target_line_id, line, .. } => {
                self.overlay.insert(*target_line_id as usize, line.clone());
                if *target_line_id + 1 == self.logical_head {
                    self.logical_tail_bytes = line.text.len() as u32;
                }
            }
            BeatOp::LogicalTruncate { old_count, new_count, .. } => {
                for id in *new_count..*old_count {
                    self.set_truncated(id as usize, true);
                }
            }
            BeatOp::LogicalAdvance { count, open_tail_bytes } => {
                self.logical_head = self.logical_head.saturating_add(*count);
                self.logical_tail_bytes = open_tail_bytes.unwrap_or_else(|| {
                    self.logical_head
                        .checked_sub(1)
                        .and_then(|id| self.line(id as usize))
                        .map_or(0, |l| l.text.len() as u32)
                });
            }
            BeatOp::LogicalTailAdvance { delta_bytes, .. } => {
                self.logical_tail_bytes = self.logical_tail_bytes.saturating_add(*delta_bytes);
            }
            BeatOp::LogicalSplice { target_line_id, prefix, old_bytes, new_bytes, .. } => {
                let id = *target_line_id as usize;
                let mut line = self.line(id).cloned().unwrap_or_default();
                let p = (*prefix as usize).min(line.text.len());
                let end = p.saturating_add(old_bytes.len()).min(line.text.len());
                if line.text.is_char_boundary(p) && line.text.is_char_boundary(end) {
                    line.text.replace_range(p..end, new_bytes);
                    if *target_line_id + 1 == self.logical_head {
                        self.logical_tail_bytes = line.text.len() as u32;
                    }
                    self.overlay.insert(id, line);
                }
            }
            BeatOp::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, kf_planes, .. } => {
                self.spatial.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                if !kf_planes.is_empty() {
                    apply_spatial_xor(&mut self.spatial.grid, kf_planes)?;
                }
            }
            BeatOp::SpatialXor(payload) => apply_spatial_xor(&mut self.spatial.grid, payload)?,
            BeatOp::SpatialRotate { top, bot, k, xor_payload } => {
                self.spatial.grid.rotate_rows(*top, *bot, i32::from(*k));
                if !xor_payload.is_empty() {
                    apply_spatial_xor(&mut self.spatial.grid, xor_payload)?;
                }
            }
            BeatOp::Cursor(c) => self.spatial.cursor = *c,
            BeatOp::SubBeat(_) | BeatOp::Mouse(_) => {}
        }
        Ok(())
    }

    fn apply_subticks(&mut self, rec: &BeatRecord, sub: u8) -> Result<()> {
        if sub == 0 {
            return Ok(());
        }
        for op in &rec.ops {
            if let BeatOp::SubBeat(sbs) = op {
                for sb in sbs {
                    if sb.subtick <= sub {
                        apply_spatial_xor(&mut self.spatial.grid, &sb.payload)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn encode_keyframe(&self) -> LiveSeekFrame {
        let mut dict_bytes = Vec::new();
        self.glyphs.snapshot().encode(&mut dict_bytes);
        let mut ops = Vec::new();
        let take = usize::from(self.spatial.term_rows).min(self.logical_head as usize);
        let start = (self.logical_head as usize).saturating_sub(take);
        if start < self.logical_head as usize {
            let lines: Vec<LineRecord> = (start..self.logical_head as usize)
                .filter_map(|id| self.line(id).cloned())
                .collect();
            if !lines.is_empty() {
                ops.push(BeatOp::LogicalAppend(lines));
            }
        }
        ops.push(BeatOp::Cursor(self.spatial.cursor));
        let kf = BeatRecord {
            beat_in_block: 0,
            flags: flags::KEYFRAME,
            mouse_mode: Some(self.mouse_mode),
            keyframe: Some(KeyframeHeader {
                logical_line_head: self.logical_head,
                logical_tail_bytes: self.logical_tail_bytes,
                undo_arena_offset: 0,
                term_rows: self.spatial.term_rows,
                term_cols: self.spatial.term_cols,
                spatial_h: self.spatial.h_spatial,
                spatial_flags: self.spatial.flags,
                mouse_mode: self.mouse_mode,
                spatial_snapshot: encode_spatial_keyframe(&self.spatial.grid),
            }),
            anchor: None,
            glyphs: Some(self.glyphs.snapshot()),
            glyph_adds: Vec::new(),
            ops,
        };
        let mut frame_bytes = Vec::new();
        kf.encode(&mut frame_bytes);
        LiveSeekFrame { dict_bytes, frame_bytes }
    }
}

/// Reconstruct `(dict, keyframe)` at `tick` directly from borrowed recorder slices.
/// Respects `tick.sub()` when `SubBeat` entries exist on the target beat.
pub fn seek_recorder_tick(rec: &PinotRecorder, tick: Tick) -> Result<LiveSeekFrame> {
    let sealed = rec.sealed_blocks();
    let cur = rec.current_block();
    let mut blocks: Vec<&PinotBlock> = sealed.iter().collect();
    if !cur.records.is_empty() {
        blocks.push(cur);
    }

    let mut cur_state = LiveCursor {
        logical: &rec.logical,
        undo: &rec.undo,
        overlay: HashMap::new(),
        logical_head: 0,
        logical_tail_bytes: 0,
        spatial: SpatialState::new(rec.spatial_curr.term_rows, rec.spatial_curr.term_cols),
        glyphs: GlyphTable::new(),
        mouse_mode: 0,
    };
    if blocks.is_empty() {
        return Ok(cur_state.encode_keyframe());
    }

    let target_beat = tick.beat();
    let target_blk = (target_beat / u64::from(BLOCK_BEATS)) as u32;
    let target_in = (target_beat % u64::from(BLOCK_BEATS)) as u16;
    let tpos = blocks
        .iter()
        .rposition(|b| b.block_index <= target_blk)
        .ok_or(Error::Corrupt)?;

    // Locate latest keyframe <= target_beat across borrowed blocks.
    let mut kf_loc = None;
    for bpos in (0..=tpos).rev() {
        let blk = blocks[bpos];
        let max_in = if blk.block_index == target_blk { target_in } else { BLOCK_BEATS - 1 };
        if let Some(bit) = bitmap_prev_set(&blk.keyframe_bitmap, max_in) {
            kf_loc = Some((bpos, bit));
            break;
        }
    }
    let Some((kf_pos, kf_in)) = kf_loc else {
        return Ok(cur_state.encode_keyframe());
    };
    let kf_blk = blocks[kf_pos];
    let kf_rec = kf_blk.get_beat(kf_in).ok_or(Error::Corrupt)?;
    let kf_beat = u64::from(kf_blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(kf_in);
    cur_state.unwind_undo(kf_rec.keyframe.as_ref().map_or(0, |k| k.undo_arena_offset))?;
    cur_state.apply_record(kf_rec, false)?;

    let mut target_rec_opt = if target_beat == kf_beat { Some(kf_rec) } else { None };
    let mut deferred_subbeats = false;
    for &blk in &blocks[kf_pos..=tpos] {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for r in &blk.records {
            let abs = base + u64::from(r.beat_in_block);
            if abs <= kf_beat || abs > target_beat {
                continue;
            }
            let defer = abs == target_beat
                && tick.sub() > 0
                && !r.is_keyframe()
                && r.ops.iter().any(|o| matches!(o, BeatOp::SubBeat(sbs) if !sbs.is_empty()));
            cur_state.apply_record(r, defer)?;
            if abs == target_beat {
                target_rec_opt = Some(r);
                deferred_subbeats = defer;
            }
        }
    }
    if deferred_subbeats {
        if let Some(tr) = target_rec_opt {
            cur_state.apply_subticks(tr, tick.sub())?;
        }
    }
    Ok(cur_state.encode_keyframe())
}
