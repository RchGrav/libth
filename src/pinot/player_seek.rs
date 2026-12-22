//! Checkpoint seek (`replay_seek`) for `PinotPlayer`:
//! 1. Load the preceding Full Keyframe.
//! 2. Jump directly to the latest intermediate Direct Differential Anchor (`!LIVE_STEP`), if any.
//! 3. Replay only the remaining compact `LIVE_STEP` transport transitions up to `target`.

use super::block::{flags, BeatOp, PinotBlock};
use super::player::PinotPlayer;
use super::{Tick, BLOCK_BEATS};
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
        self.apply_picture(full)?;
        self.last_seek_ops = 1;
        self.last_seek_blocks = 1 + usize::from(tp != bp);

        let Some(d) = &rec.differential else {
            self.pos = Tick::from_beat(target);
            return Ok(());
        };

        // Find the latest Direct Differential Anchor in `(kf ..= target]`.
        let mut anchor: Option<(usize, usize)> = None;
        let kf_idx = blocks[bp]
            .records
            .iter()
            .position(|r| r.beat_in_block == bit)
            .ok_or(Error::Corrupt)?;
        let t_idx = blocks[tp]
            .records
            .iter()
            .position(|r| r.beat_in_block == tbit)
            .ok_or(Error::Corrupt)?;
        let mut start_pos = (bp, kf_idx + 1);

        for b in (bp..=tp).rev() {
            let lo = if b == bp { kf_idx + 1 } else { 0 };
            let hi = if b == tp {
                t_idx + 1
            } else {
                blocks[b].records.len()
            };
            if lo >= hi {
                continue;
            }
            if let Some(rel) = blocks[b].records[lo..hi]
                .iter()
                .rposition(|r| !r.is_keyframe() && (r.flags & flags::LIVE_STEP) == 0)
            {
                anchor = Some((b, lo + rel));
                break;
            }
        }

        // Apply dictionary updates and direct diff up to `anchor` if present.
        if let Some((ap, ai)) = anchor {
            let anchor_beat = u64::from(blocks[ap].block_index) * u64::from(BLOCK_BEATS)
                + u64::from(blocks[ap].records[ai].beat_in_block);
            let kf_beat =
                u64::from(blocks[bp].block_index) * u64::from(BLOCK_BEATS) + u64::from(bit);
            self.apply_dict_range(blocks, kf_beat, anchor_beat);
            let arec = &blocks[ap].records[ai];
            if let Some(ad) = &arec.differential {
                if !ad.diff_from_kf.is_empty() && self.spatial.h_spatial > 0 {
                    super::rotation::apply(&mut self.spatial.grid, &ad.diff_from_kf, false)?;
                }
            }
            self.last_seek_ops += 1;
            start_pos = (ap, ai + 1);
        }

        // Replay remaining reversible transport steps from `start_pos ..= (tp, t_idx)`.
        for (b, blk) in blocks.iter().enumerate().take(tp + 1).skip(start_pos.0) {
            let lo = if b == start_pos.0 { start_pos.1 } else { 0 };
            let hi = if b == tp {
                t_idx + 1
            } else {
                blk.records.len()
            };
            for r in blk.records.get(lo..hi).unwrap_or(&[]) {
                if let Some(snap) = &r.glyphs {
                    if (r.flags & flags::LIVE_STEP) != 0 {
                        self.glyphs.remap_to(snap, &mut self.spatial.grid)?;
                    }
                    self.glyphs.restore_snapshot(snap);
                } else if !r.glyph_adds.is_empty() {
                    for (id, text) in &r.glyph_adds {
                        self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                    }
                }
                for op in &r.ops {
                    if matches!(
                        op,
                        BeatOp::SpatialXor(_)
                            | BeatOp::SpatialRotate { .. }
                            | BeatOp::SpatialResize { .. }
                    ) {
                        self.apply_op_forward(op)?;
                    }
                }
                self.last_seek_ops += 1;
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

    pub(super) fn apply_dict_range(&mut self, blocks: &[PinotBlock], after_beat: u64, thru_beat: u64) {
        let start = self.dict_events.partition_point(|&(b, i)| {
            u64::from(blocks[b].block_index) * u64::from(BLOCK_BEATS)
                + u64::from(blocks[b].records[i].beat_in_block)
                <= after_beat
        });
        for &(b, i) in &self.dict_events[start..] {
            let r = &blocks[b].records[i];
            let rb = u64::from(blocks[b].block_index) * u64::from(BLOCK_BEATS)
                + u64::from(r.beat_in_block);
            if rb > thru_beat {
                break;
            }
            if let Some(snap) = &r.glyphs {
                self.glyphs.restore_snapshot(snap);
            }
            for (id, text) in &r.glyph_adds {
                self.glyphs.apply_additions(*id, std::slice::from_ref(text));
            }
        }
    }
}
