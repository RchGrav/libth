//! Ground-truth 2D terminal buffer and multi-mode Format 6 driver.
//!
//! Drives identical layout workloads through three paths:
//! 1. `AtomicRedraw`: full/dirty cell writes inside `begin_change..end_change`
//!    without a terminal scroll command.
//! 2. `ExplicitMoves`: full-width scrolls and changed cell writes.
//! 3. `AnsiBytes`: real VT/ANSI escape stream for live PTY or parser testing.

use std::io::Write;

use th::rec::recorder::{CellIn, Recorder};
use th::rec::{color_indexed, color_rgb};
use th::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveMode {
    AtomicRedraw,
    ExplicitMoves,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VCell {
    pub text: String,
    pub fg: u32,
    pub bg: u32,
    pub attr: u32,
    pub width: u8,
}

impl Default for VCell {
    fn default() -> Self {
        Self {
            text: String::new(),
            fg: 0,
            bg: 0,
            attr: 0,
            width: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub id: u16,
    pub top: u16,
    pub bottom: u16,
    pub left: u16,
    pub right: u16,
}

impl Rect {
    pub fn height(self) -> usize {
        usize::from(self.bottom - self.top) + 1
    }

    pub fn width(self) -> usize {
        usize::from(self.right - self.left) + 1
    }

    pub fn is_full_width(self, cols: u16) -> bool {
        self.left == 0 && self.right + 1 == cols
    }
}

/// Expected snapshot at the end of one recorded beat, including expected
/// terminal history under each wheel target.
#[derive(Clone)]
pub struct BeatExpectation {
    pub label: &'static str,
    pub time_ns: u64,
    pub rows: u16,
    pub cols: u16,
    pub cells: Vec<VCell>,
    pub terminal: bool,
    /// Wheel target and expected displaced rows, in order.
    pub wheel_checks: Vec<(Rect, Vec<String>)>,
}

pub struct VirtualScreen {
    pub rows: u16,
    pub cols: u16,
    pub cells: Vec<VCell>,
    pub prev_sent: Vec<VCell>,
    pub cursor: (u16, u16),
    pub hybrid: bool,
    pub mouse_mode: bool,
    pub agent_mode: bool,
}

impl VirtualScreen {
    pub fn new(rows: u16, cols: u16) -> Self {
        let n = usize::from(rows) * usize::from(cols);
        Self {
            rows,
            cols,
            cells: vec![VCell::default(); n],
            prev_sent: vec![VCell::default(); n],
            cursor: (0, 0),
            hybrid: false,
            mouse_mode: false,
            agent_mode: true,
        }
    }

    pub fn idx(&self, r: u16, c: u16) -> usize {
        usize::from(r) * usize::from(self.cols) + usize::from(c)
    }

    pub fn clear_rect(&mut self, top: u16, bottom: u16, left: u16, right: u16, bg: u32) {
        for r in top..=bottom.min(self.rows - 1) {
            for c in left..=right.min(self.cols - 1) {
                let i = self.idx(r, c);
                self.cells[i] = VCell {
                    bg,
                    ..VCell::default()
                };
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn put_text(
        &mut self,
        row: u16,
        left: u16,
        right: u16,
        text: &str,
        fg: u32,
        bg: u32,
        attr: u32,
    ) {
        if row >= self.rows || left >= self.cols {
            return;
        }
        let max_col = right.min(self.cols - 1);
        for c in left..=max_col {
            let i = self.idx(row, c);
            self.cells[i] = VCell {
                bg,
                ..VCell::default()
            };
        }
        let mut col = left;
        for ch in text.chars() {
            let w: u16 = if is_wide(ch) { 2 } else { 1 };
            if col + w - 1 > max_col {
                break;
            }
            let i = self.idx(row, col);
            if ch == ' ' {
                self.cells[i] = VCell {
                    bg,
                    ..VCell::default()
                };
            } else {
                let mut cell_attr = attr;
                if w == 2 {
                    cell_attr |= 2 << 12;
                }
                self.cells[i] = VCell {
                    text: ch.to_string(),
                    fg,
                    bg,
                    attr: cell_attr,
                    width: w as u8,
                };
                if w == 2 {
                    let i2 = self.idx(row, col + 1);
                    self.cells[i2] = VCell {
                        text: String::new(),
                        fg: 0,
                        bg,
                        attr: 0,
                        width: 0,
                    };
                }
            }
            col += w;
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let mut next = vec![VCell::default(); usize::from(rows) * usize::from(cols)];
        let mut next_prev = vec![VCell::default(); usize::from(rows) * usize::from(cols)];
        for r in 0..rows.min(self.rows) {
            for c in 0..cols.min(self.cols) {
                let oi = usize::from(r) * usize::from(self.cols) + usize::from(c);
                let ni = usize::from(r) * usize::from(cols) + usize::from(c);
                next[ni] = self.cells[oi].clone();
                next_prev[ni] = self.prev_sent[oi].clone();
            }
        }
        self.rows = rows;
        self.cols = cols;
        self.cells = next;
        self.prev_sent = next_prev;
        self.cursor = (self.cursor.0.min(rows - 1), self.cursor.1.min(cols - 1));
    }

    pub fn emit_metadata(&self, rec: &mut Recorder, now_ns: u64, title: &str) -> Result<()> {
        let flags = (u8::from(self.hybrid) << 6)
            | u8::from(self.agent_mode)
            | (u8::from(self.mouse_mode) << 1)
            | 4;
        let mut extra = vec![0, b'B', b'M', b'6', b'T', flags];
        extra.extend_from_slice(title.as_bytes());
        rec.extra(now_ns, &extra)
    }

    /// Commits current `self.cells` diff to `rec` as an atomic redraw (`begin_change..end_change`).
    pub fn flush_atomic(&mut self, rec: &mut Recorder, now_ns: u64, title: &str) -> Result<()> {
        rec.begin_change();
        for r in 0..self.rows {
            let start = self.idx(r, 0);
            let end = start + usize::from(self.cols);
            if self.cells[start..end] != self.prev_sent[start..end] {
                write_vcell_row(rec, now_ns, r, 0, &self.cells[start..end])?;
                self.prev_sent[start..end].clone_from_slice(&self.cells[start..end]);
            }
        }
        self.emit_metadata(rec, now_ns, title)?;
        rec.cursor(now_ns, self.cursor.0, self.cursor.1)?;
        rec.try_end_change()?;
        Ok(())
    }

    /// Scrolls `rect` by `k` rows (`k > 0` up, `k < 0` down) in explicit mode,
    /// Use scroll rows only for full width. Other changes use cell writes.
    pub fn apply_explicit_scroll(
        &mut self,
        rec: &mut Recorder,
        now_ns: u64,
        rect: Rect,
        k: i32,
        wraps: Option<u64>,
    ) -> Result<()> {
        if k == 0 {
            return Ok(());
        }
        if rect.is_full_width(self.cols) {
            rec.scroll_rows(now_ns, rect.top, rect.bottom, k, wraps)?;
            let m = k.unsigned_abs() as u16;
            if k > 0 {
                for r in rect.top..=(rect.bottom - m) {
                    for c in 0..self.cols {
                        let dst = self.idx(r, c);
                        let src = self.idx(r + m, c);
                        self.prev_sent[dst] = self.prev_sent[src].clone();
                    }
                }
                for r in (rect.bottom - m + 1)..=rect.bottom {
                    for c in 0..self.cols {
                        let dst = self.idx(r, c);
                        self.prev_sent[dst] = VCell::default();
                    }
                }
            } else {
                for r in ((rect.top + m)..=rect.bottom).rev() {
                    for c in 0..self.cols {
                        let dst = self.idx(r, c);
                        let src = self.idx(r - m, c);
                        self.prev_sent[dst] = self.prev_sent[src].clone();
                    }
                }
                for r in rect.top..(rect.top + m) {
                    for c in 0..self.cols {
                        let dst = self.idx(r, c);
                        self.prev_sent[dst] = VCell::default();
                    }
                }
            }
        }
        Ok(())
    }

    /// Writes ANSI escape sequences rendering the current `cells` frame to `out`.
    pub fn write_ansi_frame(&self, out: &mut dyn Write, sync_update: bool) -> std::io::Result<()> {
        if sync_update {
            out.write_all(b"\x1b[?2026h")?;
        }
        for r in 0..self.rows {
            write!(out, "\x1b[{};1H\x1b[0m", r + 1)?;
            for c in 0..self.cols {
                let cell = &self.cells[self.idx(r, c)];
                if cell.width == 0 {
                    continue;
                }
                write_ansi_sgr(out, cell)?;
                if cell.text.is_empty() {
                    out.write_all(b" ")?;
                } else {
                    out.write_all(cell.text.as_bytes())?;
                }
            }
        }
        write!(
            out,
            "\x1b[0m\x1b[{};{}H",
            self.cursor.0 + 1,
            self.cursor.1 + 1
        )?;
        if sync_update {
            out.write_all(b"\x1b[?2026l")?;
        }
        out.flush()
    }
}

pub fn write_vcell_row(
    rec: &mut Recorder,
    now_ns: u64,
    row: u16,
    col: u16,
    slice: &[VCell],
) -> Result<()> {
    let inputs: Vec<CellIn<'_>> = slice
        .iter()
        .map(|vc| CellIn {
            text: vc.text.as_bytes(),
            fg: vc.fg,
            bg: vc.bg,
            attr: vc.attr,
            underline_color: 0,
            link: 0,
        })
        .collect();
    rec.write(now_ns, row, col, &inputs)?;
    Ok(())
}

fn is_wide(ch: char) -> bool {
    let u = ch as u32;
    (0x1100..=0x115f).contains(&u)
        || (0x2e80..=0xa4cf).contains(&u)
        || (0xac00..=0xd7a3).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xff01..=0xff60).contains(&u)
        || (0x1f300..=0x1faff).contains(&u)
}

fn write_ansi_sgr(out: &mut dyn Write, c: &VCell) -> std::io::Result<()> {
    out.write_all(b"\x1b[0")?;
    if c.attr & 1 != 0 {
        out.write_all(b";1")?;
    }
    if c.attr & 2 != 0 {
        out.write_all(b";2")?;
    }
    if c.attr & 16 != 0 {
        out.write_all(b";7")?;
    }
    if c.fg >= 257 {
        let rgb = c.fg - 257;
        write!(
            out,
            ";38;2;{};{};{}",
            (rgb >> 16) & 255,
            (rgb >> 8) & 255,
            rgb & 255
        )?;
    } else if c.fg >= 1 {
        write!(out, ";38;5;{}", c.fg - 1)?;
    }
    if c.bg >= 257 {
        let rgb = c.bg - 257;
        write!(
            out,
            ";48;2;{};{};{}",
            (rgb >> 16) & 255,
            (rgb >> 8) & 255,
            rgb & 255
        )?;
    } else if c.bg >= 1 {
        write!(out, ";48;5;{}", c.bg - 1)?;
    }
    out.write_all(b"m")
}

pub fn pal(i: u8) -> u32 {
    color_indexed(i)
}

pub fn rgb(r: u8, g: u8, b: u8) -> u32 {
    color_rgb(r, g, b)
}
