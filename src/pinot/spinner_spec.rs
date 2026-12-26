//! Temporal Spinner Glyph specification and exact `1024`-interval (`Q10`)
//! phase arithmetic.
//!
//! Wire format inside a fixed slot of `GlyphTable` (`id >= 96`):
//! `"\x1f{rate}:{phase_q10}:{frame_0}\x1f{frame_1}\x1f...\x1f{frame_{K-1}}"`
//! where:
//! - `{rate}` is `"{steps_num}"` when `beat_den == 1`, or `"{steps_num}/{beat_den}"`.
//! - `phase_q10` is in `0 .. K * 1024` (`1024` sub-step intervals per frame).
//! - `2 <= K <= 32`, `steps_num >= 1`, `beat_den >= 1`.
//!
//! During playback, the active frame is evaluated purely from continuous
//! absolute playback time `elapsed_ns`, identically to cursor blinking.

use super::BEAT_NS;

pub const SPINNER_PREFIX: char = '\x1f';
pub const MAX_PERIOD: usize = 32;
pub const PHASE_Q10: u32 = 1024;

/// Decoded temporal Spinner Glyph definition living inside a `GlyphTable` slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpinnerSpec {
    pub steps_num: u32,
    pub beat_den: u32,
    pub phase_q10: u32,
    pub frames: Vec<String>,
}

impl SpinnerSpec {
    /// Parse a raw `GlyphTable` entry into a `SpinnerSpec`, if valid.
    pub fn parse(raw: &str) -> Option<Self> {
        let body = raw.strip_prefix(SPINNER_PREFIX)?;
        let (rate_s, rest) = body.split_once(':')?;
        let (phase_s, frames_s) = rest.split_once(':')?;
        let (steps_num, beat_den): (u32, u32) = match rate_s.split_once('/') {
            Some((n, d)) => (n.parse().ok()?, d.parse().ok()?),
            None => (rate_s.parse().ok()?, 1),
        };
        if steps_num == 0 || beat_den == 0 {
            return None;
        }
        let phase_q10: u32 = phase_s.parse().ok()?;
        let frames: Vec<String> = frames_s.split(SPINNER_PREFIX).map(str::to_owned).collect();
        let k = frames.len();
        if !(2..=MAX_PERIOD).contains(&k)
            || phase_q10 >= (k as u32).saturating_mul(PHASE_Q10)
            || frames.iter().any(String::is_empty)
            || frames.iter().all(|f| f == &frames[0])
        {
            return None;
        }
        Some(Self {
            steps_num,
            beat_den,
            phase_q10,
            frames,
        })
    }

    /// Encode this `SpinnerSpec` into its canonical `GlyphTable` wire string.
    pub fn encode(&self) -> String {
        let mut out = if self.beat_den == 1 {
            format!("{SPINNER_PREFIX}{}:{}:", self.steps_num, self.phase_q10)
        } else {
            format!(
                "{SPINNER_PREFIX}{}/{}:{}:",
                self.steps_num, self.beat_den, self.phase_q10
            )
        };
        for (i, f) in self.frames.iter().enumerate() {
            if i > 0 {
                out.push(SPINNER_PREFIX);
            }
            out.push_str(f);
        }
        out
    }

    /// Compute `phase_q10` so the cell lands on `frames[end_phase]` at
    /// `(beat + 1) * BEAT_NS`, and for `1/1` cross-beat waves preserves the
    /// cell's intra-beat `onset_q10` transition fraction (`1..1024`).
    pub fn phase_q10_for_end(
        beat: u64,
        steps_num: u32,
        beat_den: u32,
        frames_len: usize,
        end_phase: usize,
        onset_q10: u16,
    ) -> u32 {
        let k = frames_len as u128;
        let q = u128::from(PHASE_Q10);
        let p_q10 = k * q;
        let den_ns = u128::from(beat_den) * u128::from(BEAT_NS);
        if steps_num == 1 && beat_den == 1 && onset_q10 < 1024 {
            let adv_start = ((u128::from(beat) % k) * q) % p_q10;
            (((end_phase as u128 % k) * q + p_q10 * 2 - adv_start - u128::from(onset_q10)) % p_q10)
                as u32
        } else {
            let end_ns = u128::from(beat.saturating_add(1)) * u128::from(BEAT_NS);
            let adv_end = (((end_ns % (k * den_ns)) * u128::from(steps_num) * q) / den_ns) % p_q10;
            (((end_phase as u128 % k) * q + p_q10 - adv_end) % p_q10) as u32
        }
    }

    /// Return a re-encoded definition shifted forward by `b0` beats for clipped exports.
    pub fn shift_clip_origin(&self, b0: u64) -> String {
        let k = self.frames.len() as u128;
        let q = u128::from(PHASE_Q10);
        let p_q10 = k * q;
        let den = u128::from(self.beat_den);
        let shift_q10 = (((u128::from(b0) % (k * den)) * u128::from(self.steps_num) * q) / den)
            % p_q10;
        let next = Self {
            steps_num: self.steps_num,
            beat_den: self.beat_den,
            phase_q10: ((u128::from(self.phase_q10) + shift_q10) % p_q10) as u32,
            frames: self.frames.clone(),
        };
        next.encode()
    }

    /// Active frame index at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn index_at(&self, elapsed_ns: u64) -> usize {
        let k = self.frames.len() as u128;
        let q = u128::from(PHASE_Q10);
        let p_q10 = k * q;
        let den_ns = u128::from(self.beat_den) * u128::from(BEAT_NS);
        let t_mod = u128::from(elapsed_ns) % (k * den_ns);
        let adv_q10 = (t_mod * u128::from(self.steps_num) * q) / den_ns;
        let pos_q10 = (u128::from(self.phase_q10) + adv_q10) % p_q10;
        (pos_q10 >> 10) as usize
    }

    /// Resolve the displayed grapheme at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn resolve_at(&self, elapsed_ns: u64) -> &str {
        &self.frames[self.index_at(elapsed_ns)]
    }
}

/// If `raw` is a valid Spinner Glyph definition, shift its `phase_q10` by `b0` beats.
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn shift_clip_entry(raw: &str, b0: u64) -> Option<String> {
    (b0 > 0 && raw.starts_with(SPINNER_PREFIX))
        .then(|| SpinnerSpec::parse(raw).map(|sp| sp.shift_clip_origin(b0)))
        .flatten()
}
