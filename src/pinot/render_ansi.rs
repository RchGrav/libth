//! Incremental ANSI terminal renderer for Pinot `FrameState` + `GlyphTable`.

use super::color::{attr, color_to_rgb, decode_color, DecodedColor};
use super::glyphs::GlyphTable;
use super::layers::{FrameState, L_ATTR, L_BG, L_FG, L_GLYPH};
use std::fmt::Write as _;

/// Render a full `FrameState` into ANSI escape bytes inside `?2026` sync brackets.
pub fn render_frame_ansi(frame: &FrameState, glyphs: &GlyphTable, hud: Option<&str>) -> Vec<u8> {
    let screen = frame.current();
    let rows = screen.rows;
    let cols = screen.cols;
    let content_rows = if hud.is_some() && rows > 1 { rows - 1 } else { rows };
    let mut out = String::with_capacity(usize::from(rows) * usize::from(cols) * 2 + 64);
    out.push_str("\x1b[?2026h\x1b[?25l\x1b[0m\x1b[H");
    let mut last_fg = 0u32;
    let mut last_bg = 0u32;
    let mut last_attr = 0u32;
    for r in 0..content_rows {
        if r > 0 {
            let _ = write!(out, "\x1b[{};1H", r + 1);
        }
        for c in 0..cols {
            let cell = screen.get_cell(r, c);
            if (cell[L_ATTR] & attr::WIDE_TRAIL) != 0 {
                continue;
            }
            if cell[L_FG] != last_fg || cell[L_BG] != last_bg || (cell[L_ATTR] & 0xff) != last_attr {
                emit_style(&mut out, cell[L_FG], cell[L_BG], cell[L_ATTR]);
                last_fg = cell[L_FG];
                last_bg = cell[L_BG];
                last_attr = cell[L_ATTR] & 0xff;
            }
            let gid = cell[L_GLYPH];
            if gid == 0 {
                out.push(' ');
            } else {
                out.push_str(glyphs.resolve(gid));
            }
        }
    }
    if let Some(bar) = hud {
        if rows > 1 {
            let _ = write!(out, "\x1b[{rows};1H\x1b[0;38;5;254;48;5;236m");
            let mut n = 0usize;
            for ch in bar.chars() {
                if n >= usize::from(cols) {
                    break;
                }
                out.push(ch);
                n += 1;
            }
            while n < usize::from(cols) {
                out.push(' ');
                n += 1;
            }
            out.push_str("\x1b[0m");
        }
    } else if last_fg != 0 || last_bg != 0 || last_attr != 0 {
        out.push_str("\x1b[0m");
    }
    let cr = frame.cursor_row.saturating_add(1).min(content_rows.max(1));
    let cc = frame.cursor_col.saturating_add(1).min(cols.max(1));
    let _ = write!(out, "\x1b[{cr};{cc}H");
    if (frame.cursor_flags & 1) != 0 {
        out.push_str("\x1b[?25h");
    }
    out.push_str("\x1b[?2026l");
    out.into_bytes()
}

fn emit_style(out: &mut String, fg: u32, bg: u32, a: u32) {
    out.push_str("\x1b[0");
    if (a & attr::BOLD) != 0 { out.push_str(";1"); }
    if (a & attr::DIM) != 0 { out.push_str(";2"); }
    if (a & attr::ITALIC) != 0 { out.push_str(";3"); }
    if (a & attr::UNDERLINE) != 0 { out.push_str(";4"); }
    if (a & attr::REVERSE) != 0 { out.push_str(";7"); }
    if (a & attr::STRIKE) != 0 { out.push_str(";9"); }
    match decode_color(fg) {
        DecodedColor::Default => {}
        DecodedColor::Indexed(i) => { let _ = write!(out, ";38;5;{i}"); }
        DecodedColor::Rgb(r, g, b) => { let _ = write!(out, ";38;2;{r};{g};{b}"); }
    }
    match decode_color(bg) {
        DecodedColor::Default => {}
        DecodedColor::Indexed(i) => { let _ = write!(out, ";48;5;{i}"); }
        DecodedColor::Rgb(r, g, b) => { let _ = write!(out, ";48;2;{r};{g};{b}"); }
    }
    out.push('m');
    let _ = color_to_rgb(0);
}
