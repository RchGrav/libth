//! Stateless symmetric forward/backward Pinot player with zero `Vec<Note>`
//! undo stack, 2-tier radix-16 seek (`1 K + 1 A + <= 8 beat XORs`), and exact
//! power-of-2 speed execution (`1/128x..=1024x`).

use super::archive::PinotArchive;
use super::block::BeatRecord;
use super::glyphs::GlyphTable;
use super::layers::FrameState;
use super::rle::apply_frame_xor;
use super::scrollback::{unshift_rows, ScrollbackStream};
use super::{bitmap_next_set, bitmap_prev_set, ExecRegime, Speed, Tick, BLOCK_BEATS};
use crate::{Error, Result};

/// Stateless bidirectional player operating directly on a `PinotArchive` + `ScrollbackStream`.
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
}

impl PinotPlayer {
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
        }
    }

    /// Apply one beat record forward: `B_t = Shift(B_{t-1}, K) ^ Delta_t`.
    pub fn apply_forward(&mut self, rec: &BeatRecord) -> Result<()> {
        if let Some(meta) = &rec.extra {
            if let (Some(r), Some(c)) = (meta.rows, meta.cols) {
                self.frame.resize(r, c);
            }
            if let Some(a) = meta.active_screen {
                self.frame.active = a & 1;
            }
            if let Some(f) = meta.footer_rows {
                self.footer_rows = f;
            }
            if let Some(m) = meta.mouse_mode {
                self.mouse_mode = m;
            }
        }
        if let Some(snap) = &rec.glyphs {
            self.glyphs.restore_snapshot(snap);
        } else if !rec.glyph_adds.is_empty() {
            for (id, text) in &rec.glyph_adds {
                self.glyphs.apply_additions(*id, std::slice::from_ref(text));
            }
        }
        if rec.is_keyframe() {
            self.frame = FrameState::new(self.frame.rows(), self.frame.cols());
            if let Some(meta) = &rec.extra {
                if let Some(a) = meta.active_screen {
                    self.frame.active = a & 1;
                }
            }
            apply_frame_xor(&mut self.frame, &rec.payload)?;
        } else {
            if let Some(sc) = &rec.scroll {
                self.frame.current_mut().shift_rows(sc.top, sc.bot, i32::from(sc.k));
            }
            apply_frame_xor(&mut self.frame, &rec.payload)?;
        }
        if let Some((r, c, cf)) = rec.cursor {
            self.frame.cursor_row = r;
            self.frame.cursor_col = c;
            self.frame.cursor_flags = cf;
        }
        Ok(())
    }

    /// Reverse one non-keyframe beat record:
    /// `B_{t-1} = Unshift(B_t ^ Delta_t, -K, evicted[0..min(K, H)])`.
    /// Uses ZERO `Vec<Note>` undo stack — reads `evicted` directly from the archive stream.
    pub fn apply_backward(&mut self, rec: &BeatRecord) -> Result<()> {
        if rec.is_keyframe() || rec.is_anchor() {
            return Err(Error::InvalidArg);
        }
        // XOR is its own inverse.
        apply_frame_xor(&mut self.frame, &rec.payload)?;
        if let Some(sc) = &rec.scroll {
            let batch = self.scrollback.batch(sc.evict_offset).ok_or(Error::Corrupt)?;
            unshift_rows(
                self.frame.current_mut(),
                sc.top,
                sc.bot,
                i32::from(sc.k),
                &batch.rows,
            );
        }
        Ok(())
    }

    /// Reconstruct any beat `target_beat` via 2-tier radix-16 seek:
    /// 1 Full K + (optional) 1 Direct Diff Anchor A + `<= 8` beat XORs forward or backward.
    pub fn seek_beat(&mut self, target_beat: u64) -> Result<()> {
        let mut ops = 0usize;
        let active_beats: Vec<(u64, BeatRecord)> = self
            .collect_active_beats(target_beat)
            .into_iter()
            .map(|(b, r)| (b, r.clone()))
            .collect();
        if active_beats.is_empty() {
            return Ok(());
        }

        // Locate the latest Tier-0 Full Keyframe `<= target_beat`.
        let kf_idx = active_beats
            .iter()
            .rposition(|(_, r)| r.is_keyframe())
            .ok_or(Error::Corrupt)?;
        let (kf_beat, kf_rec) = &active_beats[kf_idx];

        // Load Full Keyframe K (1 op).
        self.apply_forward(kf_rec)?;
        ops += 1;

        if target_beat <= *kf_beat {
            self.pos = Tick::from_beat(*kf_beat);
            self.last_seek_ops = ops;
            return Ok(());
        }

        // Find the closest bracketing anchor (Tier-1 `A` or `K`) after `kf_idx` with no barrier between.
        let kf_frame = self.frame.clone();
        let mut anchor_pos = kf_idx;
        let mut best_next_anchor: Option<usize> = None;

        for (i, (b, r)) in active_beats.iter().enumerate().skip(kf_idx + 1) {
            if r.is_anchor() {
                if *b <= target_beat {
                    anchor_pos = i;
                } else {
                    best_next_anchor = Some(i);
                    break;
                }
            }
        }

        // Check whether walking backward from `next_anchor` is shorter than forward from `anchor_pos`.
        let fwd_steps = active_beats
            .iter()
            .skip(anchor_pos + 1)
            .take_while(|(b, _)| *b <= target_beat)
            .count();
        let use_next = if let Some(ni) = best_next_anchor {
            let bwd_steps = active_beats
                .iter()
                .take(ni)
                .skip(anchor_pos + 1)
                .filter(|(b, r)| *b > target_beat && !r.is_keyframe() && !r.is_anchor())
                .count();
            bwd_steps < fwd_steps
                && !active_beats[ni].1.anchor_prev_payload.is_empty()
                && active_beats[anchor_pos + 1..ni].iter().all(|(_, r)| !r.is_barrier())
        } else {
            false
        };

        if use_next {
            let ni = best_next_anchor.unwrap();
            let (anchor_b, anchor_r) = &active_beats[ni];
            self.frame = kf_frame;
            apply_frame_xor(&mut self.frame, &anchor_r.payload)?;
            ops += 1;
            if *anchor_b > target_beat {
                apply_frame_xor(&mut self.frame, &anchor_r.anchor_prev_payload)?;
                if let Some(sc) = &anchor_r.scroll {
                    let batch = self.scrollback.batch(sc.evict_offset).ok_or(Error::Corrupt)?;
                    unshift_rows(
                        self.frame.current_mut(),
                        sc.top,
                        sc.bot,
                        i32::from(sc.k),
                        &batch.rows,
                    );
                }
                ops += 1;
            }
            for (b, r) in active_beats[..ni].iter().rev() {
                if *b <= target_beat {
                    break;
                }
                self.apply_backward(r)?;
                ops += 1;
            }
        } else {
            if anchor_pos > kf_idx {
                self.frame = kf_frame;
                apply_frame_xor(&mut self.frame, &active_beats[anchor_pos].1.payload)?;
                ops += 1;
            }
            for (b, r) in &active_beats[anchor_pos + 1..] {
                if *b > target_beat {
                    break;
                }
                self.apply_forward(r)?;
                ops += 1;
            }
        }

        self.pos = Tick::from_beat(target_beat);
        self.last_seek_ops = ops;
        Ok(())
    }

    /// Advance playback to `target` using the speed's Section 7 execution regime.
    /// Skips idle 15s blocks in O(1) and skips Sub-Beat Tables at `>= 8x`.
    pub fn step_to(&mut self, target: Tick) -> Result<()> {
        match self.speed.regime() {
            ExecRegime::BitmapJump => self.seek_beat(target.beat()),
            ExecRegime::CoalescedDelta | ExecRegime::SequentialBeat => {
                if target.beat() > self.pos.beat() {
                    let from = self.pos.beat() + 1;
                    let to = target.beat();
                    for b in from..=to {
                        if let Some(rec) = self.find_beat_record(b) {
                            self.apply_forward(&rec.clone())?;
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
                    if let Some(rec) = self.find_beat_record(target.beat()) {
                        let subs = rec.subbeats.clone();
                        for sb in &subs {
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

    /// Next active beat `>= beat` across sparse 15s blocks (skipping idle blocks in O(1)).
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

    /// Previous active beat `<= beat` across sparse 15s blocks.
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

    fn find_beat_record(&self, beat: u64) -> Option<&BeatRecord> {
        let blk_idx = (beat / u64::from(BLOCK_BEATS)) as u32;
        let in_blk = (beat % u64::from(BLOCK_BEATS)) as u16;
        self.archive.find_block(blk_idx)?.get_beat(in_blk)
    }

    fn collect_active_beats(&self, target_beat: u64) -> Vec<(u64, &BeatRecord)> {
        let end_beat = target_beat.saturating_add(u64::from(super::ANCHOR_INTERVAL));
        let mut out = Vec::new();
        for blk in &self.archive.blocks {
            let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
            if base > end_beat {
                break;
            }
            for rec in &blk.records {
                let b = base + u64::from(rec.beat_in_block);
                if b <= end_beat {
                    out.push((b, rec));
                }
            }
        }
        out
    }
}
