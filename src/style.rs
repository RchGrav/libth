//! Terminal style at the host interface.
use crate::{Error, Result};

pub const COLOR_DEFAULT: u8 = 0;
pub const COLOR_INDEXED: u8 = 1;
pub const COLOR_RGB: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Color {
    pub kind: u8,
    pub value: u32,
}

impl Color {
    pub fn indexed(i: u8) -> Color {
        Color {
            kind: COLOR_INDEXED,
            value: i as u32,
        }
    }

    pub fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color {
            kind: COLOR_RGB,
            value: ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
        }
    }

    /// One colour has one encoding, or two equal cells could differ in bytes
    /// and a redraw of the same colour would count as a change.
    pub(crate) fn check(&self) -> Result<()> {
        let ok = match self.kind {
            COLOR_DEFAULT => self.value == 0,
            COLOR_INDEXED => self.value <= 255,
            COLOR_RGB => self.value <= 0x00ff_ffff,
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            Err(Error::Corrupt)
        }
    }
}

pub const FLAG_BOLD: u32 = 1;
pub const FLAG_FAINT: u32 = 2;
pub const FLAG_ITALIC: u32 = 4;
pub const FLAG_BLINK: u32 = 8;
pub const FLAG_REVERSE: u32 = 16;
pub const FLAG_CONCEAL: u32 = 32;
pub const FLAG_STRIKE: u32 = 64;
pub const FLAG_OVERLINE: u32 = 128;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Style {
    pub flags: u32,
    /// 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    pub underline: u8,
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Color,
    /// 0 is no link; otherwise a hyperlink key of the state.
    pub hyperlink_id: u32,
}

impl Style {
    pub fn check(&self) -> Result<()> {
        if self.flags > 0xff || self.underline > 5 {
            return Err(Error::Corrupt);
        }
        self.fg.check()?;
        self.bg.check()?;
        self.underline_color.check()
    }

    /// Whether nothing of the style can be seen on a cell with no glyph,
    /// leaving the background aside.
    pub fn plain_but_background(&self) -> bool {
        self.flags == 0
            && self.underline == 0
            && self.fg.kind == COLOR_DEFAULT
            && self.underline_color.kind == COLOR_DEFAULT
            && self.hyperlink_id == 0
    }
}
