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
        search_pinot::dump_screen_text,
        Tick, BLOCK_BEATS,
    },
    search::{dedup_profile, similar_dedup, Profile, SlidingDedup},
    Error, Result,
};

fn emit_logical<S: Sink>(
    region: bool,
    hit: Hit,
    end_at: u64,
    id: usize,
    text: &str,
    dedup: &mut SlidingDedup<(Hit, u64)>,
    sink: &mut S,
) {
    let row_hit = Hit {
        line: id as u64 + 1,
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

type SlotPrecompute = (Vec<Vec<u64>>, Vec<Option<u64>>, std::collections::HashMap<usize, Vec<u64>>, u64);

fn precompute_line_beats(origin: u64, archive: &PinotArchive, s: Scope) -> SlotPrecompute {
    let mut first_by_slot: Vec<Vec<u64>> = Vec::new();
    let mut prev_lh: Vec<usize> = Vec::new();
    let mut off_slot0: Vec<Option<u64>> = Vec::new();
    let mut patches0: std::collections::HashMap<usize, Vec<u64>> = std::collections::HashMap::new();
    let mut cleared_slot0 = 0usize;
    let mut cur_slot = 0usize;
    let mut term_rows = usize::from(archive.initial_rows.max(1));
    let mut last_ns = s.start;
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let t = origin.saturating_add((base + u64::from(rec.beat_in_block)).saturating_mul(BEAT_NS));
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
                    | BeatOp::LogicalSplice { target_line_id, .. } if cur_slot == 0 => {
                        patches0.entry(*target_line_id as usize).or_default().push(clamped);
                    }
                    BeatOp::LogicalTruncate { old_count, new_count, .. } if cur_slot == 0 => {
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
                (k.logical_line_head as usize, usize::from(k.spatial_h), k.spatial_flags)
            } else if let Some(d) = &rec.differential {
                (d.logical_line_head as usize, usize::from(d.spatial_h), d.spatial_flags)
            } else {
                (0, 0, 0)
            };
            if first_by_slot.len() <= cur_slot {
                first_by_slot.resize_with(cur_slot + 1, Vec::new);
                prev_lh.resize(cur_slot + 1, 0);
            }
            if lh > prev_lh[cur_slot] {
                first_by_slot[cur_slot].resize(lh, clamped);
                prev_lh[cur_slot] = lh;
            }
            if cur_slot == 0 && (sp_fl & spatial_flags::ALT_SCREEN) == 0 {
                let seen0 = prev_lh[0];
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
    (first_by_slot, off_slot0, patches0, last_ns)
}

pub(super) fn scan(origin: u64, archive: PinotArchive, s: Scope, sink: &mut impl Sink) -> Result<()> {
    let (_first_by_slot, off_slot0, patches0, last_active_ns) = if s.row < 0 {
        precompute_line_beats(origin, &archive, s)
    } else {
        (Vec::new(), Vec::new(), std::collections::HashMap::new(), s.start)
    };
    let line_end = |slot: usize, id: usize, start_at: u64| -> u64 {
        if slot != 0 {
            return start_at;
        }
        let scroll_off = off_slot0.get(id).copied().flatten().filter(|&t| t > start_at);
        let patch_off = patches0.get(&id).and_then(|v| v.iter().copied().find(|&t| t > start_at));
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
    let mut prev_alt = false;
    let mut spatial = Vec::<String>::new();
    let mut logical_dedup = SlidingDedup::<(Hit, u64)>::new(1);
    let mut alt_slots: Vec<Option<(Hit, u64, String, Profile)>> = Vec::new();
    let mut inline_latest: Vec<Option<(Hit, u64, String)>> = Vec::new();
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
        let mut final_op = 0u64;
        if !region {
            let sub_counts = player.beat_subbeat_unwind_counts(beat);
            let max_k = sub_counts.len();
            if max_k > 0 {
                final_op = (max_k + 1) as u64;
            }
            for (idx, k) in sub_counts.into_iter().enumerate() {
                sink.checkpoint()?;
                player.seek_beat_unwind(beat, k)?;
                let alt = (player.spatial.flags & spatial_flags::ALT_SCREEN) != 0;
                let head = player.logical_head as usize;
                let picture = dump_screen_text(&player.spatial.grid, &player.glyphs);
                let rows = player.spatial.grid.rows as usize;
                spatial.resize_with(rows, String::new);
                if alt && alt_slots.len() < rows {
                    alt_slots.resize(rows, None);
                }
                let hit = Hit {
                    at: time.max(s.start),
                    time,
                    op: (idx + 1) as u64,
                    ..Default::default()
                };
                for (i, text) in picture.lines().enumerate() {
                    if spatial[i] == text {
                        if alt && !text.is_empty() {
                            if let Some(slot) = alt_slots.get_mut(i).and_then(Option::as_mut) {
                                slot.1 = hit.at;
                            }
                        }
                        continue;
                    }
                    spatial[i].clear();
                    spatial[i].push_str(text);
                    let row_hit = Hit {
                        line: head as u64 + i as u64 + 1,
                        ..hit
                    };
                    if alt {
                        if text.is_empty() {
                            if let Some((old_hit, old_end, old_text, _)) = alt_slots[i].take() {
                                sink.add_span(old_hit, old_end, true, old_text);
                            }
                            continue;
                        }
                        let prof = dedup_profile(text);
                        if let Some((prev_hit, prev_end, prev_text, prev_prof)) = &mut alt_slots[i] {
                            if similar_dedup(prev_prof, prev_text, &prof, text) {
                                let start_at = prev_hit.at;
                                *prev_hit = Hit { at: start_at, ..row_hit };
                                *prev_end = row_hit.at;
                                prev_text.clear();
                                prev_text.push_str(text);
                                *prev_prof = prof;
                                continue;
                            }
                        }
                        if let Some((old_hit, old_end, old_text, _)) = alt_slots[i].take() {
                            sink.add_span(old_hit, old_end, true, old_text);
                        }
                        alt_slots[i] = Some((row_hit, row_hit.at, text.to_owned(), prof));
                    } else if !text.is_empty() {
                        logical_dedup.push((row_hit, row_hit.at), text.to_owned(), None);
                        for ((sh, end), st) in logical_dedup.drain_settled(1) {
                            sink.add_span(sh, end, false, st);
                        }
                    }
                }
            }
        }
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
                emit_logical(region, hit, hit.at, id, text.as_ref(), &mut logical_dedup, sink);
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
            if let Some(rec) = player
                .archive
                .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
                .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
            {
                let mut cur_slot = slot;
                for op in rec.ops.iter().rev() {
                    match op {
                        BeatOp::ThaltSwitch { delta } => { cur_slot ^= *delta as usize; }
                        BeatOp::LogicalReflow { op, .. } if cur_slot == slot => {
                            net_reflow += op.new_lines as isize - op.old_lines as isize;
                        }
                        BeatOp::LogicalPatch { target_line_id, .. }
                        | BeatOp::LogicalSplice { target_line_id, .. } if cur_slot == slot => {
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
                    emit_logical(region, hit, line_end(slot, id, hit.at), id, canon.as_ref(), &mut logical_dedup, sink);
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
                        emit_logical(region, hit, line_end(slot, id, hit.at), id, text.as_ref(), &mut logical_dedup, sink);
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
                emit_logical(region, hit, line_end(slot, id, hit.at), id, text.as_ref(), &mut logical_dedup, sink);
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
        let picture = dump_screen_text(grid, &player.glyphs);
        let rows = grid.rows as usize;
        if !region && prev_alt != alt {
            if alt {
                for (h, end, t) in inline_latest.drain(..).flatten() {
                    logical_dedup.push((h, end), t, None);
                    for ((sh, se), st) in logical_dedup.drain_settled(1) {
                        sink.add_span(sh, se, false, st);
                    }
                }
            } else {
                for (old_hit, old_end, old_text, _) in alt_slots.drain(..).flatten() {
                    sink.add_span(old_hit, old_end, true, old_text);
                }
            }
            spatial.clear();
            prev_alt = alt;
        }
        if !region && !alt && spatial.len() != rows {
            spatial.clear();
            inline_latest.clear();
        }
        spatial.resize_with(rows, String::new);
        if !region && alt && alt_slots.len() < rows {
            alt_slots.resize(rows, None);
        }
        for (i, text) in picture.lines().enumerate() {
            if spatial[i] == text {
                if !region && !text.is_empty() {
                    if alt {
                        if let Some(slot) = alt_slots.get_mut(i).and_then(Option::as_mut) {
                            slot.1 = hit.at;
                        }
                    } else if let Some(slot) = inline_latest.get_mut(i).and_then(Option::as_mut) {
                        slot.1 = hit.at;
                    }
                }
                continue;
            }
            spatial[i].clear();
            spatial[i].push_str(text);
            let row_hit = Hit {
                line: head as u64 + i as u64 + 1,
                ..hit
            };
            if region {
                sink.add(row_hit, text.into());
            } else if alt {
                if text.is_empty() {
                    if let Some((old_hit, old_end, old_text, _)) = alt_slots[i].take() {
                        sink.add_span(old_hit, old_end, true, old_text);
                    }
                    continue;
                }
                let prof = dedup_profile(text);
                if let Some((prev_hit, prev_end, prev_text, prev_prof)) = &mut alt_slots[i] {
                    if similar_dedup(prev_prof, prev_text, &prof, text) {
                        let start_at = prev_hit.at;
                        *prev_hit = Hit { at: start_at, ..row_hit };
                        *prev_end = row_hit.at;
                        prev_text.clear();
                        prev_text.push_str(text);
                        *prev_prof = prof;
                        continue;
                    }
                }
                if let Some((old_hit, old_end, old_text, _)) = alt_slots[i].take() {
                    sink.add_span(old_hit, old_end, true, old_text);
                }
                alt_slots[i] = Some((row_hit, row_hit.at, text.to_owned(), prof));
            } else if text.is_empty() {
                if let Some(slot) = inline_latest.get_mut(i) {
                    if let Some((old_hit, old_end, old_text)) = slot.take() {
                        logical_dedup.push((old_hit, old_end), old_text, None);
                    }
                }
            } else {
                if inline_latest.len() <= i {
                    inline_latest.resize(i + 1, None);
                }
                if let Some((old_hit, old_end, old_text)) = inline_latest[i].take() {
                    logical_dedup.push((old_hit, old_end), old_text, None);
                }
                inline_latest[i] = Some((row_hit, row_hit.at, text.to_owned()));
            }
        }
        if region {
            break;
        }
        next = beat + 1;
    }
    if !region {
        for (h, end, t) in inline_latest.into_iter().flatten() {
            logical_dedup.push((h, end), t, None);
        }
        for ((h, end), t) in logical_dedup.into_items() {
            sink.add_span(h, end, false, t);
        }
        let mut remaining_alt: Vec<(Hit, u64, String)> = alt_slots
            .into_iter()
            .flatten()
            .map(|(h, end, t, _)| (h, end, t))
            .collect();
        remaining_alt.sort_by_key(|(h, _, _)| (h.at, h.line));
        for (h, end, t) in remaining_alt {
            sink.add_span(h, end, true, t);
        }
    }
    Ok(())
}
