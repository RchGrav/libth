//! Incremental ANSI terminal diff renderer for `th::state::State` + HUD status bar.

use std::fmt::Write as _;

use crate::cell::{Cell, ROLE_CONTINUATION};
use crate::state::State;
use crate::style::{Color, Style, COLOR_DEFAULT, COLOR_INDEXED, COLOR_RGB};
use crate::Result;

/// Diffs successive `State` snapshots into minimal truecolor/indexed ANSI escape
/// sequences inside `?2026` synchronized-update brackets.
#[derive(Default)]
pub struct StateAnsiRenderer {
    prev_rows: u16,
    prev_cols: u16,
    prev_grid: Vec<Cell>,
    prev_hud: Option<String>,
    prev_cursor: Option<(u32, u32, bool, u8)>,
}

impl StateAnsiRenderer {
    pub fn reset(&mut self) {
        self.prev_rows = 0;
        self.prev_cols = 0;
        self.prev_grid.clear();
        self.prev_hud = None;
        self.prev_cursor = None;
    }

    pub fn render(
        &mut self,
        state: &State,
        term_rows: u16,
        term_cols: u16,
        hud: Option<&str>,
    ) -> Result<Vec<u8>> {
        let (scols, srows) = state.dims();
        let rows = term_rows.max(1);
        let cols = term_cols.max(1);
        let content_rows = if hud.is_some() && rows > 1 { rows - 1 } else { rows };
        let buf = state.active_buffer();

        let full = rows != self.prev_rows || cols != self.prev_cols;
        let total = usize::from(rows) * usize::from(cols);
        if full {
            self.prev_rows = rows;
            self.prev_cols = cols;
            self.prev_grid = vec![Cell::empty(); total];
            self.prev_hud = None;
            self.prev_cursor = None;
        }

        let mut out = String::with_capacity(1024);
        out.push_str("\x1b[?2026h\x1b[?25l");
        if full {
            out.push_str("\x1b[0m\x1b[2J");
        }

        let mut cur_style: Option<Style> = None;
        for r in 0..content_rows {
            let mut cur_c: Option<u16> = None;
            for c in 0..cols {
                let cell = if u32::from(r) < srows && u32::from(c) < scols {
                    state.cell(buf, u32::from(r), u32::from(c)).unwrap_or_else(|_| Cell::empty())
                } else {
                    Cell::empty()
                };
                let idx = usize::from(r) * usize::from(cols) + usize::from(c);
                if !full && self.prev_grid[idx] == cell {
                    continue;
                }
                self.prev_grid[idx] = cell.clone();
                if cell.role == ROLE_CONTINUATION {
                    continue;
                }
                if cur_c != Some(c) {
                    let _ = write!(out, "\x1b[{};{}H", r + 1, c + 1);
                }
                if cur_style != Some(cell.style) {
                    emit_style(&mut out, &cell.style);
                    cur_style = Some(cell.style);
                }
                if cell.text.is_empty() {
                    out.push(' ');
                    cur_c = Some(c + 1);
                } else {
                    out.push_str(&String::from_utf8_lossy(&cell.text));
                    cur_c = Some(c + u16::from(cell.width.max(1)));
                }
            }
        }

        if let Some(bar) = hud {
            if rows > 1 && (full || self.prev_hud.as_deref() != Some(bar)) {
                let _ = write!(out, "\x1b[{};1H\x1b[0;38;5;254;48;5;236m", rows);
                let mut count = 0usize;
                for ch in bar.chars() {
                    if count >= usize::from(cols) {
                        break;
                    }
                    out.push(ch);
                    count += 1;
                }
                while count < usize::from(cols) {
                    out.push(' ');
                    count += 1;
                }
                out.push_str("\x1b[0m");
                cur_style = None;
                self.prev_hud = Some(bar.to_owned());
            }
        } else if self.prev_hud.take().is_some() && rows > 1 {
            let _ = write!(out, "\x1b[{};1H\x1b[0m\x1b[2K", rows);
            cur_style = None;
        }

        if cur_style.is_some() {
            out.push_str("\x1b[0m");
        }

        let cur = state.cursor(buf).unwrap_or_default();
        let show_cur = cur.visible && cur.row < u32::from(content_rows) && cur.column < u32::from(cols);
        let cur_tuple = (cur.row, cur.column, show_cur, cur.shape);
        if show_cur {
            let ps = match cur.shape {
                1 => if cur.blink { 3 } else { 4 },
                2 => if cur.blink { 5 } else { 6 },
                _ => if cur.blink { 1 } else { 2 },
            };
            let _ = write!(out, "\x1b[{ps} q\x1b[{};{}H\x1b[?25h", cur.row + 1, cur.column + 1);
        }
        self.prev_cursor = Some(cur_tuple);
        out.push_str("\x1b[?2026l");
        Ok(out.into_bytes())
    }
}

fn emit_style(out: &mut String, s: &Style) {
    out.push_str("\x1b[0");
    if s.flags & 1 != 0 { out.push_str(";1"); }
    if s.flags & 2 != 0 { out.push_str(";2"); }
    if s.flags & 4 != 0 { out.push_str(";3"); }
    if s.flags & 8 != 0 { out.push_str(";5"); }
    if s.flags & 16 != 0 { out.push_str(";7"); }
    if s.flags & 32 != 0 { out.push_str(";8"); }
    if s.flags & 64 != 0 { out.push_str(";9"); }
    if s.underline != 0 { out.push_str(";4"); }
    emit_color(out, s.fg, true);
    emit_color(out, s.bg, false);
    out.push('m');
}

fn emit_color(out: &mut String, c: Color, fg: bool) {
    let base = if fg { 38 } else { 48 };
    match c.kind {
        COLOR_DEFAULT => {}
        COLOR_INDEXED => { let _ = write!(out, ";{base};5;{}", c.value & 0xff); }
        COLOR_RGB => {
            let r = (c.value >> 16) & 0xff;
            let g = (c.value >> 8) & 0xff;
            let b = c.value & 0xff;
            let _ = write!(out, ";{base};2;{r};{g};{b}");
        }
        _ => {}
    }
}

pub(super) fn extract_plain_lines(state: &State) -> Vec<String> {
    let (cols, rows) = state.dims();
    let buf = state.active_buffer();
    let mut lines = Vec::with_capacity(rows as usize);
    for r in 0..rows {
        let mut row = String::with_capacity(cols as usize);
        for c in 0..cols {
            if let Ok(cell) = state.cell(buf, r, c) {
                if cell.role == ROLE_CONTINUATION {
                    continue;
                }
                if cell.text.is_empty() {
                    row.push(' ');
                } else {
                    row.push_str(&String::from_utf8_lossy(&cell.text));
                }
            }
        }
        lines.push(row.trim_end().to_owned());
    }
    lines
}
