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

/// Case-insensitive full-text search across unwrapped `LOGICAL_ARENA` and spatial beats.
pub fn search_archive(archive: &PinotArchive, query: &str) -> Result<Vec<SearchHit>> {
    let needle = query.to_ascii_lowercase();
    let mut player = PinotPlayer::from_archive(archive.clone());
    let mut spatial_hits = Vec::new();
    let mut prev_matches: std::collections::HashSet<String> = std::collections::HashSet::new();
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let abs = base + u64::from(rec.beat_in_block);
            player.apply_forward(rec)?;
            if player.spatial.h_spatial == 0 {
                prev_matches.clear();
                continue;
            }
            let text = dump_screen_text(&player.spatial.grid, &player.glyphs);
            let mut cur_matches = std::collections::HashSet::new();
            for line in text.lines() {
                if !line.is_empty() && line.to_ascii_lowercase().contains(&needle) {
                    if !prev_matches.contains(line) && !cur_matches.contains(line) {
                        spatial_hits.push(SearchHit {
                            source: "spatial",
                            beat_or_row: abs,
                            line: line.to_owned(),
                        });
                    }
                    cur_matches.insert(line.to_owned());
                }
            }
            prev_matches = cur_matches;
        }
    }
    let mut hits = Vec::new();
    let total = (player.logical_head as usize).max(archive.logical.lines.len());
    let skip = usize::from(archive.logical.inherited_rows).min(total);
    for id in skip..total {
        if let Some(line) = player.get_line(id) {
            if !line.truncated && !line.text.is_empty() && line.text.to_ascii_lowercase().contains(&needle) {
                hits.push(SearchHit {
                    source: "logical",
                    beat_or_row: id as u64,
                    line: line.text.clone(),
                });
            }
        }
    }
    hits.extend(spatial_hits);
    Ok(hits)
}
