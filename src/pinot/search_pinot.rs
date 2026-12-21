//! Plain-text extraction (`--cat`) and full-text search across Pinot live beats
//! and `PRIMARY_HISTORY` scrollback rows (used by `PINBIN01` and `CTRL_EXPORT`).

use super::archive::PinotArchive;
use super::glyphs::GlyphTable;
use super::layers::{FrameState, RowData, L_GLYPH};
use super::player::PinotPlayer;
use super::BLOCK_BEATS;
use crate::Result;

/// One search match returned by `search_archive`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub source: &'static str,
    pub beat_or_row: u64,
    pub line: String,
}

/// Dump a single `FrameState` screen to plain UTF-8 lines (trimming trailing spaces).
pub fn dump_screen_text(frame: &FrameState, glyphs: &GlyphTable) -> String {
    let screen = frame.current();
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

/// Dump a `RowData` entry against a `GlyphTable`.
pub fn dump_row_text(row: &RowData, glyphs: &GlyphTable) -> String {
    let mut line = String::new();
    for c in 0..usize::from(row.cols) {
        let gid = row.glyph_at(c);
        if gid == 0 {
            line.push(' ');
        } else {
            line.push_str(glyphs.resolve(gid));
        }
    }
    line.trim_end().to_owned()
}

/// Dump all `PRIMARY_HISTORY` rows followed by the final frame screen.
pub fn cat_archive(archive: &PinotArchive) -> Result<String> {
    let mut player = PinotPlayer::from_archive(archive.clone());
    let mut out = String::new();
    let mut seen_glyphs = GlyphTable::new();
    for blk in &archive.blocks {
        for rec in &blk.records {
            player.apply_forward(rec)?;
            seen_glyphs = player.glyphs.clone();
        }
    }
    let skip = usize::from(archive.scrollback.inherited_rows).min(archive.scrollback.primary_rows.len());
    for (_, row) in &archive.scrollback.primary_rows[skip..] {
        let line = dump_row_text(row, &seen_glyphs);
        if !line.is_empty() {
            out.push_str(&line);
            out.push('\n');
        }
    }
    let tail = dump_screen_text(&player.frame, &player.glyphs);
    out.push_str(&tail);
    Ok(out)
}

/// Full-text case-insensitive search across `PRIMARY_HISTORY` and every active beat.
pub fn search_archive(archive: &PinotArchive, query: &str) -> Result<Vec<SearchHit>> {
    let needle = query.to_ascii_lowercase();
    let mut hits = Vec::new();
    let mut player = PinotPlayer::from_archive(archive.clone());
    for blk in &archive.blocks {
        let base = u64::from(blk.block_index) * u64::from(BLOCK_BEATS);
        for rec in &blk.records {
            let abs = base + u64::from(rec.beat_in_block);
            player.apply_forward(rec)?;
            let text = dump_screen_text(&player.frame, &player.glyphs);
            for line in text.lines() {
                if !line.is_empty()
                    && line.to_ascii_lowercase().contains(&needle)
                    && !hits.iter().any(|h: &SearchHit| h.source == "beat" && h.line == line)
                {
                    hits.push(SearchHit {
                        source: "beat",
                        beat_or_row: abs,
                        line: line.to_owned(),
                    });
                }
            }
        }
    }
    let skip = usize::from(archive.scrollback.inherited_rows).min(archive.scrollback.primary_rows.len());
    for (idx, (_, row)) in archive.scrollback.primary_rows[skip..].iter().enumerate() {
        let line = dump_row_text(row, &player.glyphs);
        if !line.is_empty() && line.to_ascii_lowercase().contains(&needle) {
            hits.push(SearchHit {
                source: "history",
                beat_or_row: idx as u64,
                line,
            });
        }
    }
    Ok(hits)
}
