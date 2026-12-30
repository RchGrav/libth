//! Search published changes. A closed logical line is independent of viewport
//! width, and spinner/timer churn collapses through the shared FNV-32 rules.
use super::scan::{Hit, Scope, Sink};
use crate::BEAT_NS;
use crate::{
    pinot::{
        archive::PinotArchive,
        block::BeatOp,
        layers::spatial_flags,
        player::PinotPlayer,
        Tick, BLOCK_BEATS,
    },
    search::SlidingDedup,
    Error, Result,
};

#[path = "pinot_spatial.rs"]
pub(crate) mod pinot_spatial;
use pinot_spatial::{beat_touches_spatial, SpatialTracker};

#[path = "visibility.rs"]
mod visibility;
use visibility::precompute_line_beats;

fn emit_logical<S: Sink>(
    region: bool,
    hit: Hit,
    end_at: u64,
    id: u64,
    text: &str,
    dedup: &mut SlidingDedup<(Hit, u64)>,
    sink: &mut S,
) {
    let row_hit = Hit {
        line: id + 1,
        ..hit
    };
    if region {
        sink.add(row_hit, text.to_owned());
    } else {
        dedup.push((row_hit, end_at.max(row_hit.at)), text.to_owned(), None);
        for ((h, end), t) in dedup.drain_settled(1) {
            sink.add_span(h, end, false, t);
        }
    }
}

pub(super) fn scan(
    origin: u64,
    archive: PinotArchive,
    line_base: u64,
    s: Scope,
    sink: &mut impl Sink,
) -> Result<()> {
    let (off_slot0, patches0, last_active_ns) = if s.row < 0 {
        precompute_line_beats(origin, &archive, s)
    } else {
        (Vec::new(), std::collections::HashMap::new(), s.start)
    };
    let line_end = |slot: usize, id: usize, start_at: u64| -> u64 {
        if slot != 0 {
            return start_at;
        }
        let scroll_off = off_slot0.get(id).copied().flatten().filter(|&t| t > start_at);
        let patch_off = patches0
            .get(&id)
            .and_then(|v| v.iter().copied().find(|&t| t > start_at));
        let off_t = match (scroll_off, patch_off) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        off_t.map_or_else(
            || last_active_ns.max(start_at),
            |t| t.saturating_sub(BEAT_NS).max(start_at),
        )
    };
    let mut player = PinotPlayer::from_archive(archive);
    let region = s.row >= 0;
    let start = if region { s.center } else { s.start };
    let mut next = (start.saturating_sub(origin)) / BEAT_NS;
    let mut prev_heads = Vec::<usize>::new();
    let mut tails = Vec::<String>::new();
    if !region && next > 0 {
        if let Some(before) = player.prev_active_beat(next - 1) {
            player.step_to(Tick::from_beat(before))?;
            let slot = player.active_thalt as usize;
            prev_heads.resize(slot + 1, 0);
            tails.resize_with(slot + 1, String::new);
            prev_heads[slot] = player.logical_head as usize;
            if let Some(id) = prev_heads[slot].checked_sub(1) {
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    tails[slot].push_str(
                        line.text
                            .get(..player.logical_tail_bytes as usize)
                            .ok_or(Error::Corrupt)?,
                    );
                }
            }
        }
    }
    let mut tracker = SpatialTracker::new();
    let mut logical_dedup = SlidingDedup::<(Hit, u64)>::new(1);
    loop {
        let beat = if region {
            next
        } else if let Some(b) = player.next_active_beat(next) {
            b
        } else {
            break;
        };
        let time = origin.saturating_add(beat.saturating_mul(BEAT_NS));
        if time > s.end {
            break;
        }
        sink.checkpoint()?;
        let has_subbeats = !region
            && player
                .archive
                .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
                .is_some_and(|r| r.ops.iter().any(|op| matches!(op, BeatOp::SubBeat(_))));
        let final_op = if has_subbeats {
            tracker.scan_subbeats(
                &mut player,
                beat,
                time,
                s.start,
                line_base,
                &mut logical_dedup,
                sink,
            )?
        } else {
            0
        };
        player.step_to(Tick::from_beat(beat))?;
        if region {
            let view = player.compose_native();
            sink.bounds([
                0,
                0,
                view.screen.rows.saturating_sub(1),
                view.screen.cols.saturating_sub(1),
            ]);
        }
        let hit = Hit {
            at: time.max(s.start),
            time,
            op: final_op,
            ..Default::default()
        };
        let head = player.logical_head as usize;
        let rec_info = if region {
            None
        } else {
            player
                .archive
                .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
        };
        let spatial_touched =
            region || beat_touches_spatial(rec_info, tracker.prev_dims, tracker.prev_alt);
        let dict_changed = rec_info
            .is_none_or(|r| r.is_keyframe() || !r.glyph_adds.is_empty() || r.glyphs.is_some());

        if region {
            for id in 0..head {
                if id % 256 == 0 {
                    sink.checkpoint()?;
                }
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if line.truncated {
                    continue;
                }
                let text: std::borrow::Cow<'_, str> = if id + 1 == head {
                    std::borrow::Cow::Borrowed(
                        line.text
                            .get(..player.logical_tail_bytes as usize)
                            .ok_or(Error::Corrupt)?,
                    )
                } else {
                    line.canonical_text()
                };
                emit_logical(
                    region,
                    hit,
                    hit.at,
                    line_base + id as u64,
                    text.as_ref(),
                    &mut logical_dedup,
                    sink,
                );
            }
        } else {
            let slot = player.active_thalt as usize;
            if prev_heads.len() <= slot {
                prev_heads.resize(slot + 1, 0);
                tails.resize_with(slot + 1, String::new);
            }
            let mut prev_head = prev_heads[slot];
            let tail = &mut tails[slot];
            let mut net_reflow = 0isize;
            let mut patched_ids = Vec::<usize>::new();
            if let Some(rec) = rec_info {
                let mut cur_slot = slot;
                for op in rec.ops.iter().rev() {
                    match op {
                        BeatOp::ThaltSwitch { delta } => cur_slot ^= *delta as usize,
                        BeatOp::LogicalReflow { op, .. } if cur_slot == slot => {
                            net_reflow += op.new_lines as isize - op.old_lines as isize;
                        }
                        BeatOp::LogicalPatch { target_line_id, .. }
                        | BeatOp::LogicalSplice { target_line_id, .. }
                            if cur_slot == slot =>
                        {
                            patched_ids.push(*target_line_id as usize);
                        }
                        _ => {}
                    }
                }
            }
            if net_reflow != 0 && prev_head > 0 {
                prev_head = (prev_head as isize + net_reflow).clamp(0, head as isize) as usize;
            }
            let patch_limit = prev_head.min(head).saturating_sub(1);
            patched_ids.sort_unstable();
            patched_ids.dedup();
            for id in patched_ids.into_iter().filter(|&id| id < patch_limit) {
                sink.checkpoint()?;
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    let canon = line.canonical_text();
                    emit_logical(
                        region,
                        hit,
                        line_end(slot, id, hit.at),
                        line_base + id as u64,
                        canon.as_ref(),
                        &mut logical_dedup,
                        sink,
                    );
                }
            }
            if prev_head > 0 && prev_head <= head {
                let id = prev_head - 1;
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    let text: std::borrow::Cow<'_, str> = if id + 1 == head {
                        std::borrow::Cow::Borrowed(
                            line.text
                                .get(..player.logical_tail_bytes as usize)
                                .ok_or(Error::Corrupt)?,
                        )
                    } else {
                        line.canonical_text()
                    };
                    if text.as_ref() != tail.as_str() {
                        emit_logical(
                            region,
                            hit,
                            line_end(slot, id, hit.at),
                            line_base + id as u64,
                            text.as_ref(),
                            &mut logical_dedup,
                            sink,
                        );
                    }
                }
            }
            for id in prev_head.min(head)..head {
                if id % 256 == 0 {
                    sink.checkpoint()?;
                }
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if line.truncated {
                    continue;
                }
                let text: std::borrow::Cow<'_, str> = if id + 1 == head {
                    std::borrow::Cow::Borrowed(
                        line.text
                            .get(..player.logical_tail_bytes as usize)
                            .ok_or(Error::Corrupt)?,
                    )
                } else {
                    line.canonical_text()
                };
                emit_logical(
                    region,
                    hit,
                    line_end(slot, id, hit.at),
                    line_base + id as u64,
                    text.as_ref(),
                    &mut logical_dedup,
                    sink,
                );
            }
            tail.clear();
            if head > 0 {
                let id = head - 1;
                let line = player.get_line(id).ok_or(Error::Corrupt)?;
                if !line.truncated {
                    let text = line
                        .text
                        .get(..player.logical_tail_bytes as usize)
                        .ok_or(Error::Corrupt)?;
                    tail.push_str(text);
                }
            }
            prev_heads[slot] = head;
        }

        let grid = &player.spatial.grid;
        let alt = (player.spatial.flags & spatial_flags::ALT_SCREEN) != 0;
        if !region {
            sink.active_beat(hit.at, alt);
        }
        tracker.scan_beat(
            region,
            spatial_touched,
            dict_changed,
            has_subbeats,
            grid,
            &player.glyphs,
            alt,
            head,
            line_base,
            hit,
            &mut logical_dedup,
            sink,
        );
        if region {
            break;
        }
        next = beat + 1;
    }
    if !region {
        tracker.flush(logical_dedup, sink);
    }
    Ok(())
}
