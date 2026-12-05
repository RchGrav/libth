//! Terminal moves: what is recorded between keyframes.
//!
//! There is one cursor. A byte below 224 writes a character at the cursor,
//! through the current page of the code page, and moves the cursor on.
//! Colour and attributes are settings: each holds until it is set again.
//! The settings, the page and the repeat character start fresh at every
//! keyframe, so a slice can be played without the slices before it.

use std::collections::HashMap;

use super::frame::Frame;
use super::{put_var, unzig, zig, Cell, Rd, LAYERS, L_GLYPH};
use crate::{Error, Result};

/// Characters in one page of the code page.
pub const PAGE: u32 = 224;
const OP_BEAT: u8 = 224; // the next beat begins
const OP_BEATS: u8 = 225; // + n: the beat n beats on begins
const OP_MOVE: u8 = 226; // + rows, columns, both signed
const OP_NEXT_ROW: u8 = 227; // to column 0 of the next row
const OP_SET: u8 = 228; // 228..=232 set layer 1..=5, + value
const OP_SCROLL: u8 = 233; // + top, bottom, rows (signed; positive is up)
const OP_REPEAT: u8 = 234; // + n: the last character n more times
const OP_PAGE: u8 = 235; // + page
const OP_GLYPH: u8 = 236; // + number: one character from another page
const OP_DEFINE: u8 = 237; // + length, UTF-8: the next number of the code page
const OP_RESIZE: u8 = 238; // + rows, columns
const OP_CURSOR: u8 = 239; // + flags
const OP_BELL: u8 = 240;
const OP_SCREEN: u8 = 241; // + 0 primary, 1 alternate
const OP_EXTRA: u8 = 242; // + length, bytes: the state that is not cells
const OP_SLICE: u8 = 243; // the slice ends: a keyframe follows, or nothing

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
        self.ids.get(text).copied()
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
}

#[derive(Clone, Default)]
struct Pen {
    set: [u32; LAYERS],
    page: u32,
    last: Option<u32>,
}

/// Writes moves, and keeps `Frame` as the moves leave it.
#[derive(Default)]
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
        check_scroll(f, top, bottom, k)?;
        out.push(OP_SCROLL);
        put_var(out, u64::from(top));
        put_var(out, u64::from(bottom));
        put_var(out, zig(i64::from(k)));
        scroll_apply(f, top, bottom, k);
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

    pub(crate) fn define(out: &mut Vec<u8>, text: &[u8]) {
        out.push(OP_DEFINE);
        put_var(out, text.len() as u64);
        out.extend_from_slice(text);
    }
}

fn check_scroll(f: &Frame, top: u16, bottom: u16, k: i32) -> Result<()> {
    let span = i64::from(bottom) - i64::from(top) + 1;
    if top > bottom || bottom >= f.rows || k == 0 || i64::from(k).abs() > span {
        return Err(Error::InvalidArg);
    }
    Ok(())
}

/// Moves the rows and returns, layer by layer, the cells that left.
fn scroll_apply(f: &mut Frame, top: u16, bottom: u16, k: i32) -> [Vec<u32>; LAYERS] {
    let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
    let n = k.unsigned_abs() as usize * usize::from(f.cols);
    let s = usize::from(f.active);
    std::array::from_fn(|l| {
        let region = &mut f.screens[s].layers[l][a..b];
        let len = region.len();
        if k > 0 {
            let gone = region[..n].to_vec();
            region.copy_within(n.., 0);
            region[len - n..].fill(0);
            gone
        } else {
            let gone = region[len - n..].to_vec();
            region.copy_within(..len - n, n);
            region[..n].fill(0);
            gone
        }
    })
}

/// What a player keeps to step backward: what each move replaced. It is
/// made while playing and is never stored.
pub enum Note {
    Cell { screen: u8, index: u32, old: Cell },
    Scroll { screen: u8, top: u16, bottom: u16, k: i32, gone: [Vec<u32>; LAYERS] },
    Cursor((u16, u16)),
    CursorFlags(u8),
    Screen(u8),
    Extra(Vec<u8>),
    Whole(Box<Frame>),
}

/// Undoes notes, newest first, until `keep` are left.
pub fn undo(f: &mut Frame, notes: &mut Vec<Note>, keep: usize) {
    while notes.len() > keep {
        match notes.pop().expect("more than `keep` notes") {
            Note::Cell { screen, index, old } => {
                f.screens[usize::from(screen)].set(index as usize, &old);
                // The write began where the cell is, and moved the cursor on.
                let cols = u32::from(f.cols);
                f.cursor = ((index / cols) as u16, (index % cols) as u16);
            }
            Note::Cursor(c) => f.cursor = c,
            Note::CursorFlags(v) => f.cursor_flags = v,
            Note::Screen(s) => f.active = s,
            Note::Extra(e) => f.extra = e,
            Note::Whole(w) => *f = *w,
            Note::Scroll { screen, top, bottom, k, gone } => {
                let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
                let n = k.unsigned_abs() as usize * usize::from(f.cols);
                for (l, gone) in gone.iter().enumerate() {
                    let region = &mut f.screens[usize::from(screen)].layers[l][a..b];
                    let len = region.len();
                    if k > 0 {
                        region.copy_within(..len - n, n);
                        region[..n].copy_from_slice(gone);
                    } else {
                        region.copy_within(n.., 0);
                        region[len - n..].copy_from_slice(gone);
                    }
                }
            }
        }
    }
}

/// Plays moves onto a frame.
#[derive(Default)]
pub struct Player {
    pen: Pen,
    /// The beat of the slice being played.
    pub beat: u32,
    pub bells: u32,
    /// Where the last whole move ended: what a torn file is cut back to.
    pub(crate) good: usize,
}

impl Player {
    /// Plays until the slice or the bytes end (true) or the next move belongs to a beat
    /// after `until` (false). `defined`: the code page is already complete,
    /// so definitions in the stream are passed over.
    pub(crate) fn run(&mut self, rd: &mut Rd, f: &mut Frame, glyphs: &mut Glyphs, defined: bool, until: u32, mut notes: Option<&mut Vec<Note>>) -> Result<bool> {
        macro_rules! note {
            ($n:expr) => {
                if let Some(v) = notes.as_deref_mut() {
                    v.push($n);
                }
            };
        }
        while !rd.end() {
            let at = rd.i;
            self.good = at;
            let op = rd.byte()?;
            match op {
                0..=223 => {
                    let g = self.pen.page.checked_mul(PAGE).ok_or(Error::Corrupt)? + u32::from(op);
                    self.put(f, glyphs, g, &mut notes)?;
                }
                OP_BEAT | OP_BEATS => {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    let next = self.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    if next > until {
                        rd.i = at;
                        return Ok(false);
                    }
                    self.beat = next;
                }
                OP_MOVE => {
                    let row = i64::from(f.cursor.0) + unzig(rd.var()?);
                    let col = i64::from(f.cursor.1) + unzig(rd.var()?);
                    if row < 0 || row >= i64::from(f.rows) || col < 0 || col > i64::from(f.cols) {
                        return Err(Error::Corrupt);
                    }
                    note!(Note::Cursor(f.cursor));
                    f.cursor = (row as u16, col as u16);
                }
                OP_NEXT_ROW => {
                    if u32::from(f.cursor.0) + 1 >= u32::from(f.rows) {
                        return Err(Error::Corrupt);
                    }
                    note!(Note::Cursor(f.cursor));
                    f.cursor = (f.cursor.0 + 1, 0);
                }
                228..=232 => self.pen.set[usize::from(op - OP_SET) + 1] = rd.var32()?,
                OP_SCROLL => {
                    let top = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let bottom = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let k = i32::try_from(unzig(rd.var()?)).map_err(|_| Error::Corrupt)?;
                    check_scroll(f, top, bottom, k).map_err(|_| Error::Corrupt)?;
                    let gone = scroll_apply(f, top, bottom, k);
                    note!(Note::Scroll { screen: f.active, top, bottom, k, gone });
                }
                OP_REPEAT => {
                    let g = self.pen.last.ok_or(Error::Corrupt)?;
                    for _ in 0..rd.var32()? {
                        self.put(f, glyphs, g, &mut notes)?;
                    }
                }
                OP_PAGE => self.pen.page = rd.var32()?,
                OP_GLYPH => {
                    let g = rd.var32()?;
                    self.put(f, glyphs, g, &mut notes)?;
                }
                OP_DEFINE => {
                    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let text = rd.take(n)?;
                    if !defined {
                        glyphs.define(text)?;
                    }
                }
                OP_RESIZE => {
                    let rows = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let cols = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    note!(Note::Whole(Box::new(f.clone())));
                    f.resize(rows, cols);
                }
                OP_CURSOR => {
                    note!(Note::CursorFlags(f.cursor_flags));
                    f.cursor_flags = rd.byte()? & 15;
                }
                OP_BELL => self.bells += 1,
                OP_SCREEN => {
                    note!(Note::Screen(f.active));
                    f.active = rd.byte()? & 1;
                }
                OP_EXTRA => {
                    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let bytes = rd.take(n)?.to_vec();
                    let old = std::mem::replace(&mut f.extra, bytes);
                    note!(Note::Extra(old));
                }
                OP_SLICE => break,
                _ => return Err(Error::Corrupt),
            }
        }
        self.good = rd.i;
        Ok(true)
    }

    fn put(&mut self, f: &mut Frame, glyphs: &Glyphs, g: u32, notes: &mut Option<&mut Vec<Note>>) -> Result<()> {
        if g >= glyphs.len() || f.cursor.0 >= f.rows || f.cursor.1 >= f.cols {
            return Err(Error::Corrupt);
        }
        let mut cell = self.pen.set;
        cell[L_GLYPH] = g;
        let (s, i) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
        if let Some(v) = notes.as_deref_mut() {
            v.push(Note::Cell { screen: f.active, index: i as u32, old: f.screens[s].cell(i) });
        }
        f.screens[s].set(i, &cell);
        f.cursor.1 += 1;
        self.pen.last = Some(g);
        Ok(())
    }
}
