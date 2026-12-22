//! IdleSkip changes automatic playback only. Timestamps and seeks remain absolute.
use super::*;

impl Recording {
    fn activity_at(&mut self, start: u64) -> Result<&[u16]> {
        self.fetch(start)?;
        self.chunk(start).ok_or(Error::NotFound)?.activity()
    }

    // Locate surrounding changes without stepping empty beats. At a chunk
    // boundary, the first move can be much later than the chunk's start.
    fn neighbors(&mut self, at: u64) -> Result<(Option<u64>, Option<u64>)> {
        let i = self.entries.partition_point(|e| e.start_ns <= at);
        let j = self.live.partition_point(|c| c.start_ns <= at);
        let start = |n: usize| {
            if n < self.entries.len() {
                Some(self.entries[n].start_ns)
            } else {
                self.live.get(n - self.entries.len()).map(|c| c.start_ns)
            }
            .filter(|&s| self.selected(s))
        };
        let n = i + j;
        let current = n.checked_sub(1).and_then(start);
        let prior = n.checked_sub(2).and_then(start);
        let next = start(n);
        let (mut left, mut right) = (None, None);
        if let Some(s) = current {
            let list = self.activity_at(s)?;
            let instant = |b: &u16| s.saturating_add(u64::from(*b) * BEAT_NS);
            let split = list.partition_point(|b| instant(b) <= at);
            left = list[..split].last().map(instant);
            right = list.get(split).map(instant);
            if left.is_none() {
                if let Some(p) = prior {
                    left = self
                        .activity_at(p)?
                        .last()
                        .map(|&b| p.saturating_add(u64::from(b) * BEAT_NS));
                }
            }
        }
        if right.is_none() {
            if let Some(s) = next {
                right = self
                    .activity_at(s)?
                    .first()
                    .map(|&b| s.saturating_add(u64::from(b) * BEAT_NS));
            }
        }
        Ok((left, right))
    }

    /// Remove all empty beats between updates farther apart than the threshold.
    /// Spend the unconsumed part of the playback step on the far side of a gap.
    pub fn idle_target(&mut self, at: u64, target: u64, low: u64, high: u64, threshold: u16) -> Result<u64> {
        advance(at, target, low, high, threshold, |ns| self.neighbors(ns))
    }
}

fn advance(
    mut at: u64,
    target: u64,
    low: u64,
    high: u64,
    threshold: u16,
    mut neighbors: impl FnMut(u64) -> Result<(Option<u64>, Option<u64>)>,
) -> Result<u64> {
    if threshold == 0 || at == target || !(low..=high).contains(&at) {
        return Ok(target);
    }
    let reverse = target < at;
    let limit = u64::from(threshold) * BEAT_NS;
    let mut remaining = at.abs_diff(target);
    while remaining > 0 && if reverse { at > low } else { at < high } {
        let (left, right) = neighbors(at - u64::from(reverse))?;
        let start = left.unwrap_or(low).max(low);
        let end = right.unwrap_or(high).min(high);
        let gap = end.saturating_sub(start) > limit;
        let kept = if gap {
            left.map_or(low, |l| l.saturating_add(BEAT_NS).max(low)).min(end)
        } else {
            end
        };
        let old = at;
        if reverse {
            at = at.min(kept);
            let step = remaining.min(at.saturating_sub(start));
            at -= step;
            remaining -= step;
        } else {
            let step = remaining.min(kept.saturating_sub(at));
            at += step;
            remaining -= step;
            if at >= kept {
                at = end;
            }
        }
        if at == old {
            return Err(Error::Corrupt);
        }
    }
    Ok(at)
}

/// # Safety
/// A non-null pointer must be an exclusive live playback handle for this call.
#[cfg(all(unix, not(target_arch = "wasm32")))]
#[no_mangle]
pub unsafe extern "C" fn th_play_idle_target(
    p: *mut crate::ffi_rec::th_play,
    at: u64,
    target: u64,
    low: u64,
    high: u64,
    threshold: u16,
) -> u64 {
    let Some(p) = p.as_mut() else { return target };
    use crate::ffi_rec::th_play;
    match p {
        th_play::Stored(v) => v.recording.idle_target(at, target, low, high, threshold),
        th_play::Pinot(n) => advance(at, target, low, high, threshold, |ns| Ok(n.neighbors(ns))),
    }
    .unwrap_or(target)
}
