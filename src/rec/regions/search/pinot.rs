//! Search published changes. A closed logical line is independent of viewport
//! width, so repeated pictures of a fixed footer need no text reflow.
use super::{Hit, Scope, Sink, BEAT_NS};
use crate::{
    pinot::{
        archive::PinotArchive, block::BeatOp, player::PinotPlayer, search_pinot::dump_screen_text,
        Tick, BLOCK_BEATS,
    },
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
                sink.add(
                    Hit {
                        line: id as u64 + 1,
                        ..hit
                    },
                    text.to_owned(),
                );
            }
            if id + 1 == head {
                tail.clear();
                tail.push_str(text);
            }
        }
        prev_head = head;
        let grid = &player.spatial.grid;
        let picture = dump_screen_text(grid, &player.glyphs);
        spatial.resize_with(grid.rows as usize, String::new);
        for (i, text) in picture.lines().enumerate() {
            if spatial[i] != text {
                spatial[i].clear();
                spatial[i].push_str(text);
                sink.add(
                    Hit {
                        line: head as u64 + i as u64 + 1,
                        ..hit
                    },
                    text.into(),
                );
            }
        }
        if region {
            break;
        }
        next = beat + 1;
    }
    Ok(())
}
