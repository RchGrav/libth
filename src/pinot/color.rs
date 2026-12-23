//! Section 5.1 Pinot color encoding:
//! - `0` = default terminal color
//! - `1..=255` = indexed xterm palette (`0..=254` -> `1..=255`; index `255`
//!   folds to `254` -> `255` in the 1-byte indexed range)
//! - `>= 256` = 24-bit TrueColor `256 + ((r << 16) | (g << 8) | b)` (literal
//!   RGB identity is preserved independently of mutable terminal palettes).

const ANSI16: [u32; 16] = [
    0x000000, 0x800000, 0x008000, 0x808000,
    0x000080, 0x800080, 0x008080, 0xc0c0c0,
    0x808080, 0xff0000, 0x00ff00, 0xffff00,
    0x0000ff, 0xff00ff, 0x00ffff, 0xffffff,
];

const CUBE_LEVELS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];

/// RGB triple (`0xRRGGBB`) for standard xterm palette index `0..=255`.
pub fn xterm_palette_rgb(idx: u8) -> u32 {
    match idx {
        0..=15 => ANSI16[idx as usize],
        16..=231 => {
            let n = idx - 16;
            let r = CUBE_LEVELS[(n / 36) as usize] as u32;
            let g = CUBE_LEVELS[((n / 6) % 6) as usize] as u32;
            let b = CUBE_LEVELS[(n % 6) as usize] as u32;
            (r << 16) | (g << 8) | b
        }
        232..=255 => {
            let v = (8 + (idx - 232) as u32 * 10) & 0xff;
            (v << 16) | (v << 8) | v
        }
    }
}

/// Encode an xterm 256-color index into Pinot's 1-byte range (`1..=255`).
/// Index `255` (`#eeeeee`) folds to `254` (`#e4e4e4`) -> encoded value `255`.
#[inline]
pub const fn encode_indexed(idx: u8) -> u32 {
    if idx == 255 {
        255
    } else {
        idx as u32 + 1
    }
}

/// Encode a literal 24-bit TrueColor RGB value without folding into mutable
/// palette indices (`256 + ((r << 16) | (g << 8) | b)`).
#[inline]
pub const fn encode_rgb(r: u8, g: u8, b: u8) -> u32 {
    256 + (((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
}

/// Decoded color for rendering or ANSI emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[inline]
pub const fn decode_color(encoded: u32) -> DecodedColor {
    match encoded {
        0 => DecodedColor::Default,
        1..=255 => DecodedColor::Indexed((encoded - 1) as u8),
        v => {
            let rgb = v - 256;
            DecodedColor::Rgb(
                ((rgb >> 16) & 0xff) as u8,
                ((rgb >> 8) & 0xff) as u8,
                (rgb & 0xff) as u8,
            )
        }
    }
}

/// Convert any encoded Pinot color value to an RGB triple (`None` = default).
#[inline]
pub fn color_to_rgb(encoded: u32) -> Option<(u8, u8, u8)> {
    match decode_color(encoded) {
        DecodedColor::Default => None,
        DecodedColor::Indexed(i) => {
            let rgb = xterm_palette_rgb(i);
            Some((
                ((rgb >> 16) & 0xff) as u8,
                ((rgb >> 8) & 0xff) as u8,
                (rgb & 0xff) as u8,
            ))
        }
        DecodedColor::Rgb(r, g, b) => Some((r, g, b)),
    }
}

/// Attribute flags stored in `L_ATTR`.
pub mod attr {
    pub const BOLD: u32 = 1 << 0;
    pub const DIM: u32 = 1 << 1;
    pub const ITALIC: u32 = 1 << 2;
    pub const UNDERLINE: u32 = 1 << 3;
    pub const BLINK: u32 = 1 << 4;
    pub const REVERSE: u32 = 1 << 5;
    pub const HIDDEN: u32 = 1 << 6;
    pub const STRIKE: u32 = 1 << 7;
    pub const UL_STYLE_MASK: u32 = 0b111 << 8;
    pub const UL_SINGLE: u32 = 1 << 8;
    pub const UL_DOUBLE: u32 = 2 << 8;
    pub const UL_CURLY: u32 = 3 << 8;
    pub const UL_DOTTED: u32 = 4 << 8;
    pub const UL_DASHED: u32 = 5 << 8;
    pub const WIDE_LEAD: u32 = 1 << 11;
    pub const WIDE_TRAIL: u32 = 1 << 12;
}
