//! Checkpoint seek (`replay_seek`) for `PinotPlayer`:
//! 1. Load the preceding Full Keyframe (populating `0xF5` inline glyphs + newcomers).
//! 2. Jump directly to the latest intermediate Direct Differential Anchor (`!LIVE_STEP`), if any.
//! 3. Replay only the remaining compact `LIVE_STEP` transport transitions up to `target`.

use super::block::{flags, BeatOp, PinotBlock};
use super::player::PinotPlayer;
use super::Tick;
use crate::{Error, Result};

impl PinotPlayer {
    pub(super) fn replay_seek(
        &mut self,
        blocks: &[PinotBlock],
        (bp, bit): (usize, u16),
        (tp, tbit): (usize, u16),
        target: u64,
    ) -> Result<()> {
        let full = blocks[bp].get_beat(bit).ok_or(Error::Corrupt)?;
        let rec = blocks[tp].get_beat(tbit).ok_or(Error::Corrupt)?;
        let offset = if let Some(d) = &rec.differential {
            d.undo_arena_offset
        } else {
            rec.keyframe.as_ref().ok_or(Error::Corrupt)?.undo_arena_offset
        };
        self.unwind_logical_to_undo(offset)?;
        let kf_ord = self.kf_ordinals.get(&(bp, bit)).copied();
        self.apply_picture_with_ord(full, kf_ord)?;
        self.last_seek_ops = 1;
        self.last_seek_blocks = 1 + usize::from(tp != bp);

        let Some(d) = &rec.differential else {
            self.pos = Tick::from_beat(target);
            return Ok(());
        };

        let (sp_tp, sp_tbit) = self
            .held
            .get(&(tp, tbit))
            .copied()
            .filter(|&h| h >= (bp, bit))
            .unwrap_or((tp, tbit));
        let full_is_spare = full.is_spare_keyframe();
        if (sp_tp, sp_tbit) != (bp, bit) {
            let mut anchor: Option<(usize, usize)> = None;
            let kf_idx = blocks[bp]
                .records
                .iter()
                .position(|r| r.beat_in_block == bit)
                .ok_or(Error::Corrupt)?;
            let t_idx = blocks[sp_tp]
                .records
                .iter()
                .position(|r| r.beat_in_block == sp_tbit)
                .ok_or(Error::Corrupt)?;
            let mut start_pos = (bp, kf_idx + 1);

            if !full_is_spare {
                for b in (bp..=sp_tp).rev() {
                    let lo = if b == bp { kf_idx + 1 } else { 0 };
                    let hi = if b == sp_tp {
                        t_idx + 1
                    } else {
                        blocks[b].records.len()
                    };
                    if lo >= hi {
                        continue;
                    }
                    if let Some(rel) = blocks[b].records[lo..hi].iter().rposition(|r| {
                        !r.is_keyframe()
                            && (r.flags & flags::LIVE_STEP) == 0
                            && r.differential.as_ref().is_some_and(|ad| {
                                full.keyframe.as_ref().is_some_and(|k| k.kf_major == ad.base_kf_major)
                            })
                    }) {
                        anchor = Some((b, lo + rel));
                        break;
                    }
                }
            }

            let mut fwd_anchor: Option<(usize, usize)> = None;
            let mut fwd_steps = 0usize;
            if anchor.is_none() || (sp_tp, t_idx) != (bp, kf_idx) {
                let mut steps = 0usize;
                'scan_fwd: for (b, blk) in blocks.iter().enumerate().skip(sp_tp) {
                    let lo = if b == sp_tp { t_idx + 1 } else { 0 };
                    for (ri, r) in blk.records.iter().enumerate().skip(lo) {
                        if r.is_barrier() {
                            break 'scan_fwd;
                        }
                        let has_step = r.ops.iter().any(|op| {
                            matches!(
                                op,
                                BeatOp::SpatialXor(_)
                                    | BeatOp::SpatialRotate { .. }
                                    | BeatOp::SpatialResize { .. }
                            )
                        });
                        if !has_step {
                            break 'scan_fwd;
                        }
                        steps += 1;
                        if let Some(kf) = &r.keyframe {
                            // Only a same-epoch Spare Keyframe (`M.m`, `m > 0`) shares `base_kf_major`'s
                            // glyph slot table; Major `(M+1).0` repacks glyph IDs and cannot step backward.
                            if kf.kf_major == d.base_kf_major && kf.kf_minor > 0 {
                                fwd_anchor = Some((b, ri));
                                fwd_steps = steps;
                            }
                            break 'scan_fwd;
                        }
                        if (r.flags & flags::LIVE_STEP) == 0
                            && !full_is_spare
                            && r.differential
                                .as_ref()
                                .is_some_and(|rd| rd.base_kf_major == d.base_kf_major)
                        {
                            fwd_anchor = Some((b, ri));
                            fwd_steps = steps;
                            break 'scan_fwd;
                        }
                        if steps > 64 {
                            break 'scan_fwd;
                        }
                    }
                }
            }

            let mut back_dist = 0usize;
            let start_base = if let Some((ap, ai)) = anchor { (ap, ai) } else { (bp, kf_idx) };
            for (b, blk) in blocks.iter().enumerate().take(sp_tp + 1).skip(start_base.0) {
                let lo = if b == start_base.0 { start_base.1 + 1 } else { 0 };
                let hi = if b == sp_tp { t_idx + 1 } else { blk.records.len() };
                back_dist += hi.saturating_sub(lo);
            }

            let mut used_fwd = false;
            if let Some((fb, fi)) = fwd_anchor.filter(|_| fwd_steps < back_dist) {
                let try_back: Result<()> = (|| {
                    let frec = &blocks[fb].records[fi];
                    if frec.is_keyframe() {
                        let fkf_ord = self.kf_ordinals.get(&(fb, frec.beat_in_block)).copied();
                        self.apply_picture_with_ord(frec, fkf_ord)?;
                        self.load_span_glyphs(blocks, d.base_kf_major, (bp, kf_idx), (fb, fi));
                        self.last_seek_ops += 1;
                    } else if let Some(fd) = &frec.differential {
                        if (fd.spatial_w != 0 && fd.spatial_w != self.spatial.term_cols)
                            || (fd.spatial_h, fd.spatial_flags)
                                != (self.spatial.h_spatial, self.spatial.flags)
                        {
                            return Err(Error::Corrupt);
                        }
                        self.load_span_glyphs(blocks, d.base_kf_major, (bp, kf_idx), (fb, fi));
                        if !fd.diff_from_kf.is_empty() && self.spatial.h_spatial > 0 {
                            super::rotation::apply(&mut self.spatial.grid, &fd.diff_from_kf, false)?;
                        }
                        self.last_seek_ops += 1;
                    }
                    for b in (sp_tp..=fb).rev() {
                        let lo = if b == sp_tp { t_idx + 1 } else { 0 };
                        let hi = if b == fb { fi + 1 } else { blocks[b].records.len() };
                        for r in blocks[b].records[lo..hi].iter().rev() {
                            for op in r.ops.iter().rev() {
                                if matches!(
                                    op,
                                    BeatOp::SpatialXor(_)
                                        | BeatOp::SpatialRotate { .. }
                                        | BeatOp::SpatialResize { .. }
                                ) {
                                    self.apply_op_backward(op)?;
                                }
                            }
                            self.last_seek_ops += 1;
                        }
                    }
                    if (d.spatial_w != 0 && d.spatial_w != self.spatial.term_cols)
                        || (d.spatial_h, d.spatial_flags)
                            != (self.spatial.h_spatial, self.spatial.flags)
                    {
                        return Err(Error::Corrupt);
                    }
                    Ok(())
                })();
                if try_back.is_ok() {
                    used_fwd = true;
                } else {
                    self.unwind_logical_to_undo(offset)?;
                    self.apply_picture_with_ord(full, kf_ord)?;
                }
            }
            if !used_fwd {
                self.load_span_glyphs(blocks, d.base_kf_major, (bp, kf_idx), (sp_tp, t_idx));
                if let Some((ap, ai)) = anchor {
                    let arec = &blocks[ap].records[ai];
                    if let Some(ad) = &arec.differential {
                        if !ad.diff_from_kf.is_empty() && self.spatial.h_spatial > 0 {
                            super::rotation::apply(&mut self.spatial.grid, &ad.diff_from_kf, false)?;
                        }
                    }
                    self.last_seek_ops += 1;
                    start_pos = (ap, ai + 1);
                }

                for (b, blk) in blocks.iter().enumerate().take(sp_tp + 1).skip(start_pos.0) {
                    let lo = if b == start_pos.0 { start_pos.1 } else { 0 };
                    let hi = if b == sp_tp {
                        t_idx + 1
                    } else {
                        blk.records.len()
                    };
                    for r in blk.records.get(lo..hi).unwrap_or(&[]) {
                        let mut applied = false;
                        for op in &r.ops {
                            if matches!(
                                op,
                                BeatOp::SpatialXor(_)
                                    | BeatOp::SpatialRotate { .. }
                                    | BeatOp::SpatialResize { .. }
                            ) {
                                self.apply_op_forward(op)?;
                                applied = true;
                            }
                        }
                        if applied {
                            self.last_seek_ops += 1;
                        }
                    }
                }
            }
        }

        self.spatial.cursor = rec.cursor;
        self.mouse_mode = rec.mouse_mode.unwrap_or(0);
        self.logical_head = d.logical_line_head;
        self.logical_tail_bytes = d.logical_tail_bytes;
        if (d.spatial_w != 0 && d.spatial_w != self.spatial.term_cols)
            || (d.spatial_h, d.spatial_flags) != (self.spatial.h_spatial, self.spatial.flags)
        {
            return Err(Error::Corrupt);
        }
        self.pos = Tick::from_beat(target);
        Ok(())
    }

    /// Ensure `self.glyphs` holds the complete stable fixed-slot table for
    /// major span `base_major` covering `(kf_pos ..= max_pos]`.
    fn load_span_glyphs(
        &mut self,
        blocks: &[PinotBlock],
        base_major: u32,
        (kf_b, kf_i): (usize, usize),
        (max_b, max_i): (usize, usize),
    ) {
        // Prefer the future Spare `M.n` or next Major `(M+1).0` snapshot in O(1).
        for (b, blk) in blocks.iter().enumerate().skip(max_b) {
            let start_bit = if b == max_b {
                blk.records.get(max_i).map_or(0, |r| r.beat_in_block)
            } else {
                0
            };
            if let Some(hit) = super::bitmap_next_set(&blk.keyframe_bitmap, start_bit) {
                if let Some(r) = blk.get_beat(hit) {
                    if let (Some(kf), Some(snap)) = (&r.keyframe, &r.glyphs) {
                        let same_span_spare = kf.kf_major == base_major && kf.kf_minor > 0;
                        let next_major = kf.kf_major == base_major.saturating_add(1) && kf.kf_minor == 0;
                        if same_span_spare || next_major {
                            self.glyphs.restore_snapshot(snap);
                            self.glyphs.kf_major = base_major;
                            self.glyphs.epoch = base_major;
                            return;
                        }
                    }
                }
                break;
            }
        }
        // Trailing open span: apply every newcomer addition from `(kf ..= max]`.
        for (b, blk) in blocks.iter().enumerate().take(max_b + 1).skip(kf_b) {
            let lo = if b == kf_b { kf_i + 1 } else { 0 };
            let hi = if b == max_b { max_i + 1 } else { blk.records.len() };
            for r in blk.records.get(lo..hi).unwrap_or(&[]) {
                if let Some(snap) = &r.glyphs {
                    self.glyphs.restore_snapshot(snap);
                } else if !r.glyph_adds.is_empty() {
                    for (id, text) in &r.glyph_adds {
                        self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                    }
                }
            }
        }
    }
}
