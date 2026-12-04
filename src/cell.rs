//! §5.5, §5.7, §5.8: the cursor, the cell and a row's metadata, as the bytes
//! a state holds for them.
//!
//! The cell is the centre of the format. Every common cell is exactly 33
//! bytes: an empty cell, an ASCII letter, a box-drawing glyph, a 3-byte
//! Braille spinner, a wide ideograph and its second half. A change between
//! two values of one size is their XOR, and an XOR is its own undo, so
//! playing backward needs no second mechanism.

use crate::style::Style;
use crate::wire::{put_u16, put_u32, put_u64, Reader};
use crate::{Error, Result};

pub const ROLE_EMPTY: u8 = 0;
pub const ROLE_LEADING: u8 = 1;
pub const ROLE_CONTINUATION: u8 = 2;

/// The longest grapheme a cell may hold, in UTF-8 bytes (§16.3).
pub const MAX_TEXT: usize = 4096;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Cell {
    /// Empty, the start of a grapheme, or the second half of a wide one.
    pub role: u8,
    /// 1 for empty, 1 or 2 for a leading cell, 0 for a continuation.
    pub width: u8,
    /// False for padding that was never written or was erased.
    pub meaningful: bool,
    pub style: Style,
    /// The grapheme's UTF-8 bytes. Empty unless the cell is a leading one.
    pub text: Vec<u8>,
}

impl Cell {
    /// The size of every cell whose text is four bytes or fewer.
    pub const LEN: usize = 33;

    pub fn empty() -> Cell {
        Cell { role: ROLE_EMPTY, width: 1, meaningful: false, style: Style::default(), text: Vec::new() }
    }

    /// A leading cell holding `text`, `width` columns wide.
    pub fn glyph(text: &str, width: u8, style: Style) -> Cell {
        Cell { role: ROLE_LEADING, width, meaningful: true, style, text: text.as_bytes().to_vec() }
    }

    /// The second half of a wide glyph. It carries the glyph's style so that
    /// both halves draw the same background.
    pub fn continuation(style: Style) -> Cell {
        Cell { role: ROLE_CONTINUATION, width: 0, meaningful: true, style, text: Vec::new() }
    }

    fn check(&self) -> Result<()> {
        let ok = match self.role {
            ROLE_EMPTY => self.width == 1 && self.text.is_empty(),
            ROLE_LEADING => (self.width == 1 || self.width == 2) && !self.text.is_empty(),
            ROLE_CONTINUATION => self.width == 0 && self.text.is_empty(),
            _ => false,
        };
        if !ok || self.text.len() > MAX_TEXT || std::str::from_utf8(&self.text).is_err() {
            return Err(Error::Corrupt);
        }
        self.style.check()
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.check()?;
        let mut out = Vec::with_capacity(Cell::LEN + self.text.len().saturating_sub(4));
        out.push(self.role);
        out.push(self.width);
        out.push(self.meaningful as u8);
        self.style.put(&mut out);
        put_u16(&mut out, self.text.len() as u16);
        // The first four bytes sit inside the fixed part, zero-padded; the
        // rest follows. Read back, the two parts are one run of bytes.
        let head = self.text.len().min(4);
        out.extend_from_slice(&self.text[..head]);
        out.resize(Cell::LEN, 0);
        out.extend_from_slice(&self.text[head..]);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Cell> {
        let mut r = Reader::new(bytes);
        let role = r.u8()?;
        let width = r.u8()?;
        let meaningful = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(Error::Corrupt),
        };
        let style = Style::get(&mut r)?;
        let text_len = r.u16()? as usize;
        let inline = r.bytes(4)?;
        let head = text_len.min(4);
        // Padding must be zero: one cell, one encoding.
        if inline[head..].iter().any(|b| *b != 0) {
            return Err(Error::Corrupt);
        }
        let mut text = inline[..head].to_vec();
        text.extend_from_slice(r.bytes(text_len - head)?);
        r.finish()?;
        let cell = Cell { role, width, meaningful, style, text };
        cell.check()?;
        Ok(cell)
    }
}

/// §5.7, invariant 3. On a spatial row a cell that shows nothing has one
/// form: an empty cell, or a plain space, with no visible style but perhaps
/// a background, becomes the erased cell with that background.
///
/// Why: a program that clears a line and one that writes spaces over it
/// leave the same picture. With one form for it the two compare equal, and a
/// redraw that only swaps one for the other is seen as changing nothing.
///
/// Returns the normal form when `value` is such a blank and is not yet in it.
pub fn normalized_blank(value: &[u8]) -> Result<Option<Vec<u8>>> {
    blank_normal_form(&Cell::decode(value)?).map(|c| c.encode()).transpose()
}

/// `normalized_blank` for a cell not yet encoded.
pub fn blank_normal_form(c: &Cell) -> Option<Cell> {
    let shows_nothing = c.role == ROLE_EMPTY || (c.role == ROLE_LEADING && c.text == b" ");
    if !shows_nothing || !c.style.plain_but_background() || (c.role == ROLE_EMPTY && !c.meaningful) {
        return None;
    }
    Some(Cell { style: c.style, ..Cell::empty() })
}

pub const ROW_OPEN: u8 = 0;
pub const ROW_HARD_LF: u8 = 1;
pub const ROW_SOFT_WRAP: u8 = 2;
pub const ROW_SPATIAL: u8 = 3;

/// §5.8. What links a screen row back to the logical line it shows, so that
/// a resize can reflow the line instead of duplicating it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RowMeta {
    pub logical_line_id: u64,
    pub start_glyph: u64,
    pub used_columns: u32,
    pub ending: u8,
}

impl RowMeta {
    pub const LEN: usize = 21;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(RowMeta::LEN);
        put_u64(&mut out, self.logical_line_id);
        put_u64(&mut out, self.start_glyph);
        put_u32(&mut out, self.used_columns);
        out.push(self.ending);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<RowMeta> {
        let mut r = Reader::new(bytes);
        let m = RowMeta { logical_line_id: r.u64()?, start_glyph: r.u64()?, used_columns: r.u32()?, ending: r.u8()? };
        r.finish()?;
        if m.ending > ROW_SPATIAL {
            return Err(Error::Corrupt);
        }
        Ok(m)
    }
}

/// §5.5.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Cursor {
    pub row: u32,
    pub column: u32,
    /// 0 block, 1 underline, 2 bar.
    pub shape: u8,
    pub blink: bool,
    pub visible: bool,
    pub wrap_pending: bool,
}

impl Cursor {
    pub const LEN: usize = 12;

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Cursor::LEN);
        put_u32(&mut out, self.row);
        put_u32(&mut out, self.column);
        out.extend_from_slice(&[self.shape, self.blink as u8, self.visible as u8, self.wrap_pending as u8]);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Cursor> {
        let mut r = Reader::new(bytes);
        let (row, column, shape) = (r.u32()?, r.u32()?, r.u8()?);
        let mut flag = || match r.u8() {
            Ok(0) => Ok(false),
            Ok(1) => Ok(true),
            _ => Err(Error::Corrupt),
        };
        let c = Cursor { row, column, shape, blink: flag()?, visible: flag()?, wrap_pending: flag()? };
        r.finish()?;
        if c.shape > 2 {
            return Err(Error::Corrupt);
        }
        Ok(c)
    }
}
