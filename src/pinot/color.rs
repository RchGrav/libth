//! Section 3.1 Pinot color encoding:
//! - `0` = default terminal color
//! - `1..=255` = indexed xterm palette (`0..=254` -> `1..=255`; index `255`
//!   `#eeeeee` folds to `254` `#e4e4e4` so indexed colors stay 1 byte plane)
//! - `>= 256` = lazy 24-bit TrueColor `256 + ((r << 16) | (g << 8) | b)`
//!   (exact matches to palette `0..=254` fold to `1..=255`).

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

/// Encode a 24-bit RGB color, folding exact xterm palette hits to `1..=255`.
pub fn encode_rgb(r: u8, g: u8, b: u8) -> u32 {
    let rgb = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    if let Some(idx) = find_exact_palette(rgb) {
        return encode_indexed(idx);
    }
    256 + rgb
}

/// Fast exact palette lookup without allocating or scanning all 256 entries.
pub fn find_exact_palette(rgb: u32) -> Option<u8> {
    for (i, &c) in ANSI16.iter().enumerate() {
        if c == rgb {
            return Some(i as u8);
        }
    }
    let r = ((rgb >> 16) & 0xff) as u8;
    let g = ((rgb >> 8) & 0xff) as u8;
    let b = (rgb & 0xff) as u8;
    if let (Some(ri), Some(gi), Some(bi)) = (cube_idx(r), cube_idx(g), cube_idx(b)) {
        return Some(16 + ri * 36 + gi * 6 + bi);
    }
    if r == g && g == b && (8..=238).contains(&r) && (r - 8).is_multiple_of(10) {
        return Some(232 + (r - 8) / 10);
    }
    // Fold #eeeeee (xterm 255) to 254 (#e4e4e4).
    if rgb == 0xeeeeee {
        return Some(254);
    }
    None
}

#[inline]
const fn cube_idx(v: u8) -> Option<u8> {
    match v {
        0x00 => Some(0),
        0x5f => Some(1),
        0x87 => Some(2),
        0xaf => Some(3),
        0xd7 => Some(4),
        0xff => Some(5),
        _ => None,
    }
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
            DecodedColor::Rgb(((rgb >> 16) & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, (rgb & 0xff) as u8)
        }
    }
}

/// Convert any encoded Pinot color value to an RGB triple (None = default).
#[inline]
pub fn color_to_rgb(encoded: u32) -> Option<(u8, u8, u8)> {
    match decode_color(encoded) {
        DecodedColor::Default => None,
        DecodedColor::Indexed(i) => {
            let rgb = xterm_palette_rgb(i);
            Some((((rgb >> 16) & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, (rgb & 0xff) as u8))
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
    /// Plane 1 bits (allocated lazily only when wide chars or underline styles appear).
    pub const UL_STYLE_MASK: u32 = 0b111 << 8;
    pub const UL_SINGLE: u32 = 1 << 8;
    pub const UL_DOUBLE: u32 = 2 << 8;
    pub const UL_CURLY: u32 = 3 << 8;
    pub const UL_DOTTED: u32 = 4 << 8;
    pub const UL_DASHED: u32 = 5 << 8;
    pub const WIDE_LEAD: u32 = 1 << 11;
    pub const WIDE_TRAIL: u32 = 1 << 12;
}
