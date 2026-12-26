//! Step through nearby active records without rebuilding the checkpoint.
use super::{block::BeatOp, player::PinotPlayer, ExecRegime, Tick, BLOCK_BEATS};
use crate::Result;

impl PinotPlayer {
    /// Position the player inside a group of writes sharing a tick.
    pub fn step_at(&mut self, clock: &super::clock::PlaybackClock, now_ns: u64) -> Result<()> {
        self.step(clock.position(now_ns), Some((clock, now_ns)))
    }
    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        self.step(target, None)
    }
    fn step(&mut self, target: Tick, clock: Option<(&super::clock::PlaybackClock, u64)>) -> Result<()> {
        let beat = target.beat();
        let from = self.pos.beat();
        let regime = self.speed.regime();
        if !self.speed.skip_subbeats() {
            let show_partial = clock.is_some() || matches!(regime, ExecRegime::SlowSubBeat) || target.sub() != 0;
            if show_partial
                && self
                    .archive
                    .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                    .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
                    .is_some_and(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(_))))
            {
                return self.seek_subbeat(beat, target.sub(), clock);
            }
        }
        if !self.at_beat || matches!(regime, ExecRegime::BitmapJump) || !self.step_records(from, beat)? {
            self.seek_beat(beat)?;
        }
        self.pos = target;
        self.at_beat = true;
        Ok(())
    }

    fn step_records(&mut self, from: u64, to: u64) -> Result<bool> {
        self.last_seek_ops = 0;
        self.last_seek_blocks = 0;
        let reverse = to < from;
        let lo = from.min(to);
        let hi = from.max(to);
        if lo == hi {
            return Ok(true);
        }
        let Some(first) = self.next_active_beat(lo + 1).filter(|b| *b <= hi) else {
            return Ok(true);
        };
        let prior = self.prev_active_beat(to);
        if reverse && prior.is_none() {
            return Ok(false);
        }
        self.with_blocks(|p, blocks| {
            let start = blocks.partition_point(|b| u64::from(b.block_index) < first / u64::from(BLOCK_BEATS));
            let end = blocks.partition_point(|b| u64::from(b.block_index) <= hi / u64::from(BLOCK_BEATS));
            for j in 0..end - start {
                let blk_pos = if reverse { end - 1 - j } else { start + j };
                let blk = &blocks[blk_pos];
                let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
                let begin = blk.records.partition_point(|r| base + u64::from(r.beat_in_block) <= lo);
                let stop = blk.records.partition_point(|r| base + u64::from(r.beat_in_block) <= hi);
                for i in 0..stop - begin {
                    let rec = &blk.records[if reverse { stop - 1 - i } else { begin + i }];
                    if reverse {
                        let has_step_ops = rec.ops.iter().any(|op| {
                            matches!(
                                op,
                                BeatOp::SpatialXor(_)
                                    | BeatOp::SpatialRotate { .. }
                                    | BeatOp::SpatialResize { .. }
                            )
                        });
                        if rec.is_barrier() || (rec.is_keyframe() && !has_step_ops) {
                            return Ok(false);
                        }
                        if (rec.flags & super::block::flags::LIVE_STEP) == 0 && !has_step_ops {
                            return Ok(false);
                        }
                        if rec.is_keyframe() {
                            p.base = None;
                        }
                        for op in rec.ops.iter().rev() {
                            p.apply_op_backward(op)?;
                        }
                    } else {
                        let kf_ord = rec
                            .is_keyframe()
                            .then(|| p.kf_ordinals.get(&(blk_pos, rec.beat_in_block)).copied())
                            .flatten();
                        if rec.is_keyframe()
                            && !p.archive.undo.is_empty()
                            && (!p.archive.logical.lines.is_empty() || !p.archive.alts.is_empty())
                        {
                            if let Some(k) = &rec.keyframe {
                                p.unwind_logical_to_undo(k.undo_arena_offset)?;
                            }
                        }
                        p.apply_picture_with_ord(rec, kf_ord)?;
                    }
                    p.last_seek_ops += 1;
                }
            }
            if let Some(b) = prior.filter(|_| reverse) {
                let idx = (b / u64::from(BLOCK_BEATS)) as u32;
                let Ok(i) = blocks.binary_search_by_key(&idx, |b| b.block_index) else {
                    return Ok(false);
                };
                let Some(r) = blocks[i].get_beat((b % u64::from(BLOCK_BEATS)) as u16) else {
                    return Ok(false);
                };
                p.mouse_mode = r.keyframe.as_ref().map_or(r.mouse_mode.unwrap_or(0), |k| k.mouse_mode);
                p.spatial.cursor = r.cursor;
                if let Some(d) = &r.differential {
                    p.logical_head = d.logical_line_head;
                    p.logical_tail_bytes = d.logical_tail_bytes;
                }
                if let Some(k) = &r.keyframe {
                    p.logical_head = k.logical_line_head;
                    p.logical_tail_bytes = k.logical_tail_bytes;
                }
            }
            Ok(true)
        })
    }
}
