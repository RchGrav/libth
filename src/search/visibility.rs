//! Compute how long logical hits stay visible in this recording window.
use super::{spatial_flags, BeatOp, PinotArchive, Scope, BEAT_NS, BLOCK_BEATS};

type SlotPrecompute = (
    Vec<Option<u64>>,
    std::collections::HashMap<usize, Vec<u64>>,
    u64,
);

pub(super) fn precompute_line_beats(
    origin: u64,
    archive: &PinotArchive,
    s: Scope,
) -> SlotPrecompute {
    let mut seen0 = 0usize;
    let mut off_slot0: Vec<Option<u64>> = Vec::new();
    let mut patches0: std::collections::HashMap<usize, Vec<u64>> = std::collections::HashMap::new();
    let mut cleared_slot0 = 0usize;
    let mut cur_slot = 0usize;
    let mut term_rows = usize::from(archive.initial_rows.max(1));
    let mut last_ns = s.start;
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let t = origin
                .saturating_add((base + u64::from(rec.beat_in_block)).saturating_mul(BEAT_NS));
            if t > s.end {
                break;
            }
            if let Some(kf) = &rec.keyframe {
                cur_slot = kf.active_thalt as usize;
                if kf.term_rows > 0 {
                    term_rows = usize::from(kf.term_rows);
                }
            }
            let clamped = t.max(s.start);
            for op in &rec.ops {
                match op {
                    BeatOp::ThaltSwitch { delta } => cur_slot ^= *delta as usize,
                    BeatOp::SpatialResize { new_term_rows, .. } if *new_term_rows > 0 => {
                        term_rows = usize::from(*new_term_rows);
                    }
                    BeatOp::LogicalPatch { target_line_id, .. }
                    | BeatOp::LogicalSplice { target_line_id, .. }
                        if cur_slot == 0 =>
                    {
                        patches0
                            .entry(*target_line_id as usize)
                            .or_default()
                            .push(clamped);
                    }
                    BeatOp::LogicalTruncate {
                        old_count,
                        new_count,
                        ..
                    } if cur_slot == 0 => {
                        let old_c = *old_count as usize;
                        let new_c = (*new_count as usize).min(old_c);
                        if off_slot0.len() < old_c {
                            off_slot0.resize(old_c, None);
                        }
                        for slot_off in &mut off_slot0[new_c..old_c] {
                            if slot_off.is_none() {
                                *slot_off = Some(clamped);
                            }
                        }
                    }
                    _ => {}
                }
            }
            let (lh, sp_h, sp_fl) = if let Some(k) = &rec.keyframe {
                (
                    k.logical_line_head as usize,
                    usize::from(k.spatial_h),
                    k.spatial_flags,
                )
            } else if let Some(d) = &rec.differential {
                (
                    d.logical_line_head as usize,
                    usize::from(d.spatial_h),
                    d.spatial_flags,
                )
            } else {
                (0, 0, 0)
            };
            if cur_slot == 0 {
                seen0 = seen0.max(lh);
            }
            if cur_slot == 0 && (sp_fl & spatial_flags::ALT_SCREEN) == 0 {
                if off_slot0.len() < seen0 {
                    off_slot0.resize(seen0, None);
                }
                let min_vis = lh.saturating_sub(term_rows.saturating_sub(sp_h)).min(seen0);
                while cleared_slot0 < min_vis {
                    if off_slot0[cleared_slot0].is_none() {
                        off_slot0[cleared_slot0] = Some(clamped);
                    }
                    cleared_slot0 += 1;
                }
                for slot_off in off_slot0.iter_mut().take(seen0).skip(lh) {
                    if slot_off.is_none() {
                        *slot_off = Some(clamped);
                    }
                }
            }
            if t >= s.start {
                last_ns = last_ns.max(t);
            }
        }
    }
    (off_slot0, patches0, last_ns)
}
