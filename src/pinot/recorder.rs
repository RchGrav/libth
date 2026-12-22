//! Quad-Stream 16fps Split-Plane recorder:
//! - Stream 1: `LOGICAL_ARENA` (unwrapped lines, intra-beat CR coalescing, `0 B` spatial)
//! - Stream 2: `SPATIAL_ARENA` (`0x10 SPATIAL_RESIZE`, `0x11 SPATIAL_XOR`, 90% promotion)
//! - CoW `UNDO_ARENA` snapshots for `O(1)` reverse stepping.

use super::block::{flags, AnchorMeta, BeatOp, BeatRecord, KeyframeHeader, PinotBlock, SubBeatEntry};
use super::glyphs::GlyphTable;
use super::layers::SpatialState;
use super::mouse::MouseCoalescer;
use super::rle::{detect_spatial_rotate, encode_spatial_keyframe, encode_spatial_xor, encode_cell_xor};
use super::undo::{UndoArena, UndoEntry};
use super::logical::{LineRecord, LogicalArena, StyleSpan};
use super::{Codec, ANCHOR_INTERVAL, ANCHOR_PROMOTE_DEN, ANCHOR_PROMOTE_NUM, BLOCK_BEATS};
use std::collections::BTreeMap;

/// Pure-Rust stateful 16fps Quad-Stream Pinot recorder.
pub struct PinotRecorder {
    pub logical: LogicalArena,
    pub undo: UndoArena,
    pub spatial_prev: SpatialState,
    pub spatial_curr: SpatialState,
    pub spatial_sub_prev: SpatialState,
    pub spatial_kf: SpatialState,
    pub glyphs: GlyphTable,
    pub mouse: MouseCoalescer,
    pub mouse_mode: u8,
    pub beat: u64,
    pub changed_cells: Option<(usize, usize)>, // half-open, in spatial cell offsets
    committed_logical_len: u64,
    committed_tail_bytes: u32,
    committed_tail_hard_nl: bool,
    pending_patches: BTreeMap<u64, LineRecord>,
    pending_truncate_old: Option<u64>,
    pending_spatial_resize: Option<UndoEntry>,
    pending_picture_ops: Vec<BeatOp>,
    pending_subbeats: Vec<SubBeatEntry>,
    pending_resize_barrier: bool,
    pending_alt_barrier: bool,
    last_mouse_mode: u8,
    pub(super) logical_gen: u64,
    pub(super) undo_gen: u64,
    pub(super) initial_rows: u16,
    pub(super) initial_cols: u16,
    pub(super) codec: Codec,
    pub(super) blocks: Vec<PinotBlock>,
    pub(super) cur_block: PinotBlock,
    committed_any: bool,
    subbeats_used: bool,
    cum_anchor_diff_bytes: usize,
    anchor_due: bool,
    pub(super) since_checkpoint: u8,
    pub(super) fallback: Option<(usize, AnchorMeta)>,
}

impl PinotRecorder {
    pub fn new(rows: u16, cols: u16, codec: Codec) -> Self {
        let initial = SpatialState::new(rows, cols);
        Self {
            logical: LogicalArena::default(), undo: UndoArena::new(),
            spatial_prev: initial.clone(), spatial_curr: initial.clone(),
            spatial_sub_prev: initial.clone(), spatial_kf: initial,
            glyphs: GlyphTable::new(), mouse: MouseCoalescer::default(),
            mouse_mode: 0, beat: 0, changed_cells: None,
            committed_logical_len: 0, committed_tail_bytes: 0, committed_tail_hard_nl: true,
            pending_patches: BTreeMap::new(), pending_truncate_old: None,
            pending_spatial_resize: None, pending_picture_ops: Vec::new(), pending_subbeats: Vec::new(),
            pending_resize_barrier: false, pending_alt_barrier: false,
            last_mouse_mode: 0, logical_gen: 0, undo_gen: 0, initial_rows: rows, initial_cols: cols, codec,
            blocks: Vec::new(), cur_block: PinotBlock::new(0, cols, 0, 0), committed_any: false, anchor_due: false, since_checkpoint: 0, fallback: None, subbeats_used: false, cum_anchor_diff_bytes: 0,
        }
    }

    pub fn set_inherited_rows(&mut self, inherited: u16) {
        self.logical.inherited_rows = inherited;
    }

    pub fn mark_dirty_rows(&mut self, r0: u16, r1: u16) {
        let cols = usize::from(self.spatial_curr.grid.cols);
        self.mark_cells(usize::from(r0.min(r1)) * cols, (usize::from(r0.max(r1)) + 1) * cols);
    }

    pub(super) fn mark_cells(&mut self, lo: usize, hi: usize) {
        self.changed_cells = Some(self.changed_cells.map_or((lo, hi), |(a,b)| (a.min(lo), b.max(hi))));
    }

    /// Append a new unwrapped `LineRecord` to `LOGICAL_ARENA`.
    pub fn logical_append(&mut self, line: LineRecord) -> u64 {
        self.logical_gen = self.logical_gen.wrapping_add(1);
        self.logical.append(line)
    }

    /// Save the pre-beat snapshot of committed `line_id` once so intra-beat `\r`
    /// overwrites coalesce into a single `0x03 LOGICAL_PATCH` (or 0 B if unchanged).
    pub fn snapshot_for_patch(&mut self, line_id: u64) {
        if line_id < self.committed_logical_len && !self.pending_patches.contains_key(&line_id) {
            if let Some(orig) = self.logical.lines.get(line_id as usize) {
                self.pending_patches.insert(line_id, orig.clone());
            }
        }
    }

    /// Replace `line_id` with `new_line`, coalescing multiple intra-beat writes.
    pub fn logical_patch(&mut self, line_id: u64, new_line: LineRecord) {
        self.snapshot_for_patch(line_id);
        if let Some(slot) = self.logical.lines.get_mut(line_id as usize) {
            let (ver, prev_u) = (slot.version, slot.prev_undo_off);
            *slot = new_line;
            slot.version = ver;
            slot.prev_undo_off = prev_u;
            self.logical_gen = self.logical_gen.wrapping_add(1);
        }
    }

    /// Append text/style onto the open tail line (starting a new line if empty or sealed).
    pub fn logical_append_tail(&mut self, text: &str, style: StyleSpan, hard_newline: bool) {
        if self.logical.lines.is_empty() || self.logical.lines.last().is_some_and(|l| l.hard_newline) {
            let mut l = LineRecord::plain("", false);
            l.push_styled(text, style);
            l.hard_newline = hard_newline;
            self.logical.append(l);
            self.logical_gen = self.logical_gen.wrapping_add(1);
            return;
        }
        if let Some(tail) = self.logical.lines.last_mut() {
            tail.push_styled(text, style);
            if hard_newline { tail.hard_newline = true; }
            self.logical_gen = self.logical_gen.wrapping_add(1);
        }
    }

    /// Truncate logical lines starting at `new_count` (marking them `truncated = true`).
    pub fn logical_truncate(&mut self, new_count: u64) {
        if new_count < self.committed_logical_len && self.pending_truncate_old.is_none() { self.pending_truncate_old = Some(self.committed_logical_len); }
        self.logical.truncate_from(new_count);
        self.logical_gen = self.logical_gen.wrapping_add(1);
    }

    /// Resize or mode-switch `SPATIAL_ARENA`, saving pre-beat snapshot once for `O(1)` reverse.
    pub fn resize_spatial(&mut self, new_w: u16, new_h_spatial: u16, new_term_rows: u16, new_flags: u8, is_alt: bool) {
        let clamped_h = new_h_spatial.min(new_term_rows);
        if self.spatial_curr.term_cols == new_w && self.spatial_curr.h_spatial == clamped_h && self.spatial_curr.term_rows == new_term_rows && self.spatial_curr.flags == new_flags { return; }
        if !self.pending_subbeats.is_empty() {
            if self.pending_spatial_resize.is_some() {
                let g = &self.spatial_curr;
                self.pending_picture_ops.push(BeatOp::SpatialResize {
                    new_w: g.term_cols, new_h_spatial: g.h_spatial,
                    new_term_rows: g.term_rows, flags: g.flags,
                    prev_spatial_undo_off: 0, kf_planes: Vec::new(),
                });
            }
            self.pending_picture_ops.push(BeatOp::SubBeat(std::mem::take(&mut self.pending_subbeats)));
        }
        if self.pending_spatial_resize.is_none() && (self.committed_any || !self.pending_picture_ops.is_empty()) {
            let (base, old_planes) = if self.committed_any {
                (&self.spatial_prev, encode_spatial_keyframe(&self.spatial_prev.grid))
            } else {
                (&self.spatial_curr, Vec::new())
            };
            self.pending_spatial_resize = Some(UndoEntry::SpatialResize {
                old_w: base.term_cols, old_h_spatial: base.h_spatial,
                old_term_rows: base.term_rows, old_flags: base.flags, old_planes,
            });
        }
        let term_resized = self.spatial_curr.term_cols != new_w || self.spatial_curr.term_rows != new_term_rows;
        self.spatial_sub_prev.resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        self.spatial_curr.resize_spatial(new_w, clamped_h, new_term_rows, new_flags);
        if is_alt {
            self.pending_alt_barrier = true;
        } else if term_resized {
            self.pending_resize_barrier = true;
        }
        self.changed_cells = Some((0, self.spatial_curr.grid.cells()));
    }

    pub fn pending_subbeat_count(&self) -> usize { self.pending_subbeats.len() }

    pub fn capture_subbeat(&mut self, subtick: u8) -> Option<SubBeatEntry> {
        if self.spatial_curr.h_spatial == 0 {
            return None;
        }
        if !self.subbeats_used {
            self.spatial_sub_prev.copy_from(&self.spatial_prev);
            self.subbeats_used = true;
        }
        let range = self.changed_cells;
        let payload = encode_cell_xor(&self.spatial_sub_prev.grid, &self.spatial_curr.grid, range);
        if payload.is_empty() {
            return None;
        }
        self.spatial_sub_prev.copy_from(&self.spatial_curr);
        let entry = SubBeatEntry { subtick: subtick & 63, payload };
        self.pending_subbeats.push(entry.clone());
        Some(entry)
    }

    /// Current logical tail byte length (0 if empty).
    pub fn current_tail_bytes(&self) -> u32 {
        self.logical.lines.last().map_or(0, |l| l.text.len() as u32)
    }

    /// Commit beat `beat`, emitting `None` (0 bytes!) for silent / blink-only beats.
    pub fn commit_beat(&mut self, beat: u64) -> Option<BeatRecord> {
        let block_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in_block = (beat % u64::from(BLOCK_BEATS)) as u16;

        let mut ops: Vec<BeatOp> = Vec::new();
        let cur_len = self.logical.lines.len() as u64;

        // 1. Collect coalesced logical patches (skipping A -> 0 -> A no-op rewrites).
        let patches = std::mem::take(&mut self.pending_patches);
        for (line_id, orig) in patches {
            let Some(curr) = self.logical.lines.get_mut(line_id as usize) else { continue };
            let is_prev_open_tail = line_id + 1 == self.committed_logical_len && !self.committed_tail_hard_nl;
            if curr.text == orig.text && curr.spans == orig.spans && curr.hard_newline == orig.hard_newline {
                continue;
            }
            // Append-only growth on previously open tail line emits compact 0x02 LOGICAL_EXTEND.
            if is_prev_open_tail
                && curr.text.starts_with(&orig.text)
                && curr.spans.len() >= orig.spans.len()
                && curr.spans[..orig.spans.len()] == orig.spans[..]
            {
                let base = orig.text.len() as u32;
                let utf8 = curr.text[orig.text.len()..].to_owned();
                let spans: Vec<StyleSpan> = curr.spans[orig.spans.len()..]
                    .iter()
                    .map(|sp| StyleSpan { offset: sp.offset.saturating_sub(base), ..*sp })
                    .collect();
                ops.push(BeatOp::LogicalExtend { utf8, spans, hard_newline: curr.hard_newline });
                continue;
            }
            if orig.spans == curr.spans && orig.hard_newline == curr.hard_newline {
                let next_uo = self.undo.byte_len() + 1;
                if let Some((p, old_mid, new_mid)) = super::logical::compact_splice(line_id, next_uo, &orig, curr) {
                    let (old_bytes, new_bytes) = (old_mid.to_owned(), new_mid.to_owned());
                    let undo_off = self.undo.push(&UndoEntry::LogicalSplice {
                        target_line_id: line_id,
                        prefix: p as u32,
                        old_bytes: old_bytes.clone(),
                        new_len: new_bytes.len() as u32,
                    });
                    self.undo_gen = self.undo_gen.wrapping_add(1);
                    curr.version = curr.version.saturating_add(1);
                    curr.prev_undo_off = undo_off;
                    ops.push(BeatOp::LogicalSplice {
                        target_line_id: line_id,
                        undo_off,
                        prefix: p as u32,
                        old_bytes,
                        new_bytes,
                    });
                    continue;
                }
            }
            let prev_undo = self.undo.push(&UndoEntry::LogicalPatch { target_line_id: line_id, old_version: orig.version, prev_undo_off: orig.prev_undo_off, old_line: orig });
            self.undo_gen = self.undo_gen.wrapping_add(1);
            curr.version = curr.version.saturating_add(1);
            curr.prev_undo_off = prev_undo;
            ops.push(BeatOp::LogicalPatch {
                target_line_id: line_id,
                prev_undo_off: prev_undo,
                version: curr.version,
                line: curr.clone(),
            });
        }

        // 2. Append-only growth on committed open tail line (if not already in patches).
        if !self.committed_tail_hard_nl && self.committed_logical_len > 0 && cur_len >= self.committed_logical_len {
            let tid = (self.committed_logical_len - 1) as usize;
            let tail = &self.logical.lines[tid];
            let already_handled = ops.iter().any(|o| match o {
                BeatOp::LogicalExtend { .. } => true,
                BeatOp::LogicalPatch { target_line_id, .. }
                | BeatOp::LogicalSplice { target_line_id, .. } => *target_line_id == tid as u64,
                _ => false,
            });
            if !already_handled && (tail.text.len() as u32 > self.committed_tail_bytes || tail.hard_newline) {
                let base = self.committed_tail_bytes;
                let utf8 = tail.text[base as usize..].to_owned();
                let spans: Vec<StyleSpan> = tail.spans.iter()
                    .filter(|s| s.offset >= base)
                    .map(|s| StyleSpan { offset: s.offset - base, ..*s })
                    .collect();
                ops.push(BeatOp::LogicalExtend { utf8, spans, hard_newline: tail.hard_newline });
            }
        }

        // 3. Newly appended lines (`committed_logical_len .. cur_len`).
        if cur_len > self.committed_logical_len {
            let start = self.committed_logical_len as usize;
            let appended = self.logical.lines[start..].to_vec();
            ops.push(BeatOp::LogicalAppend(appended));
        }

        // 4. Truncation marker (if any).
        if let Some(old_count) = self.pending_truncate_old.take() {
            let new_count = self.logical.lines.iter().take_while(|l| !l.truncated).count() as u64;
            if new_count < old_count {
                let undo_off = self.undo.push(&UndoEntry::LogicalTruncate { old_head: old_count, new_head: new_count });
                self.undo_gen = self.undo_gen.wrapping_add(1);
                ops.push(BeatOp::LogicalTruncate { old_count, new_count, undo_off });
            }
        }

        let force_kf = !self.committed_any || self.pending_resize_barrier || self.pending_alt_barrier;
        let is_anchor_beat = self.anchor_due || self.since_checkpoint >= 15
            || (beat > 0 && beat.is_multiple_of(u64::from(ANCHOR_INTERVAL)));
        let pending_resize = self.pending_spatial_resize.take();
        let spatial_changed = pending_resize.is_some();
        let range = if force_kf || is_anchor_beat || spatial_changed {
            None
        } else {
            self.changed_cells
        };

        let spatial_delta = if force_kf || self.spatial_curr.h_spatial == 0 {
            Vec::new()
        } else if spatial_changed {
            encode_spatial_keyframe(&self.spatial_curr.grid)
        } else {
            encode_cell_xor(&self.spatial_prev.grid, &self.spatial_curr.grid, range)
        };

        let force_kf = force_kf || (!spatial_changed && self.pending_subbeats.is_empty()
            && ops.is_empty() && super::rle::prefer_snapshot(&self.spatial_curr.grid, spatial_delta.len()));
        let cursor_moved = !self.spatial_curr.cursor.same_position(self.spatial_prev.cursor);
        let mouse_events = self.mouse.take();
        let picture_ops = std::mem::take(&mut self.pending_picture_ops);
        let subbeats = std::mem::take(&mut self.pending_subbeats);
        let mouse_mode_changed = self.mouse_mode != self.last_mouse_mode;

        if !self.pending_resize_barrier && !self.pending_alt_barrier && picture_ops.is_empty() && subbeats.is_empty()
            && ops.is_empty() && !spatial_changed && spatial_delta.is_empty()
            && !cursor_moved && mouse_events.is_empty() && !mouse_mode_changed
            && !(is_anchor_beat && self.glyphs.has_evictable_above_senior(std::slice::from_ref(&self.spatial_curr.grid)))
            && (self.committed_any || self.spatial_curr.h_spatial == 0 || self.spatial_curr.grid.layers.iter().all(|l| l.planes.is_empty()))
        {
            self.anchor_due = is_anchor_beat;
            self.changed_cells = None;
            return None;
        }

        let mut rec_flags = 0u8;
        if self.pending_resize_barrier { rec_flags |= flags::IS_RESIZE_BARRIER; }
        if self.pending_alt_barrier { rec_flags |= flags::IS_ALT_BARRIER; }

        let resize_undo_off = pending_resize.as_ref().map(|e| { self.undo_gen = self.undo_gen.wrapping_add(1); self.undo.push(e) });
        let undo_watermark = self.undo.byte_len() + 1;
        let tail_bytes = self.current_tail_bytes();
        let mut keyframe = None;
        let mut anchor = None;
        let mut glyphs = None;
        let mut glyph_adds = Vec::new();

        if force_kf {
            rec_flags |= flags::KEYFRAME;
            let snap = self.glyphs.compact_on_keyframe(std::slice::from_mut(&mut self.spatial_curr.grid));
            let kf_planes = encode_spatial_keyframe(&self.spatial_curr.grid);
            self.spatial_kf.copy_from(&self.spatial_curr);
            self.cum_anchor_diff_bytes = 0;
            keyframe = Some(KeyframeHeader {
                logical_line_head: cur_len,
                logical_tail_bytes: tail_bytes,
                undo_arena_offset: undo_watermark,
                term_rows: self.spatial_curr.term_rows,
                term_cols: self.spatial_curr.term_cols,
                spatial_h: self.spatial_curr.h_spatial,
                spatial_flags: self.spatial_curr.flags,
                mouse_mode: self.mouse_mode,
                spatial_snapshot: kf_planes,
            });
            glyphs = Some(snap);
        } else if is_anchor_beat {
            let diff_ka = if self.spatial_curr.h_spatial == self.spatial_kf.h_spatial
                && self.spatial_curr.term_cols == self.spatial_kf.term_cols
                && self.spatial_curr.flags == self.spatial_kf.flags
            {
                encode_spatial_xor(&self.spatial_kf.grid, &self.spatial_curr.grid, None)
            } else {
                encode_spatial_keyframe(&self.spatial_curr.grid)
            };
            let full_a = encode_spatial_keyframe(&self.spatial_curr.grid);
            let amortized = full_a.len() >= 512
                && diff_ka.len().saturating_mul(4) >= full_a.len()
                && self.cum_anchor_diff_bytes.saturating_add(diff_ka.len()) >= full_a.len().saturating_mul(2);
            let promote = (!full_a.is_empty()
                && diff_ka.len().saturating_mul(ANCHOR_PROMOTE_DEN)
                    >= full_a.len().saturating_mul(ANCHOR_PROMOTE_NUM))
                || amortized
                || self.spatial_curr.h_spatial != self.spatial_kf.h_spatial
                || self.spatial_curr.flags != self.spatial_kf.flags
                || self.glyphs.has_evictable_above_senior(std::slice::from_ref(&self.spatial_curr.grid));
            if promote {
                rec_flags |= flags::KEYFRAME;
                let snap = self.glyphs.compact_on_keyframe(std::slice::from_mut(&mut self.spatial_curr.grid));
                let kf_planes = encode_spatial_keyframe(&self.spatial_curr.grid);
                self.spatial_kf.copy_from(&self.spatial_curr);
            self.cum_anchor_diff_bytes = 0;
                keyframe = Some(KeyframeHeader {
                    logical_line_head: cur_len,
                    logical_tail_bytes: tail_bytes,
                    undo_arena_offset: undo_watermark,
                    term_rows: self.spatial_curr.term_rows,
                    term_cols: self.spatial_curr.term_cols,
                    spatial_h: self.spatial_curr.h_spatial,
                    spatial_flags: self.spatial_curr.flags,
                    mouse_mode: self.mouse_mode,
                    spatial_snapshot: kf_planes,
                });
                glyphs = Some(snap);
            } else {
                rec_flags |= flags::ANCHOR;
                self.cum_anchor_diff_bytes = self.cum_anchor_diff_bytes.saturating_add(diff_ka.len());
                anchor = Some(AnchorMeta {
                    logical_line_head: cur_len,
                    logical_tail_bytes: tail_bytes,
                    undo_arena_offset: undo_watermark,
                    spatial_w: self.spatial_curr.term_cols,
                    spatial_h: self.spatial_curr.h_spatial,
                    spatial_flags: self.spatial_curr.flags,
                    diff_from_kf: diff_ka,
                    anchor_prev_spatial: spatial_delta.clone(),
                });
                glyph_adds = self.glyphs.take_additions();
            }
        } else {
            glyph_adds = self.glyphs.take_additions();
        }

        let is_kf = keyframe.is_some();
        if block_idx != self.cur_block.block_index { self.rotate_block(block_idx); }
        self.checkpoint_gap(is_kf, anchor.as_ref(), (cur_len, tail_bytes, undo_watermark, beat), &spatial_delta);
        let mut picture_ops = picture_ops;
        if let Some(undo_off) = resize_undo_off {
            for mut op in picture_ops.drain(..) {
                if let BeatOp::SpatialResize { prev_spatial_undo_off, .. } = &mut op {
                    *prev_spatial_undo_off = undo_off;
                }
                ops.push(op);
            }
            ops.push(BeatOp::SpatialResize {
                new_w: self.spatial_curr.term_cols, new_h_spatial: self.spatial_curr.h_spatial,
                new_term_rows: self.spatial_curr.term_rows, flags: self.spatial_curr.flags,
                prev_spatial_undo_off: undo_off, kf_planes: if is_kf { Vec::new() } else { spatial_delta },
            });
        } else if !spatial_delta.is_empty() && !is_kf && anchor.is_none() {
            if let Some((top, bot, k, xor_payload)) = detect_spatial_rotate(&self.spatial_prev.grid, &self.spatial_curr.grid, spatial_delta.len()) {
                ops.push(BeatOp::SpatialRotate { top, bot, k, xor_payload });
            } else {
                ops.push(BeatOp::SpatialXor(spatial_delta));
            }
        }
        if is_kf {
            ops.push(BeatOp::Cursor(self.spatial_curr.cursor));
        }
        ops.extend(picture_ops);
        if !subbeats.is_empty() {
            ops.push(BeatOp::SubBeat(subbeats));
        }
        if !mouse_events.is_empty() {
            ops.push(BeatOp::Mouse(mouse_events));
        }

        let rec = BeatRecord {
            beat_in_block,
            cursor_delta: if is_kf { 0 } else {
                self.spatial_prev.cursor.packed() ^ self.spatial_curr.cursor.packed()
            },
            flags: rec_flags,
            mouse_mode: (force_kf || mouse_mode_changed).then_some(self.mouse_mode),
            keyframe,
            anchor,
            glyphs,
            glyph_adds,
            ops,
        };

        self.anchor_due = false;
        self.cur_block.push(rec.archived_copy());
        self.spatial_prev.copy_from(&self.spatial_curr);
        if self.subbeats_used { self.spatial_sub_prev.copy_from(&self.spatial_curr); }
        self.committed_logical_len = cur_len;
        self.committed_tail_bytes = tail_bytes;
        self.committed_tail_hard_nl = self.logical.lines.last().is_none_or(|l| l.hard_newline);
        self.changed_cells = None;
        self.pending_resize_barrier = false;
        self.pending_alt_barrier = false;
        self.last_mouse_mode = self.mouse_mode;
        self.committed_any = true;
        self.beat = beat;
        Some(rec)
    }

}
