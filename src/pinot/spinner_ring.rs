//! Lazy `256 × 32-bit` per-cell behavioral ring buffer for spinner detection.
//!
//! Each slot packs `(pack_dt_us(dt_us) << 16) | old_gid`, storing the dwell
//! duration and previous glyph ID of each actual-damage XOR transition on a
//! single cell. Timing follows the monotonic-start `16 Hz` beat structure:
//! beat boundaries (`beat * BEAT_NS`) are inserted automatically per cell
//! whenever a transition crosses into a later beat.
//!
//! Coalesced intra-beat bursts: when the *same cell* mutates `M > 1` times
//! inside one `62.5 ms` beat, spacing those `M` actual-damage transitions
//! evenly across the beat is strictly an order-preserving estimate — it cannot
//! mathematically recover lost kernel timestamps. Single-mutation beats
//! (`M == 1`) keep their exact measured inter-beat monotonic dwell.

use super::spinner_spec::{pack_dt_us, unpack_dt_us, MAX_PERIOD, RING_CAP};
use super::BEAT_NS;

/// Detected repeating loop returned when a `256`-slot per-cell ring matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DetectedLoop {
    pub(super) gids: Vec<u32>,
    pub(super) dt_us: Vec<u64>,
    pub(super) end_phase: usize,
    pub(super) last_ns: u64,
}

/// `1 KiB` lazily allocated per-cell ring buffer attached only to candidates.
#[derive(Clone, Debug)]
pub(super) struct CellRing {
    first_gid: u32,
    slots: [u32; RING_CAP],
    head: usize,
    pub(super) len: usize,
    pub(super) last_ns: u64,
    cur_beat: u64,
    beat_start_idx: usize,
    beat_count: usize,
    beat_prev_ns: Option<u64>,
}

impl CellRing {
    /// Seed a new per-cell ring on the 2nd actual-damage visit on the same row.
    /// Both `first_gid` (at `first_ns`) and `second_gid` (at `now_ns`) have now
    /// completed transitions, inserting a monotonic-start `16 Hz` beat boundary
    /// automatically if `now_ns` lies in a later beat than `first_ns`.
    pub(super) fn new(first_gid: u32, second_gid: u32, first_ns: u64, now_ns: u64) -> Self {
        let mut ring = Self {
            first_gid,
            slots: [0u32; RING_CAP],
            head: 0,
            len: 0,
            last_ns: first_ns,
            cur_beat: first_ns / BEAT_NS,
            beat_start_idx: 0,
            beat_count: 0,
            beat_prev_ns: None,
        };
        ring.push(first_gid, first_ns);
        ring.push(second_gid, now_ns);
        ring
    }

    /// Finalize per-cell timing for `self.cur_beat` using the `16 Hz` beat
    /// boundary from monotonic start `0`. Idempotent (`beat_count = 0`).
    pub(super) fn finalize_beat(&mut self) {
        if self.beat_count <= 1 {
            self.beat_count = 0;
            return;
        }
        let m = self.beat_count as u64;
        let step_ns = (BEAT_NS / m).max(1_000);
        let step_us = (step_ns / 1_000).max(1);
        let packed_step = u32::from(pack_dt_us(step_us)) << 16;
        if self.beat_count >= RING_CAP {
            for slot in &mut self.slots {
                *slot = packed_step | (*slot & 0xFFFF);
            }
        } else {
            let t0 = self.cur_beat.saturating_mul(BEAT_NS);
            let dt0_us = self
                .beat_prev_ns
                .map_or(step_us, |p| (t0.saturating_sub(p) / 1_000).max(1));
            let packed_dt0 = u32::from(pack_dt_us(dt0_us)) << 16;
            for j in 0..self.beat_count {
                let idx = (self.beat_start_idx + j) % RING_CAP;
                let packed = if j == 0 { packed_dt0 } else { packed_step };
                self.slots[idx] = packed | (self.slots[idx] & 0xFFFF);
            }
        }
        self.last_ns = self
            .cur_beat
            .saturating_mul(BEAT_NS)
            .saturating_add(((m - 1).saturating_mul(BEAT_NS)) / m);
        self.beat_count = 0;
    }

    /// Push one actual-damage XOR transition (`old_gid` replaced at `now_ns`).
    pub(super) fn push(&mut self, old_gid: u32, now_ns: u64) {
        let b = now_ns / BEAT_NS;
        if b > self.cur_beat {
            self.finalize_beat();
            self.cur_beat = b;
            self.beat_start_idx = self.head;
            self.beat_prev_ns = Some(self.last_ns);
        }
        let dt_us = (now_ns.saturating_sub(self.last_ns) / 1_000).max(1);
        self.slots[self.head] = (u32::from(pack_dt_us(dt_us)) << 16) | (old_gid & 0xFFFF);
        self.head = (self.head + 1) % RING_CAP;
        if self.len < RING_CAP {
            self.len += 1;
        }
        self.beat_count = self.beat_count.saturating_add(1);
        self.last_ns = now_ns;
    }

    /// Scan the full `256`-slot ring for the longest back-to-back glyph repeat
    /// (`128..=2`), ignoring timing during sequence match, averaging paired
    /// durations, folding to the shortest timing-consistent sub-period, and
    /// rotating `frames[0]` to `self.first_gid` when present.
    pub(super) fn detect_loop(&mut self, cur_gid: u32) -> Option<DetectedLoop> {
        if self.len < RING_CAP {
            return None;
        }
        self.finalize_beat();
        let mut gids = [0u32; RING_CAP];
        let mut dts = [0u64; RING_CAP];
        for i in 0..RING_CAP {
            let s = self.slots[(self.head + i) % RING_CAP];
            gids[i] = s & 0xFFFF;
            dts[i] = unpack_dt_us((s >> 16) as u16);
        }

        let mut best_timed: Option<usize> = None;
        let mut best_any: Option<usize> = None;
        for l in (2..=MAX_PERIOD).rev() {
            let a = RING_CAP - 2 * l;
            let b = RING_CAP - l;
            if gids[a..b] != gids[b..RING_CAP] {
                continue;
            }
            if gids[b..RING_CAP].iter().all(|&g| g == gids[b]) || gids[b] != cur_gid {
                continue;
            }
            if best_any.is_none() {
                best_any = Some(l);
            }
            let timing_ok = (0..l).all(|i| {
                let (d1, d2) = (dts[a + i], dts[b + i]);
                d1.max(d2) <= d1.min(d2).saturating_mul(2).saturating_add(1_000)
            });
            if timing_ok {
                best_timed = Some(l);
                break;
            }
        }

        let l = best_timed.or(best_any)?;
        let a = RING_CAP - 2 * l;
        let b = RING_CAP - l;
        let pat_g = &gids[b..RING_CAP];
        let avg_dt: Vec<u64> = (0..l).map(|i| ((dts[a + i] + dts[b + i]) / 2).max(1)).collect();

        let mut period = l;
        for p in 2..=l / 2 {
            if l % p != 0
                || pat_g[..p].iter().all(|&g| g == pat_g[0])
                || !(0..l).all(|i| pat_g[i] == pat_g[i % p])
            {
                continue;
            }
            let dts_ok = (0..p).all(|i| {
                let (mut min_d, mut max_d) = (u64::MAX, 0u64);
                let mut k = i;
                while k < l {
                    min_d = min_d.min(avg_dt[k]);
                    max_d = max_d.max(avg_dt[k]);
                    k += p;
                }
                max_d <= min_d.saturating_mul(2).saturating_add(2_000)
            });
            if dts_ok {
                period = p;
                break;
            }
        }

        let reps = (l / period) as u64;
        let mut folded_dt = vec![0u64; period];
        for (i, slot) in folded_dt.iter_mut().enumerate() {
            let mut sum = 0u64;
            let mut k = i;
            while k < l {
                sum = sum.saturating_add(avg_dt[k]);
                k += period;
            }
            let d = (sum / reps).max(1);
            let beats = (d + 31_250) / 62_500;
            *slot = if beats >= 1 && d.abs_diff(beats * 62_500) <= beats * 128 {
                beats * 62_500
            } else {
                d
            };
        }

        let mut frames = pat_g[..period].to_vec();
        let end_phase = if let Some(rot) = frames.iter().position(|&g| g == self.first_gid) {
            if rot > 0 {
                frames.rotate_left(rot);
                folded_dt.rotate_left(rot);
                period - rot
            } else {
                0
            }
        } else {
            0
        };

        Some(DetectedLoop {
            gids: frames,
            dt_us: folded_dt,
            end_phase,
            last_ns: self.last_ns,
        })
    }
}
