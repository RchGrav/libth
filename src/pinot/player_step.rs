//! Step through nearby active records without rebuilding the checkpoint, and
//! pace unindexed sub-beats continuously across `BEAT_NS`.
use super::{
    bitmap_next_set, bitmap_prev_set, block::BeatOp, player::PinotPlayer, ExecRegime, Tick,
    BEAT_NS, BLOCK_BEATS,
};
use crate::Result;

impl PinotPlayer {
    /// Restore any active sub-beat unwind back to its end-of-beat state using
    /// zero extra `Screen` allocations.
    fn restore_unwound(&mut self) -> Result<()> {
        let Some((b, u, end_lh, end_tb)) = self.subbeat_unwound.take() else {
            return Ok(());
        };
        let has_resize = self
            .archive
            .find_block((b / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|blk| blk.get_beat((b % u64::from(BLOCK_BEATS)) as u16))
            .is_some_and(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SpatialResize { .. })));
        if has_resize {
            return self.seek_beat(b);
        }
        let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
        let beat_in = (b % u64::from(BLOCK_BEATS)) as u16;
        let ok = self.with_blocks(|p, blocks| {
            let Ok(bi) = blocks.binary_search_by_key(&blk_idx, |blk| blk.block_index) else {
                return Ok(false);
            };
            let Some(frame) = blocks[bi].get_beat(beat_in) else {
                return Ok(false);
            };
            super::subbeat::reapply_unwound_no_resize(&mut p.spatial.grid, frame, u)?;
            Ok(true)
        })?;
        if !ok {
            return self.seek_beat(b);
        }
        self.logical_head = end_lh;
        self.logical_tail_bytes = end_tb;
        self.pos = Tick::from_beat(b);
        self.at_beat = true;
        Ok(())
    }

    fn ensure_beat_end(&mut self, beat: u64) -> Result<()> {
        self.restore_unwound()?;
        let from = self.pos.beat();
        if self.at_beat && from == beat {
            return Ok(());
        }
        let regime = self.speed.regime();
        if self.at_beat
            && !matches!(regime, ExecRegime::BitmapJump)
            && self.step_records(from, beat).unwrap_or(false)
        {
            self.pos = Tick::from_beat(beat);
            self.at_beat = true;
            return Ok(());
        }
        self.seek_beat(beat)
    }

    /// Seek to continuous playback time `elapsed_ns`, smoothing unindexed
    /// sub-beats evenly across the `62.5 ms` beat without per-frame keyframe
    /// rebuilds or allocating a third `Screen`.
    pub fn seek_ns(&mut self, elapsed_ns: u64, spread: bool) -> Result<()> {
        let beat = elapsed_ns / BEAT_NS;
        let rem_ns = elapsed_ns % BEAT_NS;
        let show_sub = spread && !self.speed.skip_subbeats();
        let blk_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in = (beat % u64::from(BLOCK_BEATS)) as u16;
        let frame_info = if show_sub {
            self.archive
                .find_block(blk_idx)
                .and_then(|b| b.get_beat(beat_in))
                .filter(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(_))))
                .map(|r| {
                    let has_resize = r.ops.iter().any(|op| matches!(op, BeatOp::SpatialResize { .. }));
                    let total = super::subbeat::total_steps(
                        r,
                        &self.archive.undo,
                        self.spatial.grid.cols,
                        self.spatial.grid.rows,
                    );
                    (has_resize, super::subbeat::steps_to_unwind(total, rem_ns))
                })
        } else {
            None
        };
        if let Some((false, want_u)) = frame_info {
            if let Some((b, cur_u, _, _)) = self.subbeat_unwound {
                if b == beat && cur_u == want_u {
                    self.playback_ns = elapsed_ns;
                    self.pos = Tick::from_elapsed_ns(elapsed_ns);
                    return Ok(());
                }
            }
        }
        self.ensure_beat_end(beat)?;
        if frame_info.is_some() {
            let frame = self
                .archive
                .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
                .unwrap();
            let total = super::subbeat::total_steps(
                frame,
                &self.archive.undo,
                self.spatial.grid.cols,
                self.spatial.grid.rows,
            );
            let want_u = super::subbeat::steps_to_unwind(total, rem_ns);
            if want_u > 0 {
                let (end_lh, end_tb) = (self.logical_head, self.logical_tail_bytes);
                self.unwind_cached_subbeat(beat, rem_ns)?;
                self.subbeat_unwound = Some((beat, want_u, end_lh, end_tb));
            }
        }
        self.playback_ns = elapsed_ns;
        self.pos = Tick::from_elapsed_ns(elapsed_ns);
        Ok(())
    }

    /// Position the player continuously using `clock` (preserving full nanosecond precision).
    pub fn step_at(&mut self, clock: &super::clock::PlaybackClock, now_ns: u64) -> Result<()> {
        let ns = clock.elapsed_ns(now_ns);
        self.seek_ns(ns, true)
    }

    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        let beat = target.beat();
        let regime = self.speed.regime();
        let show_partial = !self.speed.skip_subbeats()
            && (matches!(regime, ExecRegime::SlowSubBeat) || target.sub() != 0);
        let blk_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let beat_in = (beat % u64::from(BLOCK_BEATS)) as u16;
        let has_sub = show_partial
            && self
                .archive
                .find_block(blk_idx)
                .and_then(|b| b.get_beat(beat_in))
                .is_some_and(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(_))));
        if has_sub {
            let sub_ns = if target.sub() == 15 {
                BEAT_NS
            } else {
                (u64::from(target.sub()) * BEAT_NS) / 16
            };
            self.ensure_beat_end(beat)?;
            let frame = self
                .archive
                .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
                .unwrap();
            let total = super::subbeat::total_steps(
                frame,
                &self.archive.undo,
                self.spatial.grid.cols,
                self.spatial.grid.rows,
            );
            let want_u = super::subbeat::steps_to_unwind(total, sub_ns);
            if want_u > 0 {
                let (end_lh, end_tb) = (self.logical_head, self.logical_tail_bytes);
                self.unwind_cached_subbeat(beat, sub_ns)?;
                self.subbeat_unwound = Some((beat, want_u, end_lh, end_tb));
            }
            self.playback_ns = beat.saturating_mul(BEAT_NS).saturating_add(sub_ns);
            self.pos = target;
            return Ok(());
        }
        self.ensure_beat_end(beat)?;
        self.playback_ns = beat.saturating_mul(BEAT_NS);
        self.pos = target;
        self.at_beat = true;
        Ok(())
    }

    pub fn next_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        let start = self
            .archive
            .blocks
            .partition_point(|b| b.block_index < start_blk);
        for blk in &self.archive.blocks[start..] {
            let query = if blk.block_index == start_blk {
                start_in
            } else {
                0
            };
            if let Some(hit) = bitmap_next_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
    }

    pub fn prev_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        let end = self
            .archive
            .blocks
            .partition_point(|b| b.block_index <= start_blk);
        for blk in self.archive.blocks[..end].iter().rev() {
            let query = if blk.block_index == start_blk {
                start_in
            } else {
                BLOCK_BEATS - 1
            };
            if let Some(hit) = bitmap_prev_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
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
            let start = blocks
                .partition_point(|b| u64::from(b.block_index) < first / u64::from(BLOCK_BEATS));
            let end = blocks
                .partition_point(|b| u64::from(b.block_index) <= hi / u64::from(BLOCK_BEATS));
            for j in 0..end - start {
                let blk_pos = if reverse { end - 1 - j } else { start + j };
                let blk = &blocks[blk_pos];
                let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
                let begin = blk
                    .records
                    .partition_point(|r| base + u64::from(r.beat_in_block) <= lo);
                let stop = blk
                    .records
                    .partition_point(|r| base + u64::from(r.beat_in_block) <= hi);
                for i in 0..stop - begin {
                    let rec = &blk.records[if reverse { stop - 1 - i } else { begin + i }];
                    if reverse {
                        let has_resize = rec
                            .ops
                            .iter()
                            .any(|op| matches!(op, BeatOp::SpatialResize { .. }));
                        let has_step_ops = rec.ops.iter().any(|op| {
                            matches!(op, BeatOp::SpatialXor(_) | BeatOp::SpatialRotate { .. })
                        });
                        if rec.is_barrier()
                            || rec.is_keyframe()
                            || has_resize
                            || p.held.contains_key(&(blk_pos, rec.beat_in_block))
                        {
                            return Ok(false);
                        }
                        if (rec.flags & super::block::flags::LIVE_STEP) == 0 && !has_step_ops {
                            return Ok(false);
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
                let beat_in = (b % u64::from(BLOCK_BEATS)) as u16;
                if p.held.contains_key(&(i, beat_in)) {
                    return Ok(false);
                }
                let Some(r) = blocks[i].get_beat(beat_in) else {
                    return Ok(false);
                };
                p.mouse_mode = r
                    .keyframe
                    .as_ref()
                    .map_or(r.mouse_mode.unwrap_or(0), |k| k.mouse_mode);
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
