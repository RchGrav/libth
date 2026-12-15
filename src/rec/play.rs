//! Playing terminal moves (`moves`) onto a frame, a whole beat or the
//! part of a beat a player has reached, and stepping back from notes.

use super::bitmap::OP_BITMAP_GS;
use super::frame::Frame;
use super::mouse::MouseState;
use super::moves::{read_scroll, scroll_apply, Glyphs, Pen, BLANK_SENTINEL, OP_BEAT, OP_BEATS, OP_BELL, OP_BLANK, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOUSE, OP_MOVE, OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SET, OP_SLICE, PAGE};
use super::{unzig, Cell, Rd, LAYERS, L_BG, L_GLYPH};
use crate::{Error, Result};

/// What a player keeps to step backward: what each move replaced. It is
/// made while playing and is never stored.
pub enum Note {
    Cell { screen: u8, index: u32, old: Cell },
    Scroll { screen: u8, top: u16, bottom: u16, k: i32, gone: [Vec<u32>; LAYERS] },
    Cursor((u16, u16)),
    CursorFlags(u8),
    Screen(u8),
    Extra(Vec<u8>),
    Mouse(MouseState),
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
            Note::Mouse(m) => f.mouse = m,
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

fn observable(op: u8) -> bool {
    !matches!(op, 228..=232 | OP_PAGE | OP_DEFINE | OP_MOUSE)
}

/// The observable changes from `at` to the end of their beat: to the next beat, or to
/// the end of the slice or of `b`. The moves of one change count as one.
/// web/reader.js `count` counts the same.
pub(crate) fn moves_in_beat(b: &[u8], at: usize) -> Result<usize> {
    walk_beat(b, at, |_, _| {})
}

pub(super) fn walk_beat(b: &[u8], at: usize, mut visit: impl FnMut(u8, usize)) -> Result<usize> {
    let mut ordinal = 0;
    let mut rd = Rd { b, i: at };
    let (mut n, mut inside) = (0usize, false);
    while !rd.end() {
        let op = rd.byte()?;
        if !inside {
            visit(op, ordinal);
            ordinal += 1;
        }
        match op {
            OP_BEAT | OP_BEATS | OP_SLICE => break,
            OP_ONE => {
                inside = !inside;
                n += usize::from(inside);
                continue;
            }
            OP_DEFINE | OP_EXTRA | OP_BITMAP_GS => {
                let len = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                rd.take(len)?;
            }
            OP_MOUSE => {
                super::mouse::skip_beat(&mut rd)?;
            }
            OP_CURSOR | OP_SCREEN => {
                rd.byte()?;
            }
            OP_SCROLL | OP_SCROLL_ROWS => {
                for _ in 0..if op == OP_SCROLL_ROWS { 4 } else { 3 } {
                    rd.var()?;
                }
            }
            OP_MOVE | OP_RESIZE => {
                rd.var()?;
                rd.var()?;
            }
            OP_REPEAT => {
                let cells = rd.var32()? as usize;
                if !inside { n = n.checked_add(cells).ok_or(Error::Corrupt)?; }
                continue;
            }
            228..=232 | OP_PAGE | OP_GLYPH => {
                rd.var()?;
            }
            _ => {}
        }
        n += usize::from(!inside && observable(op));
    }
    Ok(n)
}

/// Plays moves onto a frame.
#[derive(Clone, Default)]
pub struct Player {
    pub(super) pen: Pen,
    /// The beat of the slice being played.
    pub beat: u32,
    pub bells: u32,
    /// Where the last whole move ended: what a torn file is cut back to.
    pub(crate) good: usize,
    /// At most this many moves of beat `until` are played: a player shows
    /// the part of a beat the time has reached. None: all of them.
    pub(crate) limit: Option<usize>,
    /// The moves played of the beat being played; one change counts as one.
    pub(crate) done: usize,
    pub(crate) ordinal: usize,
    pub(crate) partial: bool,
    /// Within one change: no limit stops the player until it ends.
    pub(crate) inside: bool,
    /// True when `run_inner` stopped at an `OP_SLICE` marker.
    pub(crate) slice_ended: bool,
}

enum GlyphTable<'a> {
    Defined(&'a Glyphs),
    Defining(&'a mut Glyphs),
}

impl GlyphTable<'_> {
    fn len(&self) -> u32 {
        match self {
            GlyphTable::Defined(g) => g.len(),
            GlyphTable::Defining(g) => g.len(),
        }
    }

    fn define(&mut self, text: &[u8]) -> Result<()> {
        if let GlyphTable::Defining(g) = self {
            g.define(text)?;
        }
        Ok(())
    }
}

impl Player {
    pub(super) fn advance(&mut self, op: u8) {
        if !self.inside {
            self.ordinal += 1;
            self.done += usize::from(observable(op) && op != OP_REPEAT);
        }
    }

    /// Plays until the slice or the bytes end (true) or the next move belongs to a beat
    /// after `until`, or would pass `limit` (false). The code page is already complete,
    /// so `OP_DEFINE` in the stream is passed over without cloning `glyphs`.
    pub(crate) fn run(&mut self, rd: &mut Rd, f: &mut Frame, glyphs: &Glyphs, until: u32, notes: Option<&mut Vec<Note>>) -> Result<bool> {
        self.run_inner(rd, f, GlyphTable::Defined(glyphs), until, notes)
    }

    /// As `run`, defining new code-page entries as `OP_DEFINE` arrives (used when
    /// reading an unclosed `.tail` chunk).
    pub(crate) fn run_defining(&mut self, rd: &mut Rd, f: &mut Frame, glyphs: &mut Glyphs, until: u32, notes: Option<&mut Vec<Note>>) -> Result<bool> {
        self.run_inner(rd, f, GlyphTable::Defining(glyphs), until, notes)
    }

    /// Applies one non-beat, non-slice opcode onto `f` with a complete code page.
    pub(crate) fn apply(&mut self, op: u8, rd: &mut Rd, f: &mut Frame, glyphs: &Glyphs, notes: Option<&mut Vec<Note>>) -> Result<()> {
        let mut g = GlyphTable::Defined(glyphs);
        self.apply_inner(op, rd, f, &mut g, notes)
    }

    fn run_inner(&mut self, rd: &mut Rd, f: &mut Frame, mut glyphs: GlyphTable<'_>, until: u32, mut notes: Option<&mut Vec<Note>>) -> Result<bool> {
        self.slice_ended = false;
        while !rd.end() {
            let at = rd.i;
            self.good = at;
            if self.beat == until && !self.inside && self.limit.is_some_and(|n| self.done >= n) && !matches!(rd.b[at], OP_BEAT | OP_BEATS | OP_SLICE) {
                return Ok(false);
            }
            let op = rd.byte()?;
            if !matches!(op, OP_BEAT | OP_BEATS | OP_SLICE) && !self.inside {
                self.advance(op);
            }
            match op {
                OP_BEAT | OP_BEATS => {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    let next = self.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    if next > until {
                        rd.i = at;
                        return Ok(false);
                    }
                    self.beat = next;
                    self.done = 0;
                    self.ordinal = 0;
                    self.inside = false;
                }
                OP_SLICE => {
                    self.inside = false;
                    self.slice_ended = true;
                    break;
                }
                _ => {
                    let limit = self.limit;
                    if self.beat != until { self.limit = None; }
                    self.apply_inner(op, rd, f, &mut glyphs, notes.as_deref_mut())?;
                    self.limit = limit;
                }
            }
        }
        self.good = rd.i;
        Ok(true)
    }

    fn apply_inner(&mut self, op: u8, rd: &mut Rd, f: &mut Frame, glyphs: &mut GlyphTable<'_>, mut notes: Option<&mut Vec<Note>>) -> Result<()> {
        macro_rules! note {
            ($n:expr) => {
                if let Some(v) = notes.as_deref_mut() {
                    v.push($n);
                }
            };
        }
        match op {
            0..=223 => {
                let g = self.pen.page.checked_mul(PAGE).ok_or(Error::Corrupt)? + u32::from(op);
                self.put(f, glyphs.len(), g, &mut notes)?;
            }
            OP_ONE => self.inside = !self.inside,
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
            OP_SCROLL | OP_SCROLL_ROWS => {
                let (top, bottom, k) = read_scroll(rd, f)?;
                if op == OP_SCROLL_ROWS { rd.var()?; }
                let gone = scroll_apply(f, top, bottom, k, notes.is_some());
                note!(Note::Scroll { screen: f.active, top, bottom, k, gone });
            }
            OP_REPEAT => {
                let g = self.pen.last.ok_or(Error::Corrupt)?;
                let mut n = rd.var32()? as usize;
                if !self.inside {
                    let remaining = self.limit.unwrap_or(usize::MAX).saturating_sub(self.done);
                    self.partial = n > remaining;
                    n = n.min(remaining);
                    self.done += n;
                }
                for _ in 0..n {
                    if g == BLANK_SENTINEL {
                        self.put_blank(f, &mut notes)?;
                    } else {
                        self.put(f, glyphs.len(), g, &mut notes)?;
                    }
                }
            }
            OP_BITMAP_GS => {
                note!(Note::Whole(Box::new(f.clone())));
                super::bitmap::apply(rd, f, glyphs.len())?;
            }
            OP_BLANK => self.put_blank(f, &mut notes)?,
            OP_PAGE => self.pen.page = rd.var32()?,
            OP_GLYPH => {
                let g = rd.var32()?;
                self.put(f, glyphs.len(), g, &mut notes)?;
            }
            OP_DEFINE => {
                let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                let text = rd.take(n)?;
                glyphs.define(text)?;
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
            OP_MOUSE => {
                let old = f.mouse;
                let _ = super::mouse::decode_beat(rd, &mut f.mouse)?;
                note!(Note::Mouse(old));
            }
            _ => return Err(Error::Corrupt),
        }
        Ok(())
    }

    fn put_blank(&mut self, f: &mut Frame, notes: &mut Option<&mut Vec<Note>>) -> Result<()> {
        if f.cursor.0 >= f.rows || f.cursor.1 >= f.cols {
            return Err(Error::Corrupt);
        }
        let cell = [0, 0, self.pen.set[L_BG], 0, 0, 0];
        let (s, i) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
        if let Some(v) = notes.as_deref_mut() {
            v.push(Note::Cell { screen: f.active, index: i as u32, old: f.screens[s].cell(i) });
        }
        f.screens[s].set(i, &cell);
        f.cursor.1 += 1;
        self.pen.last = Some(BLANK_SENTINEL);
        Ok(())
    }

    fn put(&mut self, f: &mut Frame, glyph_count: u32, g: u32, notes: &mut Option<&mut Vec<Note>>) -> Result<()> {
        if f.cursor.0 >= f.rows || f.cursor.1 >= f.cols {
            return Err(Error::Corrupt);
        }
        // A recording made before the recorder fix of 4d98304 can carry, in
        // the first write of a chunk that has its own code page, a number
        // from the page before it. A number past this chunk's page is drawn
        // as an empty cell, so the rest of the chunk still plays.
        let g = if g < glyph_count { g } else { 0 };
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
