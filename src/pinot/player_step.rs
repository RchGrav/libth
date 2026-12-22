//! Step through nearby active records without rebuilding the checkpoint.
use super::{block::BeatOp, player::PinotPlayer, ExecRegime, Tick, BLOCK_BEATS, ANCHOR_INTERVAL};
use crate::Result;

impl PinotPlayer {
    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        let beat = target.beat();
        let from = self.pos.beat();
        let regime = self.speed.regime();
        if !self.speed.skip_subbeats() {
            let show_partial = matches!(regime, ExecRegime::SlowSubBeat) || target.sub() != 0;
            if show_partial && self.archive.find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
                .is_some_and(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(_)))) {
                return self.seek_subbeat(beat, target.sub());
            }
        }
        if !self.at_beat || matches!(regime, ExecRegime::BitmapJump)
            || from.abs_diff(beat) > u64::from(ANCHOR_INTERVAL) || !self.step_records(from, beat)? {
            self.seek_beat(beat)?;
        }
        self.pos = target;
        self.at_beat = true;
        Ok(())
    }

    fn step_records(&mut self, from: u64, to: u64) -> Result<bool> {
        self.last_seek_ops = 0;
        self.last_seek_blocks = 0;
        self.with_blocks(|p, blocks| {
            let mut at = from;
            let reverse = to < from;
            while at != to {
                let next = if reverse { at - 1 } else { at + 1 };
                let b = at.max(next);
                let index = (b / u64::from(BLOCK_BEATS)) as u32;
                at = next;
                let Ok(i) = blocks.binary_search_by_key(&index, |b| b.block_index) else { continue };
                let Some(rec) = blocks[i].get_beat((b % u64::from(BLOCK_BEATS)) as u16) else { continue };
                if rec.is_keyframe() || rec.is_barrier() { return Ok(false); }
                if reverse {
                    // Older absolute cursor records and mode changes need a checkpoint.
                    if rec.mouse_mode.is_some() || rec.ops.iter().any(|o| matches!(o,
                        BeatOp::Cursor(_) | BeatOp::SpatialResize { .. } | BeatOp::LogicalTruncate { .. }
                        | BeatOp::LogicalExtend { .. } | BeatOp::LogicalAppend(_))) { return Ok(false); }
                    if let Some(anchor) = &rec.anchor {
                        p.planes.apply(&mut p.spatial.grid, &anchor.anchor_prev_spatial)?;
                    }
                    p.undo_picture(rec)?;
                    p.spatial.cursor.apply_delta(rec.cursor_delta);
                } else {
                    p.apply_forward(rec)?;
                }
                p.last_seek_ops += 1;
            }
            Ok(true)
        })
    }
}
