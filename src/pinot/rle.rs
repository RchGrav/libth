//! Reversible row-major cell instructions and combined `0xF5` inline-glyph
//! Full Keyframe encoders. The damage offset is private to this instruction
//! stream and is never the terminal cursor.
use super::{
    color::TRUECOLOR_BASE,
    glyphs::{GlyphTable, GLYPH_FIRST_NON_ASCII},
    layers::Screen,
    put_varint,
};
use crate::{Error, Result};
pub use super::rotation::detect_spatial_rotate;
pub(super) use super::rle_decode::{decode_xor_cells, read_full, xor_one_cell};
pub use super::rle_decode::{apply_spatial_xor, read_full_with_glyphs};

pub(super) type Style = [u32; 5];
pub(super) const RGB: [u8; 5] = [32, 64, 0, 128, 0];

#[inline]
pub(super) fn wire(id: u32) -> u32 {
    match id {
        0 => 0,
        1..=95 => id + 31,
        _ => id + 32,
    }
}

#[inline]
pub(super) fn internal(id: u32) -> Result<u32> {
    match id {
        0 => Ok(0),
        32..=126 => Ok(id - 31),
        128.. => Ok(id - 32),
        _ => Err(Error::Corrupt),
    }
}

fn emit_dir_move(o: &mut Vec<u8>, dir: u8, mut mag: usize) {
    while mag > 0 {
        if mag <= 63 {
            o.push(0xf2);
            o.push((dir << 6) | (mag as u8 - 1));
            break;
        }
        let step = mag.min(65_535);
        o.push(0xf2);
        o.push((dir << 6) | 63);
        o.extend_from_slice(&(step as u16).to_le_bytes());
        mag -= step;
    }
}

/// Emit exact orthogonal relative moves (`Up`/`Down`/`Left`/`Right`) from
/// `from` to `to` without ever encoding an absolute `(row, col)` jump.
pub(super) fn emit_orthogonal_move(o: &mut Vec<u8>, from: usize, to: usize, cols: u16) {
    if from == to || cols == 0 {
        return;
    }
    let c = usize::from(cols);
    let (r0, c0) = (from / c, from % c);
    let (r1, c1) = (to / c, to % c);
    if r1 < r0 {
        emit_dir_move(o, 0, r0 - r1);
    } else if r1 > r0 {
        emit_dir_move(o, 1, r1 - r0);
    }
    if c1 < c0 {
        emit_dir_move(o, 2, c0 - c1);
    } else if c1 > c0 {
        emit_dir_move(o, 3, c1 - c0);
    }
}

fn skip(o: &mut Vec<u8>, mut n: usize, at: usize, cols: u16) {
    if n == 0 {
        return;
    }
    if n > 128 && cols > 0 {
        let c = usize::from(cols);
        let pos = at - n;
        if pos % c == at % c {
            let dy = (at - pos) / c;
            if (1..=63).contains(&dy) {
                o.push(0xf2);
                o.push((1 << 6) | (dy as u8 - 1));
                return;
            }
        }
    }
    while n > 65_535 {
        o.push(0xf1);
        o.extend_from_slice(&65_535u16.to_le_bytes());
        n -= 65_535;
    }
    if n > 128 {
        o.push(0xf1);
        o.extend_from_slice(&(n as u16).to_le_bytes());
    } else {
        while n > 0 {
            let step = n.min(64);
            o.push(0x80 | (step - 1) as u8);
            n -= step;
        }
    }
}

/// Fixed 16-slot payload-local style table with round-robin overwrite.
/// Slot 0 starts pre-populated with the default style `[0; 5]`; reusing a
/// slot emits `0xE0 + slot` without rotating any indices.
struct Palette {
    slots: [Style; 16],
    active: Style,
    next: usize,
}
impl Default for Palette {
    fn default() -> Self {
        Self {
            slots: [[0; 5]; 16],
            active: [0; 5],
            next: 1,
        }
    }
}
impl Palette {
    fn write(&mut self, out: &mut Vec<u8>, style: Style) {
        if self.active == style {
            return;
        }
        if let Some(i) = self.slots.iter().position(|s| *s == style) {
            out.push(0xe0 + i as u8);
            self.active = style;
        } else {
            out.push(0xf3);
            let mask = out.len();
            out.push(0);
            for (i, v) in style.into_iter().enumerate() {
                if v != 0 {
                    out[mask] |= 1 << i;
                    if RGB[i] != 0 && (16384..=0x1000100).contains(&v) {
                        out[mask] |= RGB[i];
                        out.extend_from_slice(&(v - TRUECOLOR_BASE).to_le_bytes()[..3]);
                    } else {
                        put_varint(out, u64::from(v));
                    }
                }
            }
            self.slots[self.next] = style;
            self.next = (self.next + 1) & 15;
            self.active = style;
        }
    }
}

pub fn encode_spatial_xor(prev: &Screen, curr: &Screen, rows: Option<(u16, u16)>) -> Vec<u8> {
    let w = usize::from(curr.cols);
    encode_cell_xor(
        prev,
        curr,
        rows.map(|(a, b)| (a as usize * w, (b as usize + 1) * w)),
    )
}

pub fn encode_spatial_keyframe(grid: &Screen) -> Vec<u8> {
    encode_cell_xor(&Screen::new(0, grid.cols), grid, None)
}

/// Encode a combined Full Keyframe where the first occurrence of each non-ASCII
/// glyph emits `0xF5` + inline bit-packed UTF-8 (defining `glyph #0, #1, ...`),
/// and subsequent occurrences use `0xC0..0xDF` repeat or `0xF0` substitute IDs.
/// Assumes `grid` and `glyphs` have already been repacked via `repack_from_grid`.
pub fn encode_combined_keyframe(grid: &Screen, glyphs: &GlyphTable) -> Vec<u8> {
    if grid.cells() == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut palette = Palette::default();
    let mut seen_slots = 0usize;
    let mut last = [0u32; 6];
    let mut n = 0u8;
    let mut pos = 0usize;
    for (i, &b) in grid.data.iter().enumerate() {
        if b == [0; 6] {
            continue;
        }
        let mut d = b;
        d[0] = wire(b[0]);
        let inline_text = if b[0] >= GLYPH_FIRST_NON_ASCII {
            let slot = (b[0] - GLYPH_FIRST_NON_ASCII) as usize;
            if slot == seen_slots {
                let s = glyphs.raw_entry(b[0]);
                if !s.is_empty() {
                    seen_slots += 1;
                    Some(s)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if inline_text.is_none() && pos == i && last == d {
            n += 1;
            if n == 32 {
                out.push(0xdf);
                n = 0;
            }
        } else {
            if n > 0 {
                out.push(0xbf + n);
                n = 0;
            }
            skip(&mut out, i - pos, i, grid.cols);
            palette.write(&mut out, d[1..].try_into().unwrap());
            if let Some(s) = inline_text {
                write_inline_glyph(&mut out, s);
            } else if d[0] < 128 {
                out.push(d[0] as u8);
            } else {
                out.push(0xf0);
                put_varint(&mut out, u64::from(d[0] - 128));
            }
            last = d;
        }
        pos = i + 1;
    }
    if n > 0 {
        out.push(0xbf + n);
    }
    if !out.is_empty() {
        out.push(0xff);
    }
    out
}

fn write_inline_glyph(out: &mut Vec<u8>, s: &str) {
    out.push(0xf5);
    let b = s.as_bytes();
    let single_utf8 = !b.is_empty()
        && b[0] >= 0xc2
        && b[0] <= 0xf4
        && s.chars().nth(1).is_none();
    if single_utf8 {
        out.extend_from_slice(b);
    } else if !b.is_empty() && b.len() <= 0xc1 {
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    } else {
        out.push(0);
        put_varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }
}

pub(super) fn encode_cell_xor(
    prev: &Screen,
    curr: &Screen,
    bounds: Option<(usize, usize)>,
) -> Vec<u8> {
    encode_until(prev, curr, bounds, usize::MAX)
}

pub(super) fn encode_cell_xor_counted(
    prev: &Screen,
    curr: &Screen,
    bounds: Option<(usize, usize)>,
) -> (Vec<u8>, usize) {
    encode_until_counted(prev, curr, bounds, usize::MAX)
}

pub(super) fn encode_until(
    prev: &Screen,
    curr: &Screen,
    bounds: Option<(usize, usize)>,
    limit: usize,
) -> Vec<u8> {
    encode_until_counted(prev, curr, bounds, limit).0
}

fn encode_until_counted(
    prev: &Screen,
    curr: &Screen,
    bounds: Option<(usize, usize)>,
    limit: usize,
) -> (Vec<u8>, usize) {
    if curr.cells() == 0 {
        return (Vec::new(), 0);
    }
    let (lo, hi) = bounds.unwrap_or((0, curr.cells()));
    let mut out = Vec::new();
    let mut palette = Palette::default();
    let mut last = [0; 6];
    let mut n = 0u8;
    let mut pos = 0;
    let mut diff_cells = 0usize;
    for i in lo..hi.min(curr.cells()) {
        if out.len() >= limit {
            break;
        }
        let a = prev.data.get(i).copied().unwrap_or_default();
        let b = curr.data[i];
        if a == b {
            continue;
        }
        diff_cells += 1;
        let mut d: [u32; 6] = std::array::from_fn(|k| a[k] ^ b[k]);
        d[0] = wire(a[0]) ^ wire(b[0]);
        if pos == i && last == d {
            n += 1;
            if n == 32 {
                out.push(0xdf);
                n = 0;
            }
        } else {
            if n > 0 {
                out.push(0xbf + n);
                n = 0;
            }
            skip(&mut out, i - pos, i, curr.cols);
            palette.write(&mut out, d[1..].try_into().unwrap());
            if d[0] < 128 {
                out.push(d[0] as u8);
            } else {
                out.push(0xf0);
                put_varint(&mut out, u64::from(d[0] - 128));
            }
            last = d;
        }
        pos = i + 1;
    }
    if n > 0 {
        out.push(0xbf + n);
    }
    if !out.is_empty() {
        out.push(0xff);
    }
    (out, diff_cells)
}

/// Encode an ordered sequence of individual cell indices (including arbitrary
/// backward/vertical jumps) using exact orthogonal relative moves (`0xF2`).
pub(super) fn encode_cell_order_xor(grid: &Screen, indices: &[usize]) -> Vec<u8> {
    if grid.cells() == 0 || indices.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut palette = Palette::default();
    let mut pos = 0usize;
    for &idx in indices {
        let Some(&b) = grid.data.get(idx) else { continue; };
        if b == [0; 6] {
            continue;
        }
        let mut d = b;
        d[0] = wire(b[0]);
        emit_orthogonal_move(&mut out, pos, idx, grid.cols);
        palette.write(&mut out, d[1..].try_into().unwrap());
        if d[0] < 128 {
            out.push(d[0] as u8);
        } else {
            out.push(0xf0);
            put_varint(&mut out, u64::from(d[0] - 128));
        }
        pos = idx + 1;
    }
    if !out.is_empty() {
        out.push(0xff);
    }
    out
}
