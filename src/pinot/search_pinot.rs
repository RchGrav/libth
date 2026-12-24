//! Plain-text extraction (`--cat`) and full-text search across Pinot v2.0
//! `LOGICAL_ARENA` unwrapped lines and active `SPATIAL_ARENA` beats.

use super::archive::PinotArchive;
use super::compose::ComposedView;
use super::glyphs::GlyphTable;
use super::layers::{Screen, L_GLYPH};
use super::player::PinotPlayer;
use super::BLOCK_BEATS;
use crate::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub source: &'static str,
    pub beat_or_row: u64,
    pub line: String,
}

/// Dump a single `Screen` grid to plain UTF-8 lines (trimming trailing spaces).
pub fn dump_screen_text(screen: &Screen, glyphs: &GlyphTable) -> String {
    screen_text(screen,|_,id|glyphs.resolve(id))
}

pub(super) fn screen_text<'a>(screen:&Screen,resolve:impl Fn(u16,u32)->&'a str)->String {
    let mut out = String::new();
    for r in 0..screen.rows {
        let mut line = String::new();
        for c in 0..screen.cols {
            let cell = screen.get_cell(r,c);
            if cell[3] & super::color::attr::WIDE_TRAIL != 0 { continue; }
            let gid = cell[L_GLYPH];
            if gid == 0 {
                line.push(' ');
            } else {
                line.push_str(resolve(r,gid));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// Dump a `ComposedView` to plain UTF-8 lines.
pub fn dump_view_text(view: &ComposedView, glyphs: &GlyphTable) -> String {
    dump_screen_text(&view.screen, glyphs)
}

/// Dump all active unwrapped `LOGICAL_ARENA` lines (skipping `inherited_rows`)
/// followed by the final `SPATIAL_ARENA` grid.
pub fn cat_archive(archive: &PinotArchive) -> Result<String> {
    let mut player = PinotPlayer::from_archive(archive.clone());
    for blk in &archive.blocks {
        for rec in &blk.records {
            player.apply_forward(rec)?;
        }
    }
    let mut out = String::new();
    let total = (player.logical_head as usize).max(archive.logical.lines.len());
    let skip = usize::from(archive.logical.inherited_rows).min(total);
    for id in skip..total {
        if let Some(line) = player.get_line(id) {
            if !line.truncated {
                out.push_str(&line.text);
                out.push('\n');
            }
        }
    }
    if player.spatial.h_spatial > 0 {
        out.push_str(&dump_screen_text(&player.spatial.grid, &player.glyphs));
    }
    Ok(out)
}

/// Case-insensitive, color-stripped full-text search across unwrapped
/// `LOGICAL_ARENA` and spinner-coalesced `SPATIAL_ARENA` beats.
pub fn search_archive(archive: &PinotArchive, query: &str) -> Result<Vec<SearchHit>> {
    use crate::search_dedup::SlidingDedup;

    let needle = query.to_lowercase();
    let mut player = PinotPlayer::from_archive(archive.clone());
    let mut spatial_dedup = SlidingDedup::<u64>::new(3);
    let mut spatial_prev: Vec<String> = Vec::new();
    let mut inline_latest: Vec<Option<(u64, String)>> = Vec::new();
    let flush_inline = |inline: &mut Vec<Option<(u64, String)>>, dedup: &mut SlidingDedup<u64>| {
        for slot in inline.iter_mut() {
            if let Some((beat, text)) = slot.take() {
                dedup.push(beat, text, None);
            }
        }
    };
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let abs = base + u64::from(rec.beat_in_block);
            player.apply_forward(rec)?;
            let alt = (player.spatial.flags & super::layers::spatial_flags::ALT_SCREEN) != 0;
            if player.spatial.h_spatial == 0 {
                if !alt {
                    inline_latest.clear();
                }
                spatial_dedup.clear_all_rows();
                spatial_prev.clear();
                continue;
            }
            if alt {
                flush_inline(&mut inline_latest, &mut spatial_dedup);
            }
            let text = dump_screen_text(&player.spatial.grid, &player.glyphs);
            let rows = player.spatial.grid.rows as usize;
            if spatial_prev.len() != rows {
                spatial_prev.resize_with(rows, String::new);
            }
            if !alt && inline_latest.len() > rows {
                inline_latest.truncate(rows);
            }
            for (r, line) in text.lines().enumerate() {
                let line = line.trim_end();
                if r >= spatial_prev.len() {
                    break;
                }
                if spatial_prev[r] == line {
                    continue;
                }
                spatial_prev[r].clear();
                spatial_prev[r].push_str(line);
                if line.is_empty() {
                    if alt {
                        spatial_dedup.clear_row(r as u32);
                    } else if let Some(slot) = inline_latest.get_mut(r) {
                        *slot = None;
                    }
                    continue;
                }
                if alt {
                    spatial_dedup.push(abs, line.to_owned(), Some(r as u32));
                } else {
                    if inline_latest.len() <= r {
                        inline_latest.resize(r + 1, None);
                    }
                    inline_latest[r] = Some((abs, line.to_owned()));
                }
            }
        }
    }
    flush_inline(&mut inline_latest, &mut spatial_dedup);

    let mut logical_dedup = SlidingDedup::<u64>::new(3);
    for slot in (0..player.thalt_slot_count()).rev() {
        let total = player.thalt_slot_len(slot);
        let skip = if slot == 0 {
            usize::from(archive.logical.inherited_rows).min(total)
        } else {
            0
        };
        for id in skip..total {
            if let Some(line) = player.get_thalt_line(slot, id) {
                if !line.truncated {
                    let canon = line.canonical_text();
                    if !canon.is_empty() {
                        logical_dedup.push(id as u64, canon.into_owned(), None);
                    }
                }
            }
        }
    }
    let mut hits: Vec<SearchHit> = logical_dedup
        .into_items()
        .into_iter()
        .filter(|(_, line)| line.to_lowercase().contains(&needle))
        .map(|(beat_or_row, line)| SearchHit {
            source: "logical",
            beat_or_row,
            line,
        })
        .collect();
    hits.extend(
        spatial_dedup
            .into_items()
            .into_iter()
            .filter(|(_, line)| line.to_lowercase().contains(&needle))
            .map(|(beat_or_row, line)| SearchHit {
                source: "spatial",
                beat_or_row,
                line,
            }),
    );
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::search_archive;
    use crate::pinot::{recorder::PinotRecorder, vt::PinotVt, Codec};

    #[test]
    fn search_archive_collapses_alt_screen_spinners_and_folds_unicode_case() {
        let frames = ['⠋', '⠙', '⠹', '⠸', '⠼'];
        let mut rec = PinotRecorder::new(6, 80, Codec::Stored);
        let mut vt = PinotVt::new(6, 80);
        vt.feed(&mut rec, b"\x1b[?1049h\x1b[2J");
        for beat in 0..50u64 {
            let sp = frames[(beat as usize) % frames.len()];
            let secs = beat / 10;
            let s = format!(
                "\x1b[1;1H\x1b[3{}m{sp} Dyn\x1b[3{}mamic UI über task running {secs}s\x1b[0m\x1b[K",
                1 + (beat % 6),
                2 + (beat % 5)
            );
            vt.feed(&mut rec, s.as_bytes());
            if vt.on_beat_boundary(&mut rec) {
                rec.commit_beat(beat);
            }
        }
        let arch = rec.finish();
        let hits = search_archive(&arch, "DYNAMIC UI ÜBER").unwrap();
        assert_eq!(hits.len(), 1, "expected 1 collapsed spinner hit, got {hits:?}");
        assert_eq!(hits[0].beat_or_row, 49);
        assert!(hits[0].line.contains("4s"), "got {:?}", hits[0].line);
    }

    #[test]
    fn search_archive_indexes_canonical_tails_and_all_thalt_buffers() {
        let mut rec = PinotRecorder::new(24, 120, Codec::Stored);
        let mut vt = PinotVt::new(24, 120);
        let ed3_frame = |cols: usize, lines: &[String]| -> Vec<u8> {
            let rule = "─".repeat(cols);
            let mut b = Vec::from(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h".as_slice());
            for l in lines {
                b.extend_from_slice(format!("{l}\r\n").as_bytes());
            }
            b.extend_from_slice(
                format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc\x1b[2A\r\x1b[2C\x1b[?2026l")
                    .as_bytes(),
            );
            b
        };
        let mut wide: Vec<String> = (0..25)
            .map(|i| format!("conv message {i:02} anchors session state"))
            .collect();
        wide.push("The rain in Spain falls mainly on the plain".to_owned());
        let mut narrow = wide.clone();
        *narrow.last_mut().unwrap() = "The rain in Spain ...".to_owned();
        let mut verbose = Vec::new();
        for (i, l) in wide.iter().enumerate() {
            verbose.push(l.clone());
            verbose.push(format!("  VERBOSE_TRACE_TOKEN_99 line {i:02}"));
        }
        let init = format!(
            "{}\r\nStatus\r\n{}\r\n> \r\n{}\r\nesc\x1b[2A\r\x1b[2C",
            wide.join("\r\n"),
            "─".repeat(120),
            "─".repeat(120)
        );
        let mut beat = 0u64;
        let mut step = |bytes: &[u8], resize: Option<(u16, u16)>| {
            if let Some((r, c)) = resize {
                vt.on_resize(&mut rec, r, c);
            }
            vt.feed(&mut rec, bytes);
            if vt.on_beat_boundary(&mut rec) {
                rec.commit_beat(beat);
                beat += 1;
            }
        };
        step(init.as_bytes(), None);
        step(&ed3_frame(40, &narrow), Some((24, 40)));
        step(&ed3_frame(120, &verbose), Some((24, 120)));
        step(&ed3_frame(40, &narrow), Some((24, 40)));
        let arch = rec.finish();
        let tail_hits = search_archive(&arch, "falls mainly on the plain").unwrap();
        assert!(
            tail_hits.iter().any(|h| h.source == "logical"),
            "expected concealed canonical tail hit, got {tail_hits:?}"
        );
        let verbose_hits = search_archive(&arch, "VERBOSE_TRACE_TOKEN_99").unwrap();
        assert!(
            verbose_hits.iter().any(|h| h.source == "logical"),
            "expected inactive thalt verbose hit, got {verbose_hits:?}"
        );
    }
}
