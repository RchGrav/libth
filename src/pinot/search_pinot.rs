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
    let mut out = String::new();
    for r in 0..screen.rows {
        let mut line = String::new();
        for c in 0..screen.cols {
            let gid = screen.get_cell(r, c)[L_GLYPH];
            if gid == 0 {
                line.push(' ');
            } else {
                line.push_str(glyphs.resolve(gid));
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
    let skip = usize::from(archive.logical.inherited_rows).min(archive.logical.lines.len());
    for line in &archive.logical.lines[skip..] {
        if !line.truncated {
            out.push_str(&line.text);
            out.push('\n');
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
    let mut hits = Vec::new();
    let skip = usize::from(archive.logical.inherited_rows).min(archive.logical.lines.len());
    for (idx, line) in archive.logical.lines[skip..].iter().enumerate() {
        if !line.truncated && !line.text.is_empty() && line.text.to_ascii_lowercase().contains(&needle) {
            hits.push(SearchHit {
                source: "logical",
                beat_or_row: (skip + idx) as u64,
                line: line.text.clone(),
            });
        }
    }
    let mut player = PinotPlayer::from_archive(archive.clone());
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
                        hits.push(SearchHit {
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
    Ok(hits)
}
