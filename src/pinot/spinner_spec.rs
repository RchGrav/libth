//! Temporal Spinner Glyph specification and microsecond dwell arithmetic.
//!
//! Wire format inside a fixed slot of `GlyphTable` (`id >= 96`):
//! `"\x1f{phase_us}:{dt_part}:{frame_0}\x1f{frame_1}\x1f...\x1f{frame_{K-1}}"`
//! where:
//! - `phase_us` is in `0 .. total_us` (exact integer microsecond phase offset).
//! - `dt_part` is either one positive integer (uniform dwell across all `K`
//!   frames) or `K` comma-separated positive integers (`dt_us[0..K]`).
//! - `2 <= K <= 128`, `total_us = sum(dt_us)`.
//!
//! During playback, the active frame is resolved purely from continuous
//! absolute playback time `elapsed_ns`, identically to cursor blinking.

use super::BEAT_NS;

pub const SPINNER_PREFIX: char = '\x1f';
pub const RING_CAP: usize = 256;
pub const MAX_PERIOD: usize = RING_CAP / 2;

const MAX_MANTISSA: u64 = 0x1FFF; // 13 bits (0..=8191)

/// Pack a microsecond duration into 16 bits: `(shift << 13) | mantissa`,
/// representing `mantissa << (shift * 2)` µs (`1 µs` exact up to `8,191 µs`,
/// scaling smoothly up to `~134.2 s`).
#[inline]
pub(super) fn pack_dt_us(dt_us: u64) -> u16 {
    let clamped = dt_us.max(1);
    for shift in 0..=7u16 {
        let step_shift = shift * 2;
        let round = if shift == 0 {
            0
        } else {
            1u64 << (step_shift - 1)
        };
        let m = clamped.saturating_add(round) >> step_shift;
        if m <= MAX_MANTISSA {
            return (shift << 13) | (m.max(1) as u16);
        }
    }
    u16::MAX
}

/// Unpack a 16-bit prescaled duration back to microseconds (`>= 1`).
#[inline]
pub(super) fn unpack_dt_us(packed: u16) -> u64 {
    let shift = (packed >> 13) * 2;
    u64::from(packed & (MAX_MANTISSA as u16)).max(1) << shift
}

/// True for non-empty non-alphanumeric graphemes eligible for behavioral
/// spinner detection (rejecting numbers, counters, and letters).
#[inline]
pub(super) fn is_spinner_grapheme(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(SPINNER_PREFIX)
        && !s.chars().any(char::is_alphanumeric)
}

/// Decoded temporal Spinner Glyph definition living inside a `GlyphTable` slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpinnerSpec {
    pub phase_us: u64,
    pub total_us: u64,
    pub cum_us: Vec<u64>,
    pub dt_us: Vec<u64>,
    pub frames: Vec<String>,
}

impl SpinnerSpec {
    /// Construct and validate a `SpinnerSpec` from per-frame microsecond dwells.
    pub fn new(phase_us: u64, dt_us: Vec<u64>, frames: Vec<String>) -> Option<Self> {
        let k = frames.len();
        if !(2..=MAX_PERIOD).contains(&k)
            || dt_us.len() != k
            || dt_us.contains(&0)
            || frames.iter().any(String::is_empty)
            || frames.iter().all(|f| f == &frames[0])
        {
            return None;
        }
        let mut cum_us = Vec::with_capacity(k);
        let mut total_us = 0u64;
        for &d in &dt_us {
            total_us = total_us.checked_add(d)?;
            cum_us.push(total_us);
        }
        if total_us == 0 {
            return None;
        }
        Some(Self {
            phase_us: phase_us % total_us,
            total_us,
            cum_us,
            dt_us,
            frames,
        })
    }

    /// Parse a raw `GlyphTable` entry into a `SpinnerSpec`, if valid.
    pub fn parse(raw: &str) -> Option<Self> {
        let body = raw.strip_prefix(SPINNER_PREFIX)?;
        let (phase_s, rest) = body.split_once(':')?;
        let (dt_s, frames_s) = rest.split_once(':')?;
        let phase_us: u64 = phase_s.parse().ok()?;
        let frames: Vec<String> = frames_s.split(SPINNER_PREFIX).map(str::to_owned).collect();
        let k = frames.len();
        if !(2..=MAX_PERIOD).contains(&k) {
            return None;
        }
        let dt_us: Vec<u64> = if dt_s.contains(',') {
            let parsed: Option<Vec<u64>> = dt_s.split(',').map(|s| s.parse().ok()).collect();
            let v = parsed?;
            if v.len() != k {
                return None;
            }
            v
        } else {
            let d: u64 = dt_s.parse().ok()?;
            vec![d; k]
        };
        let spec = Self::new(phase_us, dt_us, frames)?;
        if phase_us >= spec.total_us {
            return None;
        }
        Some(spec)
    }

    /// Encode this `SpinnerSpec` into its canonical `GlyphTable` wire string.
    pub fn encode(&self) -> String {
        let uniform = self.dt_us.iter().all(|&d| d == self.dt_us[0]);
        let mut out = format!("{SPINNER_PREFIX}{}:", self.phase_us);
        if uniform {
            out.push_str(&self.dt_us[0].to_string());
        } else {
            for (i, d) in self.dt_us.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&d.to_string());
            }
        }
        out.push(':');
        for (i, f) in self.frames.iter().enumerate() {
            if i > 0 {
                out.push(SPINNER_PREFIX);
            }
            out.push_str(f);
        }
        out
    }

    /// Construct a `SpinnerSpec` whose `frames[end_phase]` begins at `start_ns`.
    pub fn for_step_entry(
        start_ns: u64,
        end_phase: usize,
        dt_us: Vec<u64>,
        frames: Vec<String>,
    ) -> Option<Self> {
        let tmp = Self::new(0, dt_us, frames)?;
        let idx = end_phase % tmp.frames.len();
        let start_of_end = if idx == 0 { 0 } else { tmp.cum_us[idx - 1] };
        let total = u128::from(tmp.total_us);
        let t_mod = (u128::from(start_ns) / 1000) % total;
        let phase_us = ((u128::from(start_of_end) + total - t_mod) % total) as u64;
        Some(Self { phase_us, ..tmp })
    }

    /// Return a re-encoded definition shifted forward by `b0` beats for clipped exports.
    pub fn shift_clip_origin(&self, b0: u64) -> String {
        let total = u128::from(self.total_us);
        let shift_us = ((u128::from(b0) * u128::from(BEAT_NS)) / 1000) % total;
        let next = Self {
            phase_us: ((u128::from(self.phase_us) + shift_us) % total) as u64,
            total_us: self.total_us,
            cum_us: self.cum_us.clone(),
            dt_us: self.dt_us.clone(),
            frames: self.frames.clone(),
        };
        next.encode()
    }

    /// Active frame index at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn index_at(&self, elapsed_ns: u64) -> usize {
        let total_ns = u128::from(self.total_us) * 1000;
        let phase_ns = u128::from(self.phase_us) * 1000;
        let pos_ns = ((u128::from(elapsed_ns) % total_ns) + phase_ns) % total_ns;
        let pos_us = (pos_ns / 1000) as u64;
        self.cum_us
            .partition_point(|&c| c <= pos_us)
            .min(self.frames.len() - 1)
    }

    /// Resolve the displayed grapheme at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn resolve_at(&self, elapsed_ns: u64) -> &str {
        &self.frames[self.index_at(elapsed_ns)]
    }
}

/// If `raw` is a valid Spinner Glyph definition, shift its `phase_us` by `b0` beats.
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn shift_clip_entry(raw: &str, b0: u64) -> Option<String> {
    (b0 > 0 && raw.starts_with(SPINNER_PREFIX))
        .then(|| SpinnerSpec::parse(raw).map(|sp| sp.shift_clip_origin(b0)))
        .flatten()
}
