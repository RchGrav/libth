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
                if let Some(rel) = blocks[b].records[lo..hi]
                    .iter()
                    .rposition(|r| !r.is_keyframe() && (r.flags & flags::LIVE_STEP) == 0)
                {
                    anchor = Some((b, lo + rel));
                    break;
                }
            }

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
                    if let Some(snap) = &r.glyphs {
                        self.glyphs.restore_snapshot(snap);
                        applied = true;
                    } else if !r.glyph_adds.is_empty() {
                        for (id, text) in &r.glyph_adds {
                            self.glyphs.apply_additions(*id, std::slice::from_ref(text));
                        }
                        applied = true;
                    }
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
                    if (r.flags & flags::REPACK_GLYPHS) != 0 {
                        self.glyphs.repack_from_grid(&mut self.spatial.grid);
                        applied = true;
                    }
                    if applied {
                        self.last_seek_ops += 1;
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
}
