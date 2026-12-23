//! Search published changes. A closed logical line is independent of viewport
//! width, and spinner/timer churn collapses through the shared FNV-32 rules.
use super::{Hit, Scope, Sink, BEAT_NS};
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

pub(super) fn scan(origin: u64, archive: PinotArchive, s: Scope, sink: &mut impl Sink) -> Result<()> {
    let mut player = PinotPlayer::from_archive(archive);
    let region = s.row >= 0;
    let start = if region { s.center } else { s.start };
    let mut next = (start.saturating_sub(origin)) / BEAT_NS;
    let mut prev_head = 0;
    let mut tail = String::new();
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
            ..Default::default()
        };
        let dirty_min = player
            .archive
            .find_block((beat / u64::from(BLOCK_BEATS)) as u32)
            .and_then(|b| b.get_beat((beat % u64::from(BLOCK_BEATS)) as u16))
            .into_iter()
            .flat_map(|r| r.ops.iter())
            .filter_map(|op| match op {
                BeatOp::LogicalPatch { target_line_id, .. }
                | BeatOp::LogicalSplice { target_line_id, .. } => Some(*target_line_id as usize),
                BeatOp::LogicalReflow { op, .. } => Some(op.start_line as usize),
                _ => None,
            })
            .min()
            .unwrap_or(usize::MAX);
        let head = player.logical_head as usize;
        let from = prev_head.min(head).saturating_sub(1).min(dirty_min).min(head);
        for id in from..head {
            if id % 256 == 0 {
                sink.checkpoint()?;
            }
            let line = player
                .line_overlay
                .get(&id)
                .or_else(|| player.archive.logical.lines.get(id))
                .ok_or(Error::Corrupt)?;
            if line.truncated {
                continue;
            }
            let text = if id + 1 == head {
                line.text
                    .get(..player.logical_tail_bytes as usize)
                    .ok_or(Error::Corrupt)?
            } else {
                &line.text
            };
            if id + 1 != prev_head || text != tail {
                let row_hit = Hit {
                    line: id as u64 + 1,
                    ..hit
                };
                if region {
                    sink.add(row_hit, text.to_owned());
                } else {
                    logical_dedup.push(row_hit, text.to_owned(), None);
                    for (h, t) in logical_dedup.drain_settled(1) {
                        sink.add(h, t);
                    }
                }
            }
            if id + 1 == head {
                tail.clear();
                tail.push_str(text);
            }
        }
        prev_head = head;
        let grid = &player.spatial.grid;
        let alt = (player.spatial.flags & spatial_flags::ALT_SCREEN) != 0;
        let picture = dump_screen_text(grid, &player.glyphs);
        let rows = grid.rows as usize;
        spatial.resize_with(rows, String::new);
        if !region {
            if alt && alt_slots.len() < rows {
                alt_slots.resize(rows, None);
            }
            if !alt && inline_latest.len() > rows {
                inline_latest.truncate(rows);
            }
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
        for (h, t) in inline_latest.into_iter().flatten() {
            sink.add(h, t);
        }
    }
    Ok(())
}
