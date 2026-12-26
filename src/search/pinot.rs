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
    id: usize,
    text: &str,
    dedup: &mut SlidingDedup<Hit>,
    sink: &mut S,
) {
    let row_hit = Hit {
        line: id as u64 + 1,
        ..hit
    };
    if region {
        sink.add(row_hit, text.to_owned());
    } else {
        dedup.push(row_hit, text.to_owned(), None);
        for (h, t) in dedup.drain_settled(1) {
            sink.add(h, t);
        }
    }
}

pub(super) fn scan(origin: u64, archive: PinotArchive, s: Scope, sink: &mut impl Sink) -> Result<()> {
    let mut player = PinotPlayer::from_archive(archive);
    let region = s.row >= 0;
    let start = if region { s.center } else { s.start };
    let mut next = (start.saturating_sub(origin)) / BEAT_NS;
    let mut prev_heads = Vec::<usize>::new();
    let mut tails = Vec::<String>::new();
    let mut prev_alt = false;
    let mut spatial = Vec::<String>::new();
    let mut logical_dedup = SlidingDedup::<Hit>::new(1);
    let mut alt_slots: Vec<Option<(Hit, String, Profile)>> = Vec::new();
    let mut inline_latest: Vec<Option<(Hit, String)>> = Vec::new();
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
                            if let Some((old_hit, old_text, _)) = alt_slots[i].take() {
                                sink.add(old_hit, old_text);
                            }
                            continue;
                        }
                        let prof = dedup_profile(text);
                        if let Some((prev_hit, prev_text, prev_prof)) = &mut alt_slots[i] {
                            if similar_dedup(prev_prof, prev_text, &prof, text) {
                                *prev_hit = row_hit;
                                prev_text.clear();
                                prev_text.push_str(text);
                                *prev_prof = prof;
                                continue;
                            }
                        }
                        if let Some((old_hit, old_text, _)) = alt_slots[i].take() {
                            sink.add(old_hit, old_text);
                        }
                        alt_slots[i] = Some((row_hit, text.to_owned(), prof));
                    } else if !text.is_empty() {
                        logical_dedup.push(row_hit, text.to_owned(), None);
                        for (sh, st) in logical_dedup.drain_settled(1) {
                            sink.add(sh, st);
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
                emit_logical(region, hit, id, text.as_ref(), &mut logical_dedup, sink);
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
                    emit_logical(region, hit, id, canon.as_ref(), &mut logical_dedup, sink);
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
                        emit_logical(region, hit, id, text.as_ref(), &mut logical_dedup, sink);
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
                emit_logical(region, hit, id, text.as_ref(), &mut logical_dedup, sink);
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
        let picture = dump_screen_text(grid, &player.glyphs);
        let rows = grid.rows as usize;
        if !region && prev_alt != alt {
            if alt {
                for (h, t) in inline_latest.drain(..).flatten() {
                    logical_dedup.push(h, t, None);
                    for (sh, st) in logical_dedup.drain_settled(1) {
                        sink.add(sh, st);
                    }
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
                    if let Some((old_hit, old_text, _)) = alt_slots[i].take() {
                        sink.add(old_hit, old_text);
                    }
                    continue;
                }
                let prof = dedup_profile(text);
                if let Some((prev_hit, prev_text, prev_prof)) = &mut alt_slots[i] {
                    if similar_dedup(prev_prof, prev_text, &prof, text) {
                        *prev_hit = row_hit;
                        prev_text.clear();
                        prev_text.push_str(text);
                        *prev_prof = prof;
                        continue;
                    }
                }
                if let Some((old_hit, old_text, _)) = alt_slots[i].take() {
                    sink.add(old_hit, old_text);
                }
                alt_slots[i] = Some((row_hit, text.to_owned(), prof));
            } else if text.is_empty() {
                if let Some(slot) = inline_latest.get_mut(i) {
                    *slot = None;
                }
            } else {
                if inline_latest.len() <= i {
                    inline_latest.resize(i + 1, None);
                }
                inline_latest[i] = Some((row_hit, text.to_owned()));
            }
        }
        if region {
            break;
        }
        next = beat + 1;
    }
    if !region {
        for (h, t) in inline_latest.into_iter().flatten() {
            logical_dedup.push(h, t, None);
        }
        for (h, t) in logical_dedup.into_items() {
            sink.add(h, t);
        }
        let mut remaining_alt: Vec<(Hit, String)> = alt_slots
            .into_iter()
            .flatten()
            .map(|(h, t, _)| (h, t))
            .collect();
        remaining_alt.sort_by_key(|(h, _)| (h.at, h.line));
        for (h, t) in remaining_alt {
            sink.add(h, t);
        }
    }
    Ok(())
}
