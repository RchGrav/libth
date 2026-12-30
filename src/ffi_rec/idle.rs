//! IdleSkip changes automatic playback only. Timestamps and seeks remain absolute.
use super::th_play;
use crate::{Error, Result, BEAT_NS};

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

/// Compositor variant. At a cold boundary take an ordinary transport step,
/// then let the async loader prepare the next neighborhood.
#[cfg(all(unix, not(target_arch = "wasm32")))]
#[no_mangle]
pub unsafe extern "C" fn th_play_idle_resident(
    p: *mut th_play,
    at: u64,
    target: u64,
    low: u64,
    high: u64,
    threshold: u16,
) -> u64 {
    let Some(p) = p.as_mut() else { return target };
    advance(at, target, low, high, threshold, |ns| {
        if !p.0.resident(ns, 0) {
            return Err(Error::NotFound);
        }
        p.0.idle_neighbors(ns, &mut None)
    })
    .unwrap_or(target)
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[no_mangle]
pub unsafe extern "C" fn th_play_idle_target(
    p: *mut th_play,
    at: u64,
    target: u64,
    low: u64,
    high: u64,
    threshold: u16,
) -> u64 {
    let Some(p) = p.as_mut() else { return target };
    let mut probe = None;
    advance(at, target, low, high, threshold, |ns| p.0.idle_neighbors(ns, &mut probe)).unwrap_or(target)
}
