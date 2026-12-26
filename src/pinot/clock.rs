//! Accumulate wall time in units of 1/(128 * 10^9) playback ticks.
//! A transport switch settles the old rate first, preserving the fraction.
use super::{Speed, Tick};

const SCALE: u128 = 128 * 1_000_000_000;

pub struct PlaybackClock {
    units: u128,
    origin_ns: u64,
    rate: Option<(Speed, bool)>,
}

impl PlaybackClock {
    pub fn new(position: Tick, now_ns: u64) -> Self {
        Self { units: u128::from(position.raw()) * SCALE, origin_ns: now_ns, rate: None }
    }

    pub fn set_rate(&mut self, now_ns: u64, speed: Option<Speed>, reverse: bool) {
        self.units = self.at(now_ns);
        self.origin_ns = now_ns;
        self.rate = speed.map(|s| (s, reverse));
    }

    fn at(&self, now_ns: u64) -> u128 {
        let Some((speed, reverse)) = self.rate else { return self.units };
        let elapsed = u128::from(now_ns.saturating_sub(self.origin_ns));
        let delta = (elapsed * 256) << (speed.shift() + 7);
        if reverse { self.units.saturating_sub(delta) }
        else { (self.units + delta).min(u128::from(u64::MAX) * SCALE) }
    }

    pub fn position(&self, now_ns: u64) -> Tick {
        Tick((self.at(now_ns) / SCALE) as u64)
    }

    /// Continuous elapsed playback time in nanoseconds without 16-tick quantization.
    pub fn elapsed_ns(&self, now_ns: u64) -> u64 {
        ((self.at(now_ns) * u128::from(super::SUBBEAT_NS)) / SCALE) as u64
    }

    /// Count the midpoint events reached within the current fractional tick.
    pub fn ordinal(&self, now_ns: u64, count: u64) -> u64 {
        let fraction = self.at(now_ns) % SCALE;
        ((u128::from(count) * fraction + SCALE / 2) / SCALE) as u64
    }
}
