//! A small terminal: it turns the bytes a program writes into the changes
//! a recorder wants, in the order they happen.
//!
//! It knows the sequences that ordinary programs use: text, cursor moves,
//! erasing, inserting and deleting, scrolling regions, colors and styles,
//! the alternate screen, and the cursor's look. It is an example, not a
//! complete terminal.

use th::rec::recorder::{CellIn, Recorder};
use th::rec::{color_indexed, color_rgb};
use unicode_width::UnicodeWidthChar;
use vte::{Params, Perform};

const WIDTH_SHIFT: u32 = 12;
const UNDERLINE_SHIFT: u32 = 8;

/// One cell: a character with its combining marks, and how it looks.
#[derive(Clone, Copy, Default, PartialEq)]
struct Cell {
    len: u8,
    text: [u8; 15],
    fg: u32,
    bg: u32,
    attr: u32,
    underline_color: u32,
}

#[derive(Clone, Copy, Default)]
struct Pen {
    fg: u32,
    bg: u32,
    /// The eight style flags, and the underline type above them.
    attr: u32,
    underline_color: u32,
}

pub struct Term {
    rows: u16,
    cols: u16,
    grids: [Vec<Cell>; 2],
    alternate: bool,
    row: u16,
    col: u16,
    /// The last column was written: the next character starts a new row.
    wrap_next: bool,
    pen: Pen,
    top: u16,
    bottom: u16,
    saved: [(u16, u16, Pen); 2],
    /// 1 shown, 2 blinks, and the shape in the next two bits.
    cursor_flags: u8,
    last: Option<char>,
    pub mouse_mask: u8,
    pub bracketed_paste: bool,
    pub sync_update: bool,
    pub title: Vec<u8>,
}

/// The terminal with the recorder it reports to, for one run of bytes.
pub struct Feed<'a> {
    pub term: &'a mut Term,
    pub rec: &'a mut Recorder,
    pub now_ns: u64,
}

impl Term {
    pub fn new(rows: u16, cols: u16) -> Term {
        let cells = vec![Cell::default(); usize::from(rows) * usize::from(cols)];
        Term {
            rows, cols, grids: [cells.clone(), cells], alternate: false, row: 0, col: 0,
            wrap_next: false, pen: Pen::default(), top: 0, bottom: rows - 1,
            saved: [(0, 0, Pen::default()); 2], cursor_flags: 1, last: None,
            mouse_mask: 0, bracketed_paste: false, sync_update: false, title: Vec::new(),
        }
    }
}

impl Feed<'_> {
    fn grid(&mut self) -> &mut Vec<Cell> {
        &mut self.term.grids[usize::from(self.term.alternate)]
    }

    fn at(&self, row: u16, col: u16) -> usize {
        usize::from(row) * usize::from(self.term.cols) + usize::from(col)
    }

    /// An erased cell keeps the background color in use.
    fn blank(&self) -> Cell {
        Cell { bg: self.term.pen.bg, ..Cell::default() }
    }

    /// Reports columns `from..to` of a row. The recorder drops what did
    /// not change.
    fn report(&mut self, row: u16, from: u16, to: u16) {
        let (a, b) = (self.at(row, from), self.at(row, to));
        let grid = &self.term.grids[usize::from(self.term.alternate)];
        let cells: Vec<CellIn> = grid[a..b].iter().map(|c| CellIn { text: &c.text[..usize::from(c.len)], fg: c.fg, bg: c.bg, attr: c.attr, underline_color: c.underline_color, link: 0 }).collect();
        self.rec.write(self.now_ns, row, from, &cells).expect("inside the screen");
    }

    fn erase(&mut self, row: u16, from: u16, to: u16) {
        let (a, b, blank) = (self.at(row, from), self.at(row, to), self.blank());
        self.grid()[a..b].fill(blank);
        self.report(row, from, to);
    }

    /// Moves rows `top..=bottom` up by `k`, or down when `k` is negative.
    fn scroll(&mut self, top: u16, bottom: u16, k: i32) {
        let span = i32::from(bottom - top) + 1;
        let k = k.clamp(-span, span);
        if k == 0 {
            return;
        }
        self.rec.scroll(self.now_ns, top, bottom, k).expect("inside the screen");
        let (a, b, blank) = (self.at(top, 0), self.at(bottom, 0) + usize::from(self.term.cols), self.blank());
        let n = k.unsigned_abs() as usize * usize::from(self.term.cols);
        let region = &mut self.grid()[a..b];
        let len = region.len();
        let fresh = if k > 0 {
            region.copy_within(n.., 0);
            len - n..len
        } else {
            region.copy_within(..len - n, n);
            0..n
        };
        region[fresh].fill(blank);
        if blank != Cell::default() {
            let rows = k.unsigned_abs() as u16;
            let first = if k > 0 { bottom + 1 - rows } else { top };
            for row in first..first + rows {
                self.report(row, 0, self.term.cols);
            }
        }
    }

    fn index(&mut self) {
        if self.term.row == self.term.bottom {
            self.scroll(self.term.top, self.term.bottom, 1);
        } else if self.term.row + 1 < self.term.rows {
            self.term.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.term.row == self.term.top {
            self.scroll(self.term.top, self.term.bottom, -1);
        } else if self.term.row > 0 {
            self.term.row -= 1;
        }
    }

    fn go(&mut self, row: u16, col: u16) {
        self.term.row = row.min(self.term.rows - 1);
        self.term.col = col.min(self.term.cols - 1);
        self.term.wrap_next = false;
    }

    fn put(&mut self, c: char) {
        let width = c.width().unwrap_or(0) as u16;
        let mut utf8 = [0u8; 4];
        let bytes = c.encode_utf8(&mut utf8).as_bytes();
        if width == 0 {
            // A combining mark joins the character before it.
            let col = if self.term.wrap_next { self.term.col } else { self.term.col.saturating_sub(1) };
            let i = self.at(self.term.row, col);
            let cell = &mut self.grid()[i];
            let len = usize::from(cell.len);
            if len > 0 && len + bytes.len() <= cell.text.len() {
                cell.text[len..len + bytes.len()].copy_from_slice(bytes);
                cell.len += bytes.len() as u8;
                self.report(self.term.row, col, col + 1);
            }
            return;
        }
        if self.term.wrap_next || self.term.col + width > self.term.cols {
            self.term.col = 0;
            self.term.wrap_next = false;
            self.index();
        }
        let pen = self.term.pen;
        let mut cell = Cell { len: bytes.len() as u8, fg: pen.fg, bg: pen.bg, attr: pen.attr | u32::from(width) << WIDTH_SHIFT, underline_color: pen.underline_color, ..Cell::default() };
        cell.text[..bytes.len()].copy_from_slice(bytes);
        let (row, col) = (self.term.row, self.term.col);
        let i = self.at(row, col);
        self.grid()[i] = cell;
        if width == 2 {
            // The second half of a wide character: no text, no width.
            self.grid()[i + 1] = Cell { fg: pen.fg, bg: pen.bg, attr: pen.attr, underline_color: pen.underline_color, ..Cell::default() };
        }
        self.report(row, col, col + width);
        self.term.last = Some(c);
        if col + width >= self.term.cols {
            self.term.col = self.term.cols - 1;
            self.term.wrap_next = true;
        } else {
            self.term.col = col + width;
        }
    }

    fn screen(&mut self, alternate: bool, clear: bool) {
        if self.term.alternate == alternate {
            return;
        }
        let i = usize::from(self.term.alternate);
        self.term.saved[i] = (self.term.row, self.term.col, self.term.pen);
        self.term.alternate = alternate;
        self.rec.screen(self.now_ns, alternate).expect("a screen");
        if alternate && clear {
            for row in 0..self.term.rows {
                self.erase(row, 0, self.term.cols);
            }
        }
        if !alternate {
            let (row, col, pen) = self.term.saved[0];
            self.term.pen = pen;
            self.go(row, col);
        }
        (self.term.top, self.term.bottom) = (0, self.term.rows - 1);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let t = &mut *self.term;
        for grid in &mut t.grids {
            let mut next = vec![Cell::default(); usize::from(rows) * usize::from(cols)];
            for row in 0..usize::from(rows.min(t.rows)) {
                let n = usize::from(cols.min(t.cols));
                next[row * usize::from(cols)..][..n].copy_from_slice(&grid[row * usize::from(t.cols)..][..n]);
            }
            *grid = next;
        }
        (t.rows, t.cols, t.top, t.bottom, t.wrap_next) = (rows, cols, 0, rows - 1, false);
        (t.row, t.col) = (t.row.min(rows - 1), t.col.min(cols - 1));
        self.rec.resize(self.now_ns, rows, cols).expect("a size");
    }

    /// Call after each run of bytes: tells the recorder where the cursor
    /// rests and how it looks.
    pub fn settle(&mut self) {
        self.rec.cursor(self.now_ns, self.term.row, self.term.col).expect("inside the screen");
        self.rec.cursor_flags(self.now_ns, self.term.cursor_flags).expect("flags");
    }

    fn style(&mut self, params: &Params) {
        let groups: Vec<&[u16]> = params.iter().collect();
        let pen = &mut self.term.pen;
        let mut i = 0;
        // A color after 38, 48 or 58: `5;n` or `2;r;g;b`, with ; or : between.
        let color = |i: &mut usize| -> Option<u32> {
            let own = groups[*i];
            let rest: Vec<u16> = if own.len() > 1 {
                own[1..].to_vec()
            } else {
                let rest: Vec<u16> = groups[*i + 1..].iter().take(4).map(|g| g[0]).collect();
                *i += match rest.first() {
                    Some(5) => 2,
                    Some(2) => 4,
                    _ => 0,
                };
                rest
            };
            match rest.as_slice() {
                [5, n, ..] => Some(color_indexed(*n as u8)),
                [2, rgb @ ..] if rgb.len() >= 3 => {
                    let rgb = &rgb[rgb.len() - 3..];
                    Some(color_rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
                }
                _ => None,
            }
        };
        while i < groups.len() {
            let code = groups[i][0];
            let flag = |n: u16| 1u32 << [1, 2, 3, 5, 7, 8, 9].iter().position(|&c| c == n).expect("a flag code");
            match code {
                0 => *pen = Pen::default(),
                1 | 2 | 3 | 5 | 7 | 8 | 9 => pen.attr |= flag(code),
                4 => {
                    let kind = u32::from(groups[i].get(1).copied().unwrap_or(1).min(5));
                    pen.attr = pen.attr & !(7 << UNDERLINE_SHIFT) | kind << UNDERLINE_SHIFT;
                }
                21 => pen.attr = pen.attr & !(7 << UNDERLINE_SHIFT) | 2 << UNDERLINE_SHIFT,
                22 => pen.attr &= !3,
                23 | 25 | 27 | 28 | 29 => pen.attr &= !flag(code - 20),
                24 => pen.attr &= !(7 << UNDERLINE_SHIFT),
                53 => pen.attr |= 128,
                55 => pen.attr &= !128,
                30..=37 => pen.fg = color_indexed((code - 30) as u8),
                40..=47 => pen.bg = color_indexed((code - 40) as u8),
                90..=97 => pen.fg = color_indexed((code - 90 + 8) as u8),
                100..=107 => pen.bg = color_indexed((code - 100 + 8) as u8),
                38 => pen.fg = color(&mut i).unwrap_or(pen.fg),
                48 => pen.bg = color(&mut i).unwrap_or(pen.bg),
                58 => pen.underline_color = color(&mut i).unwrap_or(pen.underline_color),
                39 => pen.fg = 0,
                49 => pen.bg = 0,
                59 => pen.underline_color = 0,
                _ => {}
            }
            i += 1;
        }
    }

    fn emit_meta(&mut self) {
        let mut extra = Vec::with_capacity(6 + self.term.title.len());
        extra.extend_from_slice(b"\0BM6T");
        extra.push(if self.term.mouse_mask != 0 { 2 } else { 0 });
        extra.extend_from_slice(&self.term.title);
        let _ = self.rec.extra(self.now_ns, &extra);
    }

    fn mode(&mut self, params: &Params, on: bool) {
        let prev_mouse = self.term.mouse_mask != 0;
        for p in params.iter() {
            match p[0] {
                25 => self.term.cursor_flags = self.term.cursor_flags & !1 | u8::from(on),
                12 => self.term.cursor_flags = self.term.cursor_flags & !2 | u8::from(on) << 1,
                47 | 1047 => self.screen(on, false),
                1049 => self.screen(on, true),
                1000 => if on { self.term.mouse_mask |= 1 } else { self.term.mouse_mask &= !1 },
                1002 => if on { self.term.mouse_mask |= 2 } else { self.term.mouse_mask &= !2 },
                1003 => if on { self.term.mouse_mask |= 4 } else { self.term.mouse_mask &= !4 },
                2004 => self.term.bracketed_paste = on,
                2026 => {
                    if on && !self.term.sync_update {
                        self.term.sync_update = true;
                        self.rec.begin_change();
                    } else if !on && self.term.sync_update {
                        self.term.sync_update = false;
                        self.rec.end_change();
                    }
                }
                _ => {}
            }
        }
        if (self.term.mouse_mask != 0) != prev_mouse {
            self.emit_meta();
        }
    }
}

impl Perform for Feed<'_> {
    fn print(&mut self, c: char) {
        self.put(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.rec.bell(self.now_ns).expect("a bell"),
            0x08 => {
                self.term.col = self.term.col.saturating_sub(1);
                self.term.wrap_next = false;
            }
            0x09 => self.go(self.term.row, (self.term.col / 8 + 1) * 8),
            0x0a..=0x0c => {
                self.term.wrap_next = false;
                self.index();
            }
            0x0d => self.go(self.term.row, 0),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let arg = |i: usize, default: u16| params.iter().nth(i).map(|p| p[0]).filter(|&v| v != 0).unwrap_or(default);
        let n = arg(0, 1);
        let (row, col, rows, cols) = (self.term.row, self.term.col, self.term.rows, self.term.cols);
        match (intermediates, action) {
            ([], 'A') => self.go(row.saturating_sub(n).max(if row >= self.term.top { self.term.top } else { 0 }), col),
            ([], 'B' | 'e') => self.go(row.saturating_add(n).min(if row <= self.term.bottom { self.term.bottom } else { rows - 1 }), col),
            ([], 'C' | 'a') => self.go(row, col.saturating_add(n)),
            ([], 'D') => self.go(row, col.saturating_sub(n)),
            ([], 'E') => self.go(row.saturating_add(n), 0),
            ([], 'F') => self.go(row.saturating_sub(n), 0),
            ([], 'G' | '`') => self.go(row, n - 1),
            ([], 'd') => self.go(n - 1, col),
            ([], 'H' | 'f') => self.go(n - 1, arg(1, 1) - 1),
            ([], 'J') => {
                let kind = arg(0, 0);
                if kind == 0 {
                    self.erase(row, col, cols);
                } else if kind == 1 {
                    self.erase(row, 0, col + 1);
                }
                let range = match kind {
                    0 => row + 1..rows,
                    1 => 0..row,
                    _ => 0..rows,
                };
                for r in range {
                    self.erase(r, 0, cols);
                }
            }
            ([], 'K') => match arg(0, 0) {
                0 => self.erase(row, col, cols),
                1 => self.erase(row, 0, col + 1),
                _ => self.erase(row, 0, cols),
            },
            ([], 'L' | 'M') if (self.term.top..=self.term.bottom).contains(&row) => {
                self.scroll(row, self.term.bottom, if action == 'M' { i32::from(n) } else { -i32::from(n) });
                self.go(row, 0);
            }
            ([], 'S') => self.scroll(self.term.top, self.term.bottom, i32::from(n)),
            ([], 'T') => self.scroll(self.term.top, self.term.bottom, -i32::from(n)),
            ([], '@' | 'P') => {
                let n = usize::from(n.min(cols - col));
                let (a, b, blank) = (self.at(row, col), self.at(row, 0) + usize::from(cols), self.blank());
                let tail = &mut self.grid()[a..b];
                if action == '@' {
                    tail.copy_within(..tail.len() - n, n);
                    tail[..n].fill(blank);
                } else {
                    tail.copy_within(n.., 0);
                    let len = tail.len();
                    tail[len - n..].fill(blank);
                }
                self.report(row, col, cols);
            }
            ([], 'X') => self.erase(row, col, col.saturating_add(n).min(cols)),
            ([], 'b') => {
                if let Some(c) = self.term.last {
                    for _ in 0..n {
                        self.put(c);
                    }
                }
            }
            ([], 'm') => self.style(params),
            ([], 'r') => {
                let (top, bottom) = (n - 1, arg(1, rows).min(rows) - 1);
                if top < bottom {
                    (self.term.top, self.term.bottom) = (top, bottom);
                    self.go(0, 0);
                }
            }
            ([], 's') => self.term.saved[usize::from(self.term.alternate)] = (row, col, self.term.pen),
            ([], 'u') => {
                let (row, col, pen) = self.term.saved[usize::from(self.term.alternate)];
                self.term.pen = pen;
                self.go(row, col);
            }
            ([b'?'], 'h') => self.mode(params, true),
            ([b'?'], 'l') => self.mode(params, false),
            ([b' '], 'q') => {
                // 0-2 a block, 3-4 an underline, 5-6 a bar; odd ones blink.
                let kind = arg(0, 1);
                let shape = (kind.saturating_sub(1) / 2).min(2) as u8;
                self.term.cursor_flags = self.term.cursor_flags & 1 | u8::from(kind % 2 == 1) << 1 | shape << 2;
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let [b"0" | b"2", title, ..] = params {
            if self.term.title != *title {
                self.term.title = title.to_vec();
                self.emit_meta();
            }
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match (intermediates, byte) {
            ([], b'7') => self.term.saved[usize::from(self.term.alternate)] = (self.term.row, self.term.col, self.term.pen),
            ([], b'8') => {
                let (row, col, pen) = self.term.saved[usize::from(self.term.alternate)];
                self.term.pen = pen;
                self.go(row, col);
            }
            ([], b'D') => self.index(),
            ([], b'M') => self.reverse_index(),
            ([], b'E') => {
                self.go(self.term.row, 0);
                self.index();
            }
            ([], b'c') => {
                self.screen(false, false);
                self.term.pen = Pen::default();
                self.term.cursor_flags = 1;
                for row in 0..self.term.rows {
                    self.erase(row, 0, self.term.cols);
                }
                self.go(0, 0);
            }
            _ => {}
        }
    }
}
