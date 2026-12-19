//! Host cells, cursor and projected row metadata.
use crate::style::Style;
use crate::{Error, Result};

pub const ROLE_EMPTY: u8 = 0;
pub const ROLE_LEADING: u8 = 1;
pub const ROLE_CONTINUATION: u8 = 2;

/// The longest grapheme a cell may hold, in UTF-8 bytes.
pub const MAX_TEXT: usize = 4096;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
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
    pub fn empty() -> Cell {
        Cell {
            role: ROLE_EMPTY,
            width: 1,
            meaningful: false,
            style: Style::default(),
            text: Vec::new(),
        }
    }

    /// A leading cell holding `text`, `width` columns wide.
    pub fn glyph(text: &str, width: u8, style: Style) -> Cell {
        Cell {
            role: ROLE_LEADING,
            width,
            meaningful: true,
            style,
            text: text.as_bytes().to_vec(),
        }
    }

    /// The second half of a wide glyph. It carries the glyph's style so that
    /// both halves draw the same background.
    pub fn continuation(style: Style) -> Cell {
        Cell {
            role: ROLE_CONTINUATION,
            width: 0,
            meaningful: true,
            style,
            text: Vec::new(),
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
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
}

/// Normalize a visually empty cell on a fixed screen.
pub fn blank_normal_form(c: &Cell) -> Option<Cell> {
    let shows_nothing = c.role == ROLE_EMPTY || (c.role == ROLE_LEADING && c.text == b" ");
    if !shows_nothing || !c.style.plain_but_background() || (c.role == ROLE_EMPTY && !c.meaningful)
    {
        return None;
    }
    Some(Cell {
        style: c.style,
        ..Cell::empty()
    })
}

pub const ROW_OPEN: u8 = 0;
pub const ROW_HARD_LF: u8 = 1;
pub const ROW_SOFT_WRAP: u8 = 2;
pub const ROW_SPATIAL: u8 = 3;

/// Source line and wrap information for viewport projection.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct RowMeta {
    pub logical_line_id: u64,
    pub start_glyph: u64,
    pub used_columns: u32,
    pub ending: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Cursor {
    pub row: u32,
    pub column: u32,
    /// 0 block, 1 underline, 2 bar.
    pub shape: u8,
    pub blink: bool,
    pub visible: bool,
    pub wrap_pending: bool,
}
