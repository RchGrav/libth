//! Terminal moves: what is recorded between keyframes.
//!
//! There is one cursor. A byte below 224 writes a character at the cursor,
//! through the current page of the code page, and moves the cursor on.
//! Colour and attributes are settings: each holds until it is set again.
//! The settings, the page and the repeat character start fresh at every
//! keyframe, so a slice can be played without the slices before it.

use std::collections::HashMap;

use super::frame::Frame;
use super::{put_var, unzig, zig, Cell, Rd, LAYERS, L_BG, L_GLYPH};
use crate::{Error, Result};

/// Characters in one page of the code page.
pub const PAGE: u32 = 224;
pub(super) const OP_BEAT: u8 = 224; // the next beat begins
pub(super) const OP_BEATS: u8 = 225; // + n: the beat n beats on begins
pub(super) const OP_MOVE: u8 = 226; // + rows, columns, both signed
pub(super) const OP_NEXT_ROW: u8 = 227; // to column 0 of the next row
pub(super) const OP_SET: u8 = 228; // 228..=232 set layer 1..=5, + value
pub(super) const OP_SCROLL_ROWS: u8 = 247; // explicit scroll with soft-wrap bits
pub(super) const OP_SCROLL: u8 = 233; // + top, bottom, rows (signed; positive is up)
pub(super) const OP_REPEAT: u8 = 234; // + n: the last character n more times
pub(super) const OP_PAGE: u8 = 235; // + page
pub(super) const OP_GLYPH: u8 = 236; // + number: one character from another page
pub(super) const OP_DEFINE: u8 = 237; // + length, UTF-8: the next number of the code page
pub(super) const OP_RESIZE: u8 = 238; // + rows, columns
pub(super) const OP_CURSOR: u8 = 239; // + flags
pub(super) const OP_BELL: u8 = 240;
pub(super) const OP_SCREEN: u8 = 241; // + 0 primary, 1 alternate
pub(super) const OP_EXTRA: u8 = 242; // + length, bytes: the state that is not cells
pub(super) const OP_SLICE: u8 = 243; // the slice ends: a keyframe follows, or nothing
pub(super) const OP_ONE: u8 = 244; // the moves up to the next 244 are one change
pub(super) const OP_BLANK: u8 = 245; // normalized blank cell [0, 0, pen.bg, 0, 0, 0], preserving pen fg/attr
pub(super) const OP_MOUSE: u8 = 248; // compact per-beat mouse block: varint(N), ctrl[N], X_nib[N], Y_nib[N], escapes[2E]
pub(super) const BLANK_SENTINEL: u32 = u32::MAX;

/// The longest text of one cell, as in the 33-byte cell it replaces.
pub const MAX_TEXT: usize = 4096;
/// Number 0 is the empty cell; 1..=95 are ASCII 0x20..=0x7e.
pub const FIRST_DEFINED: u32 = 96;

/// The code page of a chunk: every character in use has a number.
#[derive(Clone, Debug)]
pub struct Glyphs {
    texts: Vec<Vec<u8>>,
    ids: HashMap<Vec<u8>, u32>,
}

impl Default for Glyphs {
    fn default() -> Glyphs {
        let mut g = Glyphs { texts: vec![Vec::new()], ids: HashMap::new() };
        for c in 0x20u8..=0x7e {
            g.texts.push(vec![c]);
        }
        for (i, t) in g.texts.iter().enumerate() {
            g.ids.insert(t.clone(), i as u32);
        }
        g
    }
}

impl Glyphs {
    pub fn len(&self) -> u32 {
        self.texts.len() as u32
    }
    pub fn is_empty(&self) -> bool {
        false
    }
    pub fn text(&self, id: u32) -> Option<&[u8]> {
        self.texts.get(id as usize).map(Vec::as_slice)
    }
    pub fn find(&self, text: &[u8]) -> Option<u32> {
        // The empty cell and ASCII have the same numbers in every code
        // page, and are most of what a terminal shows.
        match text {
            [] => Some(0),
            [c @ 0x20..=0x7e] => Some(u32::from(*c) - 0x1f),
            _ => self.ids.get(text).copied(),
        }
    }
    pub(crate) fn define(&mut self, text: &[u8]) -> Result<u32> {
        if text.is_empty() || text.len() > MAX_TEXT || self.ids.contains_key(text) {
            return Err(Error::Corrupt);
        }
        let id = self.len();
        self.texts.push(text.to_vec());
        self.ids.insert(text.to_vec(), id);
        Ok(id)
    }
    pub(crate) fn truncate(&mut self, keep: u32) {
        let keep = (keep as usize).max(FIRST_DEFINED as usize);
        while self.texts.len() > keep {
            if let Some(removed) = self.texts.pop() {
                self.ids.remove(&removed);
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Pen {
    pub(super) set: [u32; LAYERS],
    pub(super) page: u32,
    pub(super) last: Option<u32>,
}

/// Writes moves, and keeps `Frame` as the moves leave it.
#[derive(Clone, Default)]
pub struct MoveWriter {
    pen: Pen,
}

/// Unchanged cells between two changed ones are written again when they are
/// fewer than this: a move costs three bytes.
const JOIN: usize = 3;

impl MoveWriter {
    /// At a keyframe.
    pub fn reset(&mut self) {
        self.pen = Pen::default();
    }

    pub(super) fn pen(&self) -> &Pen {
        &self.pen
    }

    pub fn go(&mut self, out: &mut Vec<u8>, f: &mut Frame, row: u16, col: u16) {
        if f.cursor == (row, col) {
            return;
        }
        if col == 0 && u32::from(row) == u32::from(f.cursor.0) + 1 {
            out.push(OP_NEXT_ROW);
        } else {
            out.push(OP_MOVE);
            put_var(out, zig(i64::from(row) - i64::from(f.cursor.0)));
            put_var(out, zig(i64::from(col) - i64::from(f.cursor.1)));
        }
        f.cursor = (row, col);
    }

    fn flush(&mut self, out: &mut Vec<u8>, rep: &mut u32) {
        match (*rep, self.pen.last) {
            (0, _) | (_, None) => {}
            (1, Some(BLANK_SENTINEL)) => out.push(OP_BLANK),
            (1, Some(g)) if g / PAGE == self.pen.page => out.push((g % PAGE) as u8),
            (n, _) => {
                out.push(OP_REPEAT);
                put_var(out, u64::from(n));
            }
        }
        *rep = 0;
    }

    /// Writes `cells` at a place. Cells that are already so are left out.
    /// True when something changed.
    pub fn write(&mut self, out: &mut Vec<u8>, f: &mut Frame, row: u16, col: u16, cells: &[Cell]) -> Result<bool> {
        if row >= f.rows || usize::from(col) + cells.len() > usize::from(f.cols) {
            return Err(Error::InvalidArg);
        }
        let s = usize::from(f.active);
        let base = f.index(row, col);
        let differs = |f: &Frame, i: usize| f.screens[s].cell(base + i) != cells[i];
        let (mut i, mut changed) = (0, false);
        while i < cells.len() {
            if !differs(f, i) {
                i += 1;
                continue;
            }
            let (mut end, mut j, mut same) = (i + 1, i + 1, 0);
            while j < cells.len() && same < JOIN {
                if differs(f, j) {
                    same = 0;
                    end = j + 1;
                } else {
                    same += 1;
                }
                j += 1;
            }
            self.go(out, f, row, col + i as u16);
            let mut rep = 0u32;
            for k in i..end {
                let c = &cells[k];
                let norm_blank = c[L_GLYPH] == 0 && c[1] == 0 && c[3] == 0 && c[4] == 0 && c[5] == 0;
                if norm_blank {
                    if c[L_BG] != self.pen.set[L_BG] {
                        self.flush(out, &mut rep);
                        out.push(OP_SET + L_BG as u8 - 1);
                        put_var(out, u64::from(c[L_BG]));
                        self.pen.set[L_BG] = c[L_BG];
                    }
                    if self.pen.last == Some(BLANK_SENTINEL) {
                        rep += 1;
                    } else {
                        self.flush(out, &mut rep);
                        out.push(OP_BLANK);
                        self.pen.last = Some(BLANK_SENTINEL);
                    }
                    f.screens[s].set(base + k, c);
                    continue;
                }
                #[allow(clippy::needless_range_loop)] // l names the layer in three places
                for l in 1..LAYERS {
                    if c[l] != self.pen.set[l] {
                        self.flush(out, &mut rep);
                        out.push(OP_SET + l as u8 - 1);
                        put_var(out, u64::from(c[l]));
                        self.pen.set[l] = c[l];
                    }
                }
                let g = c[L_GLYPH];
                if self.pen.last == Some(g) {
                    rep += 1;
                } else {
                    self.flush(out, &mut rep);
                    if g / PAGE == self.pen.page {
                        out.push((g % PAGE) as u8);
                    } else if k + 1 < end && cells[k + 1][L_GLYPH] / PAGE == g / PAGE {
                        out.push(OP_PAGE);
                        put_var(out, u64::from(g / PAGE));
                        self.pen.page = g / PAGE;
                        out.push((g % PAGE) as u8);
                    } else {
                        out.push(OP_GLYPH);
                        put_var(out, u64::from(g));
                    }
                    self.pen.last = Some(g);
                }
                f.screens[s].set(base + k, c);
            }
            self.flush(out, &mut rep);
            f.cursor = (row, col + end as u16);
            changed = true;
            i = end;
        }
        Ok(changed)
    }

    /// Rows `top..=bottom` move by `k` rows, up when positive. The rows that
    /// arrive are empty.
    pub fn scroll(&mut self, out: &mut Vec<u8>, f: &mut Frame, top: u16, bottom: u16, k: i32) -> Result<()> {
        self.scroll_rows(out, f, (top, bottom), k, None)
    }

    pub(super) fn scroll_rows(&mut self, out: &mut Vec<u8>, f: &mut Frame, (top, bottom): (u16, u16), k: i32, wraps: Option<u64>) -> Result<()> {
        check_scroll(f, top, bottom, k)?;
        out.push(if wraps.is_some() { OP_SCROLL_ROWS } else { OP_SCROLL });
        put_var(out, u64::from(top));
        put_var(out, u64::from(bottom));
        put_var(out, zig(i64::from(k)));
        if let Some(bits) = wraps { put_var(out, bits); }
        scroll_apply(f, top, bottom, k, false);
        Ok(())
    }

    pub fn resize(&mut self, out: &mut Vec<u8>, f: &mut Frame, rows: u16, cols: u16) {
        out.push(OP_RESIZE);
        put_var(out, u64::from(rows));
        put_var(out, u64::from(cols));
        f.resize(rows, cols);
    }

    pub fn cursor_flags(&mut self, out: &mut Vec<u8>, f: &mut Frame, flags: u8) {
        out.extend_from_slice(&[OP_CURSOR, flags & 15]);
        f.cursor_flags = flags & 15;
    }

    pub fn bell(&mut self, out: &mut Vec<u8>) {
        out.push(OP_BELL);
    }

    pub fn screen(&mut self, out: &mut Vec<u8>, f: &mut Frame, alternate: bool) {
        out.extend_from_slice(&[OP_SCREEN, u8::from(alternate)]);
        f.active = u8::from(alternate);
    }

    pub fn extra(&mut self, out: &mut Vec<u8>, f: &mut Frame, bytes: &[u8]) {
        out.push(OP_EXTRA);
        put_var(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
        f.extra = bytes.to_vec();
    }

    pub fn beats(&mut self, out: &mut Vec<u8>, n: u32) {
        match n {
            0 => {}
            1 => out.push(OP_BEAT),
            n => {
                out.push(OP_BEATS);
                put_var(out, u64::from(n));
            }
        }
    }

    pub(crate) fn slice_end(out: &mut Vec<u8>) {
        out.push(OP_SLICE);
    }

    /// Begins or ends one change: a player shows the moves between at once.
    pub(crate) fn one(out: &mut Vec<u8>) {
        out.push(OP_ONE);
    }

    pub(crate) fn define(out: &mut Vec<u8>, text: &[u8]) {
        out.push(OP_DEFINE);
        put_var(out, text.len() as u64);
        out.extend_from_slice(text);
    }
}

pub(super) fn check_scroll(f: &Frame, top: u16, bottom: u16, k: i32) -> Result<()> {
    let span = i64::from(bottom) - i64::from(top) + 1;
    if f.active > 1 || top > bottom || bottom >= f.rows || k == 0 || i64::from(k).abs() > span {
        return Err(Error::InvalidArg);
    }
    Ok(())
}

pub(super) fn read_scroll(rd: &mut Rd, f: &Frame) -> Result<(u16, u16, i32)> {
    let top = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
    let bottom = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
    let k = i32::try_from(unzig(rd.var()?)).map_err(|_| Error::Corrupt)?;
    check_scroll(f, top, bottom, k).map_err(|_| Error::Corrupt)?;
    Ok((top, bottom, k))
}

/// Only a player recording undo information needs the cells that left.
pub(super) fn scroll_apply(f: &mut Frame, top: u16, bottom: u16, k: i32, keep: bool) -> [Vec<u32>; LAYERS] {
    let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
    let n = k.unsigned_abs() as usize * usize::from(f.cols);
    let s = usize::from(f.active);
    std::array::from_fn(|l| {
        let region = &mut f.screens[s].layers[l][a..b];
        let len = region.len();
        if k > 0 {
            let gone = if keep { region[..n].to_vec() } else { Vec::new() };
            region.copy_within(n.., 0);
            region[len - n..].fill(0);
            gone
        } else {
            let gone = if keep { region[len - n..].to_vec() } else { Vec::new() };
            region.copy_within(..len - n, n);
            region[..n].fill(0);
            gone
        }
    })
}

#[cfg(test)]
mod scroll_tests {
    use super::*;

    #[test]
    fn invalid_rows_and_displacements_fail_before_slicing_the_frame() {
        let frame = Frame::new(3, 2);
        for (top, bottom, rows) in [
            (1, 0, 1), (0, 3, -1), (0, 2, 0), (0, 2, 4),
            (65536, 65537, 1), (0, 1, 4294967297),
        ] {
            let mut bytes = Vec::new();
            for value in [top, bottom, zig(rows)] { put_var(&mut bytes, value); }
            assert!(matches!(read_scroll(&mut Rd::new(&bytes), &frame), Err(Error::Corrupt)));
        }
    }

    #[test]
    fn forward_scroll_only_copies_departing_cells_for_undo() {
        let mut original = Frame::new(5, 6);
        original.active = 1;
        for i in 0..original.cells() {
            original.screens[1].set(i, &[i as u32 + 1; LAYERS]);
        }
        for k in [-3, -1, 1, 3] {
            let mut forward = original.clone();
            let mut reversible = original.clone();
            let dropped = scroll_apply(&mut forward, 1, 3, k, false);
            let kept = scroll_apply(&mut reversible, 1, 3, k, true);
            assert_eq!(forward, reversible);
            assert!(dropped.iter().all(|layer| layer.capacity() == 0));
            assert!(kept.iter().all(|layer| layer.len() == k.unsigned_abs() as usize * 6));
        }
    }
}
