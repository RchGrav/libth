//! Stateless symmetric forward/backward Pinot player with zero `Vec<Note>`
//! undo stack, true `O(1)`/`O(log blocks)` `PNIX` + bitmap seek (zero
//! `BeatRecord` clones), and exact power-of-2 speed execution (`1/128x..=1024x`).

use super::archive::PinotArchive;
use super::block::BeatRecord;
use super::glyphs::GlyphTable;
use super::layers::FrameState;
use super::rle::apply_frame_xor;
use super::scrollback::{decode_rows_patch, unshift_rows, ScrollbackStream};
use super::{bitmap_next_set, bitmap_prev_set, ExecRegime, Speed, Tick, ANCHOR_INTERVAL, BLOCK_BEATS};
use crate::{Error, Result};

/// Stateless bidirectional player operating directly on a `PinotArchive`.
pub struct PinotPlayer {
    pub archive: PinotArchive,
    pub scrollback: ScrollbackStream,
    pub frame: FrameState,
    pub glyphs: GlyphTable,
    pub pos: Tick,
    pub speed: Speed,
    pub footer_rows: u16,
    pub mouse_mode: u8,
    /// Diagnostic counters confirming 2-tier radix-16 seek bounds.
    pub last_seek_ops: usize,
    pub last_seek_blocks: usize,
}

impl PinotPlayer {
    pub fn from_archive(archive: PinotArchive) -> Self {
        let scrollback = archive.scrollback.clone();
        Self::new(archive, scrollback)
    }

    pub fn new(archive: PinotArchive, scrollback: ScrollbackStream) -> Self {
        let frame = FrameState::new(archive.initial_rows, archive.initial_cols);
        Self {
            archive,
            scrollback,
            frame,
            glyphs: GlyphTable::new(),
            pos: Tick::from_beat(0),
            speed: Speed::ONE,
            footer_rows: 0,
            mouse_mode: 0,
            last_seek_ops: 0,
            last_seek_blocks: 0,
        }
    }

    /// Apply one beat record forward: `B_t = Shift(B_{t-1}, K) ^ Delta_t`.
    pub fn apply_forward(&mut self, rec: &BeatRecord) -> Result<()> {
        apply_rec_forward(
            &mut self.frame,
            &mut self.glyphs,
            &mut self.footer_rows,
            &mut self.mouse_mode,
            rec,
        )
    }

    /// Reverse one non-keyframe beat record:
    /// `B_{t-1} = Unshift(B_t ^ Delta_t, -K, evicted[0..min(K, H)])`.
    /// Uses ZERO `Vec<Note>` undo stack.
    pub fn apply_backward(&mut self, rec: &BeatRecord) -> Result<()> {
        apply_rec_backward(&mut self.frame, &self.scrollback, rec)
    }

    /// Reconstruct `target_beat` via `O(log blocks)` `PNIX` + bitmap jump:
    /// touches ONLY the active Tier-0 Keyframe block through `target_beat + 16`
    /// with ZERO `BeatRecord` clones.
    pub fn seek_beat(&mut self, target_beat: u64) -> Result<()> {
        if self.archive.blocks.is_empty() {
            return Ok(());
        }
        let target_blk_idx = (target_beat / u64::from(BLOCK_BEATS)) as u32;
        let target_in = (target_beat % u64::from(BLOCK_BEATS)) as u16;
        let Some(tpos) = self.archive.find_block_pos(target_blk_idx).or_else(|| {
            let p = self.archive.blocks.partition_point(|b| b.block_index < target_blk_idx);
            p.checked_sub(1)
        }) else {
            return Ok(());
        };

        // Locate the latest Tier-0 Full Keyframe <= target_beat in O(1) via keyframe_bitmap + PNIX.
        let mut kf_pos = tpos;
        let kf_in = if self.archive.blocks[tpos].block_index == target_blk_idx {
            if let Some(k) = bitmap_prev_set(&self.archive.blocks[tpos].keyframe_bitmap, target_in) {
                k
            } else {
                kf_pos = self.archive.active_kf_block_pos(tpos).ok_or(Error::Corrupt)?;
                if kf_pos == tpos {
                    return Err(Error::Corrupt);
                }
                bitmap_prev_set(&self.archive.blocks[kf_pos].keyframe_bitmap, BLOCK_BEATS - 1)
                    .ok_or(Error::Corrupt)?
            }
        } else {
            kf_pos = self.archive.active_kf_block_pos(tpos).ok_or(Error::Corrupt)?;
            bitmap_prev_set(&self.archive.blocks[kf_pos].keyframe_bitmap, BLOCK_BEATS - 1)
                .ok_or(Error::Corrupt)?
        };

        let kf_blk = &self.archive.blocks[kf_pos];
        let kf_beat = u64::from(kf_blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(kf_in);
        let kf_rec = kf_blk.get_beat(kf_in).ok_or(Error::Corrupt)?;

        let mut ops = 0usize;
        apply_rec_forward(
            &mut self.frame,
            &mut self.glyphs,
            &mut self.footer_rows,
            &mut self.mouse_mode,
            kf_rec,
        )?;
        ops += 1;

        if target_beat <= kf_beat {
            self.pos = Tick::from_beat(kf_beat);
            self.last_seek_ops = ops;
            self.last_seek_blocks = 1;
            return Ok(());
        }

        // Scan backward from `tpos` ONLY until the latest anchor (or `kf_beat`)
        // so static recordings skip untouched intermediate blocks between `kf_pos` and `tpos`.
        let mut blocks_set = vec![kf_pos];
        let mut mark_block = |bp: usize| {
            if !blocks_set.contains(&bp) {
                blocks_set.push(bp);
            }
        };

        let mut prev_refs_rev: Vec<(usize, u16, u64)> = Vec::new();
        let mut prev_anchor: Option<(usize, u16, u64)> = None;
        let mut found_prev_stop = false;
        for bpos in (kf_pos..=tpos).rev() {
            let blk = &self.archive.blocks[bpos];
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            let max_in = if blk.block_index == target_blk_idx {
                target_in.min(BLOCK_BEATS - 1)
            } else if base > target_beat {
                continue;
            } else {
                BLOCK_BEATS - 1
            };
            mark_block(bpos);
            let mut cur = max_in;
            while let Some(bit) = bitmap_prev_set(&blk.active_bitmap, cur) {
                let abs = base + u64::from(bit);
                if abs <= kf_beat {
                    found_prev_stop = true;
                    break;
                }
                let r = blk.get_beat(bit).ok_or(Error::Corrupt)?;
                if r.is_anchor() {
                    prev_anchor = Some((bpos, bit, abs));
                    found_prev_stop = true;
                    break;
                }
                prev_refs_rev.push((bpos, bit, abs));
                if bit == 0 {
                    break;
                }
                cur = bit - 1;
            }
            if found_prev_stop {
                break;
            }
        }
        prev_refs_rev.reverse();
        let fwd_steps = prev_refs_rev.len();

        // Scan forward from `target_beat + 1` through `target_beat + ANCHOR_INTERVAL`
        // for a bracketing `next_anchor` (stopping on keyframe or barrier).
        let scan_end = target_beat.saturating_add(u64::from(ANCHOR_INTERVAL));
        let mut next_refs: Vec<(usize, u16, u64)> = Vec::new();
        let mut next_anchor: Option<(usize, u16, u64)> = None;
        let fwd_start_pos = if self.archive.blocks[tpos].block_index == target_blk_idx {
            tpos
        } else {
            (tpos + 1).min(self.archive.blocks.len())
        };
        let mut fwd_stopped = false;
        for (bpos, blk) in self.archive.blocks.iter().enumerate().skip(fwd_start_pos) {
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            if base > scan_end {
                break;
            }
            let start_in = if blk.block_index == target_blk_idx {
                target_in.saturating_add(1)
            } else {
                0
            };
            if start_in >= BLOCK_BEATS {
                continue;
            }
            mark_block(bpos);
            let mut cur = start_in;
            while let Some(bit) = bitmap_next_set(&blk.active_bitmap, cur) {
                let abs = base + u64::from(bit);
                if abs > scan_end {
                    fwd_stopped = true;
                    break;
                }
                let r = blk.get_beat(bit).ok_or(Error::Corrupt)?;
                if r.is_keyframe() || r.is_barrier() {
                    fwd_stopped = true;
                    break;
                }
                if r.is_anchor() {
                    next_anchor = Some((bpos, bit, abs));
                    fwd_stopped = true;
                    break;
                }
                next_refs.push((bpos, bit, abs));
                cur = bit.saturating_add(1);
                if cur >= BLOCK_BEATS {
                    break;
                }
            }
            if fwd_stopped {
                break;
            }
        }
        let blocks_touched = blocks_set.len();

        let rec_at = |bp: usize, bi: u16| -> Result<&BeatRecord> {
            self.archive.blocks[bp].get_beat(bi).ok_or(Error::Corrupt)
        };

        let kf_frame = self.frame.clone();
        let use_next = if let Some((nbp, nbi, _)) = next_anchor {
            let nrec = rec_at(nbp, nbi)?;
            next_refs.len() < fwd_steps && !nrec.anchor_prev_payload.is_empty()
        } else {
            false
        };

        if use_next {
            let (nbp, nbi, nabs) = next_anchor.unwrap();
            let nrec = rec_at(nbp, nbi)?;
            self.frame = kf_frame;
            apply_frame_xor(&mut self.frame, &nrec.payload)?;
            ops += 1;
            if nabs > target_beat {
                apply_frame_xor(&mut self.frame, &nrec.anchor_prev_payload)?;
                unshift_rec_scrolls(&mut self.frame, &self.scrollback, nrec)?;
                ops += 1;
            }
            for &(bp, bi, _) in next_refs.iter().rev() {
                apply_rec_backward(&mut self.frame, &self.scrollback, rec_at(bp, bi)?)?;
                ops += 1;
            }
        } else {
            if let Some((abp, abi, _)) = prev_anchor {
                self.frame = kf_frame;
                apply_frame_xor(&mut self.frame, &rec_at(abp, abi)?.payload)?;
                ops += 1;
            }
            for &(bp, bi, _) in &prev_refs_rev {
                apply_rec_forward(
                    &mut self.frame,
                    &mut self.glyphs,
                    &mut self.footer_rows,
                    &mut self.mouse_mode,
                    rec_at(bp, bi)?,
                )?;
                ops += 1;
            }
        }

        self.pos = Tick::from_beat(target_beat);
        self.last_seek_ops = ops;
        self.last_seek_blocks = blocks_touched;
        Ok(())
    }

    /// Advance playback to `target` using Section 7 execution regimes.
    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        match self.speed.regime() {
            ExecRegime::BitmapJump => self.seek_beat(target.beat()),
            ExecRegime::CoalescedDelta | ExecRegime::SequentialBeat => {
                if target.beat() > self.pos.beat() {
                    let from = self.pos.beat() + 1;
                    let to = target.beat();
                    for b in from..=to {
                        let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
                        let in_blk = (b % u64::from(BLOCK_BEATS)) as u16;
                        if let Some(rec) = self.archive.find_block(blk_idx).and_then(|blk| blk.get_beat(in_blk)) {
                            apply_rec_forward(
                                &mut self.frame,
                                &mut self.glyphs,
                                &mut self.footer_rows,
                                &mut self.mouse_mode,
                                rec,
                            )?;
                        }
                    }
                } else if target.beat() < self.pos.beat() {
                    self.seek_beat(target.beat())?;
                }
                self.pos = target;
                Ok(())
            }
            ExecRegime::SlowSubBeat => {
                self.seek_beat(target.beat())?;
                if target.sub() > 0 {
                    let b = target.beat();
                    let blk_idx = (b / u64::from(BLOCK_BEATS)) as u32;
                    let in_blk = (b % u64::from(BLOCK_BEATS)) as u16;
                    if let Some(rec) = self.archive.find_block(blk_idx).and_then(|blk| blk.get_beat(in_blk)) {
                        for sb in &rec.subbeats {
                            if sb.subtick <= target.sub() {
                                apply_frame_xor(&mut self.frame, &sb.payload)?;
                            }
                        }
                    }
                }
                self.pos = target;
                Ok(())
            }
        }
    }

    pub fn next_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        for blk in &self.archive.blocks {
            if blk.block_index < start_blk {
                continue;
            }
            let query = if blk.block_index == start_blk { start_in } else { 0 };
            if let Some(hit) = bitmap_next_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
    }

    pub fn prev_active_beat(&self, from_beat: u64) -> Option<u64> {
        let start_blk = (from_beat / u64::from(BLOCK_BEATS)) as u32;
        let start_in = (from_beat % u64::from(BLOCK_BEATS)) as u16;
        for blk in self.archive.blocks.iter().rev() {
            if blk.block_index > start_blk {
                continue;
            }
            let query = if blk.block_index == start_blk { start_in } else { BLOCK_BEATS - 1 };
            if let Some(hit) = bitmap_prev_set(&blk.active_bitmap, query) {
                return Some(u64::from(blk.block_index) * u64::from(BLOCK_BEATS) + u64::from(hit));
            }
        }
        None
    }
}

fn apply_rec_forward(
    frame: &mut FrameState,
    glyphs: &mut GlyphTable,
    footer_rows: &mut u16,
    mouse_mode: &mut u8,
    rec: &BeatRecord,
) -> Result<()> {
    if let Some(meta) = &rec.extra {
        if let (Some(r), Some(c)) = (meta.rows, meta.cols) {
            frame.resize(r, c);
        }
        if let Some(a) = meta.active_screen {
            frame.active = a & 1;
        }
        if let Some(f) = meta.footer_rows {
            *footer_rows = f;
        }
        if let Some(m) = meta.mouse_mode {
            *mouse_mode = m;
        }
    }
    if let Some(snap) = &rec.glyphs {
        glyphs.restore_snapshot(snap);
    } else if !rec.glyph_adds.is_empty() {
        for (id, text) in &rec.glyph_adds {
            glyphs.apply_additions(*id, std::slice::from_ref(text));
        }
    }
    if rec.is_keyframe() {
        *frame = FrameState::new(frame.rows(), frame.cols());
        if let Some(meta) = &rec.extra {
            if let Some(a) = meta.active_screen {
                frame.active = a & 1;
            }
        }
        apply_frame_xor(frame, &rec.payload)?;
    } else {
        for sc in &rec.scrolls {
            frame.current_mut().shift_rows(sc.top, sc.bot, i32::from(sc.k));
        }
        apply_frame_xor(frame, &rec.payload)?;
    }
    if let Some((r, c, cf)) = rec.cursor {
        frame.cursor_row = r;
        frame.cursor_col = c;
        frame.cursor_flags = cf;
    }
    Ok(())
}

fn unshift_rec_scrolls(
    frame: &mut FrameState,
    scrollback: &ScrollbackStream,
    rec: &BeatRecord,
) -> Result<()> {
    for sc in rec.scrolls.iter().rev() {
        if !sc.unshift_patch.is_empty() {
            let patch = decode_rows_patch(&sc.unshift_patch)?;
            unshift_rows(frame.current_mut(), sc.top, sc.bot, i32::from(sc.k), &patch);
        } else {
            let batch = scrollback.batch(sc.evict_offset).ok_or(Error::Corrupt)?;
            unshift_rows(frame.current_mut(), sc.top, sc.bot, i32::from(sc.k), &batch.rows);
        }
    }
    Ok(())
}

fn apply_rec_backward(
    frame: &mut FrameState,
    scrollback: &ScrollbackStream,
    rec: &BeatRecord,
) -> Result<()> {
    if rec.is_keyframe() || rec.is_anchor() {
        return Err(Error::InvalidArg);
    }
    apply_frame_xor(frame, &rec.payload)?;
    unshift_rec_scrolls(frame, scrollback, rec)
}
