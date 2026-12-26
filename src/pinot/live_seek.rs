//! Zero-clone live `CTRL_SEEK` reconstructing any `(beat, sub_tick)` directly
//! from a borrowed `PinotRecorder` without calling `finish()` (Res #3, G18).

use super::block::{flags, BeatOp, BeatRecord, KeyframeHeader};
use super::glyphs::GlyphTable;
use super::layers::SpatialState;
use super::logical::{LineRecord, LogicalArena};
use super::recorder::PinotRecorder;
use super::rle::{apply_spatial_xor, encode_spatial_keyframe, read_full_with_glyphs};
use super::undo::{UndoArena, UndoEntry};
use super::{Tick, BLOCK_BEATS};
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
    initial_thalt: u32,
    active_thalt: u32,
    thalt_slots: &'a [Vec<LineRecord>],
    alt_overlays: HashMap<u32, HashMap<usize, LineRecord>>,
    thalt_heads: HashMap<u32, usize>,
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
        self.overlay.get(&id).or_else(|| {
            if self.active_thalt == self.initial_thalt {
                self.logical.lines.get(id)
            } else {
                self.thalt_slots.get(self.active_thalt as usize).and_then(|v| v.get(id))
            }
        })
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
        let mut head = self.logical.lines.len();
        for (_, entry) in self.undo.iter_from(min_off)?.into_iter().rev() {
            match entry {
                UndoEntry::LogicalPatch {
                    target_line_id,
                    old_line,
                    ..
                } => {
                    self.overlay.insert(target_line_id as usize, old_line);
                }
                UndoEntry::LogicalTruncate { old_head, new_head } => {
                    head = head.max(old_head as usize);
                    for id in new_head..old_head {
                        self.set_truncated(id as usize, false);
                    }
                }
                UndoEntry::LogicalSplice {
                    target_line_id,
                    prefix,
                    old_bytes,
                    new_len,
                } => {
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
                UndoEntry::LogicalReflow(inv) => {
                    let start = inv.start_line as usize;
                    let old_c = inv.old_lines as usize;
                    let new_c = inv.new_lines as usize;
                    let old_slice: Vec<_> = (start..start + old_c)
                        .map(|id| self.line(id).cloned().unwrap_or_default())
                        .collect();
                    let replaced = inv.apply(&old_slice, false)?;
                    if new_c == old_c {
                        for (i, l) in replaced.into_iter().enumerate() {
                            self.overlay.insert(start + i, l);
                        }
                    } else {
                        let tail: Vec<_> = (start + old_c..head)
                            .map(|id| self.line(id).cloned().unwrap_or_default())
                            .collect();
                        for (i, l) in replaced.into_iter().enumerate() {
                            self.overlay.insert(start + i, l);
                        }
                        for (i, l) in tail.into_iter().enumerate() {
                            self.overlay.insert(start + new_c + i, l);
                        }
                        let next_head = start + new_c + head.saturating_sub(start + old_c);
                        for id in next_head..head {
                            self.overlay.remove(&id);
                        }
                        head = next_head;
                    }
                }
                UndoEntry::ThaltSwitch { delta } => {
                    let prev = self.active_thalt;
                    let next = prev ^ delta;
                    self.alt_overlays.insert(prev, std::mem::take(&mut self.overlay));
                    self.thalt_heads.insert(prev, head);
                    self.active_thalt = next;
                    self.overlay = self.alt_overlays.remove(&next).unwrap_or_default();
                    head = self.thalt_heads.get(&next).copied().unwrap_or_else(|| {
                        if next == self.initial_thalt {
                            self.logical.lines.len()
                        } else {
                            self.thalt_slots.get(next as usize).map_or(0, Vec::len)
                        }
                    });
                }
                UndoEntry::SpatialResize { .. } => {}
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
        let kf = BeatRecord {
            beat_in_block: 0,
            cursor: self.spatial.cursor,
            flags: flags::KEYFRAME,
            mouse_mode: Some(self.mouse_mode),
            keyframe: Some(KeyframeHeader {
                kf_major: self.glyphs.kf_major,
                kf_minor: 0,
                logical_line_head: self.logical_head,
                logical_tail_bytes: self.logical_tail_bytes,
                undo_arena_offset: 0,
                active_thalt: self.active_thalt,
                term_rows: self.spatial.term_rows,
                term_cols: self.spatial.term_cols,
                spatial_h: self.spatial.h_spatial,
                spatial_flags: self.spatial.flags,
                mouse_mode: self.mouse_mode,
                spatial_snapshot: encode_spatial_keyframe(&self.spatial.grid),
            }),
            differential: None,
            glyphs: Some(self.glyphs.snapshot()),
            glyph_adds: Vec::new(),
            ops,
        };
        let mut frame_bytes = Vec::new();
        kf.encode(&mut frame_bytes);
        LiveSeekFrame {
            dict_bytes,
            frame_bytes,
        }
    }
}

fn seek_whole_beat<'a>(rec: &'a PinotRecorder, target_beat: u64) -> Result<(LiveCursor<'a>, Option<&'a BeatRecord>)> {
    let mut cur_state = LiveCursor {
        logical: &rec.logical,
        initial_thalt: rec.active_thalt,
        active_thalt: rec.active_thalt,
        thalt_slots: &rec.thalt_slots,
        alt_overlays: HashMap::new(),
        thalt_heads: HashMap::new(),
        undo: &rec.undo,
        overlay: HashMap::new(),
        logical_head: 0,
        logical_tail_bytes: 0,
        spatial: SpatialState::new(rec.initial_rows(), rec.initial_cols()),
        glyphs: GlyphTable::new(),
        mouse_mode: 0,
    };
    let end = rec.full_locations.partition_point(|l| l.0 <= target_beat);
    if end == 0 {
        return Ok((cur_state, None));
    }
    let kf_ord = end - 1;
    let (_, kf_pos, kf_i) = rec.full_locations[kf_ord];
    let sealed = rec.sealed_blocks();
    let current = rec.current_block();
    let block = |i: usize| sealed.get(i).unwrap_or(current);
    let kf_rec = &block(kf_pos).records[kf_i];
    let starts_before = |b: &super::block::PinotBlock| {
        b.records.first().is_some_and(|r| {
            u64::from(b.block_index) * u64::from(BLOCK_BEATS) + u64::from(r.beat_in_block) <= target_beat
        })
    };
    let pos = if starts_before(current) {
        sealed.len()
    } else {
        sealed
            .partition_point(starts_before)
            .checked_sub(1)
            .ok_or(Error::Corrupt)?
    };
    let last = block(pos);
    let base = u64::from(last.block_index) * u64::from(BLOCK_BEATS);
    let slot = last
        .records
        .partition_point(|r| base + u64::from(r.beat_in_block) <= target_beat);
    let target = &last.records[slot - 1];
    let k = kf_rec.keyframe.as_ref().ok_or(Error::Corrupt)?;
    cur_state
        .spatial
        .resize_spatial(k.term_cols, k.spatial_h, k.term_rows, k.spatial_flags);
    cur_state.spatial.cursor = target.cursor;
    cur_state.mouse_mode = k.mouse_mode;
    cur_state.logical_head = k.logical_line_head;
    cur_state.logical_tail_bytes = k.logical_tail_bytes;
    cur_state.unwind_undo(
        target
            .differential
            .as_ref()
            .map_or(k.undo_arena_offset, |d| d.undo_arena_offset),
    )?;
    if let Some(snap) = &kf_rec.glyphs {
        cur_state.glyphs.restore_snapshot(snap);
        apply_spatial_xor(&mut cur_state.spatial.grid, &k.spatial_snapshot)?;
    } else {
        cur_state.glyphs.clear_for_keyframe();
        read_full_with_glyphs(&mut cur_state.spatial.grid, &k.spatial_snapshot, &mut cur_state.glyphs)?;
        if let Some(list) = rec.kf_newcomers.get(kf_ord) {
            cur_state.glyphs.append_newcomers(list);
        }
    }
    if let Some(d) = &target.differential {
        // Resolve complete fixed-slot glyph table for the landing span before
        // skipping over any direct differential anchor.
        let mut loaded_future = false;
        if let Some(&(_, nb, ni)) = rec.full_locations.get(kf_ord + 1) {
            if let Some(snap) = &block(nb).records[ni].glyphs {
                cur_state.glyphs.restore_snapshot(snap);
                cur_state.glyphs.kf_major = k.kf_major;
                cur_state.glyphs.epoch = k.kf_major;
                loaded_future = true;
            }
        }
        if !loaded_future {
            for b in kf_pos..=pos {
                let lo = if b == kf_pos { kf_i + 1 } else { 0 };
                let hi = if b == pos { slot } else { block(b).records.len() };
                for r in block(b).records.get(lo..hi).unwrap_or(&[]) {
                    if let Some(snap) = &r.glyphs {
                        cur_state.glyphs.restore_snapshot(snap);
                    } else if !r.glyph_adds.is_empty() {
                        for (id, text) in &r.glyph_adds {
                            cur_state.glyphs.apply_additions(*id, std::slice::from_ref(text));
                        }
                    }
                }
            }
        }
        // Jump to latest direct differential anchor in `(kf ..= target]`, then
        // replay only the remaining compact `LIVE_STEP` transport transitions.
        let mut anchor: Option<(usize, usize)> = None;
        for b in (kf_pos..=pos).rev() {
            let lo = if b == kf_pos { kf_i + 1 } else { 0 };
            let hi = if b == pos { slot } else { block(b).records.len() };
            if lo >= hi {
                continue;
            }
            if let Some(rel) = block(b).records[lo..hi]
                .iter()
                .rposition(|r| !r.is_keyframe() && (r.flags & flags::LIVE_STEP) == 0)
            {
                anchor = Some((b, lo + rel));
                break;
            }
        }
        let mut step_from = (kf_pos, kf_i + 1);
        if let Some((ap, ai)) = anchor {
            if let Some(ad) = &block(ap).records[ai].differential {
                if !ad.diff_from_kf.is_empty() && cur_state.spatial.h_spatial > 0 {
                    super::rotation::apply(&mut cur_state.spatial.grid, &ad.diff_from_kf, false)?;
                }
            }
            step_from = (ap, ai + 1);
        }
        for b in step_from.0..=pos {
            let lo = if b == step_from.0 { step_from.1 } else { 0 };
            let hi = if b == pos { slot } else { block(b).records.len() };
            for r in block(b).records.get(lo..hi).unwrap_or(&[]) {
                for op in &r.ops {
                    match op {
                        BeatOp::SpatialXor(p) => {
                            apply_spatial_xor(&mut cur_state.spatial.grid, p)?;
                        }
                        BeatOp::SpatialRotate { top, bot, k, xor_payload } => {
                            cur_state.spatial.grid.rotate_rows(*top, *bot, i32::from(*k));
                            if !xor_payload.is_empty() {
                                apply_spatial_xor(&mut cur_state.spatial.grid, xor_payload)?;
                            }
                        }
                        BeatOp::SpatialResize { new_w, new_h_spatial, new_term_rows, flags, kf_planes, .. } => {
                            cur_state.spatial.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                            if !kf_planes.is_empty() {
                                apply_spatial_xor(&mut cur_state.spatial.grid, kf_planes)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        cur_state.spatial.cursor = target.cursor;
        cur_state.mouse_mode = target.mouse_mode.unwrap_or(0);
        cur_state.logical_head = d.logical_line_head;
        cur_state.logical_tail_bytes = d.logical_tail_bytes;
    }
    Ok((
        cur_state,
        (base + u64::from(target.beat_in_block) == target_beat).then_some(target),
    ))
}

/// Sub-zero asks for a whole picture on the wire. A positive fraction
/// restores that same picture and undoes later transitions in reverse order.
pub fn seek_recorder_tick(rec: &PinotRecorder, tick: Tick) -> Result<LiveSeekFrame> {
    let (mut st, target) = seek_whole_beat(rec, tick.beat())?;
    if let Some(frame) = target.filter(|_| tick.sub() != 0) {
        let sub_ns = if tick.sub() == 15 {
            super::BEAT_NS
        } else {
            (u64::from(tick.sub()) * super::BEAT_NS) / 16
        };
        let n = super::subbeat::reverse(&mut st.spatial, frame, &rec.undo, Some(sub_ns), None)?;
        if n>0 {
            st.logical_head=st.logical_head.saturating_sub(n);
            st.logical_tail_bytes=st.logical_head.checked_sub(1).and_then(|id|st.line(id as usize)).map_or(0,|l|l.text.len() as u32);
        }
    }
    Ok(st.encode_keyframe())
}
