//! Reversible row-major cell XOR and combined `0xF5` inline-glyph Full Keyframe
//! decoders for `Screen` grids and progressive sub-beat runs.

use super::{
    color::TRUECOLOR_BASE,
    get_varint,
    glyphs::{GlyphTable, GLYPH_FIRST_NON_ASCII, MAX_GRAPHEME_BYTES},
    layers::Screen,
    rle::{internal, wire, Style, RGB},
};
use crate::{Error, Result};

fn word(src: &mut &[u8]) -> Result<u16> {
    let (v, tail) = src.split_first_chunk::<2>().ok_or(Error::Corrupt)?;
    *src = tail;
    Ok(u16::from_le_bytes(*v))
}

fn number(src: &mut &[u8]) -> Result<u32> {
    if let Some((&b, tail)) = src.split_first() {
        if b < 128 {
            *src = tail;
            return Ok(u32::from(b));
        }
    }
    let (v, n) = get_varint(src).ok_or(Error::Corrupt)?;
    *src = &src[n..];
    v.try_into().map_err(|_| Error::Corrupt)
}

fn decode_inline_string(src: &mut &[u8]) -> Result<String> {
    let (&lead, rest) = src.split_first().ok_or(Error::Corrupt)?;
    *src = rest;
    match lead {
        0xc2..=0xf4 => {
            let total = if lead >= 0xf0 {
                4
            } else if lead >= 0xe0 {
                3
            } else {
                2
            };
            let rem = total - 1;
            if src.len() < rem {
                return Err(Error::Corrupt);
            }
            let mut buf = [0u8; 4];
            buf[0] = lead;
            buf[1..total].copy_from_slice(&src[..rem]);
            *src = &src[rem..];
            Ok(std::str::from_utf8(&buf[..total])
                .map_err(|_| Error::Corrupt)?
                .to_owned())
        }
        0x01..=0xc1 => {
            let n = usize::from(lead);
            if src.len() < n {
                return Err(Error::Corrupt);
            }
            let (bytes, tail) = src.split_at(n);
            *src = tail;
            Ok(std::str::from_utf8(bytes)
                .map_err(|_| Error::Corrupt)?
                .to_owned())
        }
        0x00 => {
            let n = number(src)? as usize;
            if n == 0 || n > MAX_GRAPHEME_BYTES || src.len() < n {
                return Err(Error::Corrupt);
            }
            let (bytes, tail) = src.split_at(n);
            *src = tail;
            Ok(std::str::from_utf8(bytes)
                .map_err(|_| Error::Corrupt)?
                .to_owned())
        }
        _ => Err(Error::Corrupt),
    }
}

pub fn apply_spatial_xor(grid: &mut Screen, src: &[u8]) -> Result<()> {
    apply::<false>(grid, src, None)
}

pub(super) fn read_full(grid: &mut Screen, src: &[u8]) -> Result<()> {
    apply::<true>(grid, src, None)
}

/// Load a Full Keyframe, populating `glyphs` from any inline `0xF5` real UTF-8
/// definitions and writing integer substitutes into `grid` in memory.
pub fn read_full_with_glyphs(
    grid: &mut Screen,
    src: &[u8],
    glyphs: &mut GlyphTable,
) -> Result<bool> {
    let has_inline = count_inline_glyphs(src) > 0;
    if has_inline {
        glyphs.clear_for_keyframe();
    }
    apply::<true>(grid, src, Some(glyphs))?;
    Ok(has_inline)
}

pub(crate) fn count_inline_glyphs(mut src: &[u8]) -> usize {
    let mut count = 0usize;
    while let Some((&b, rest)) = src.split_first() {
        src = rest;
        match b {
            0..=239 => {}
            0xf0 => {
                if number(&mut src).is_err() {
                    break;
                }
            }
            0xf1 => {
                if src.len() < 2 {
                    break;
                }
                src = &src[2..];
            }
            0xf2 => {
                let Some((&hdr, tail)) = src.split_first() else {
                    break;
                };
                src = tail;
                if (hdr & 0x3f) == 63 {
                    if src.len() < 2 {
                        break;
                    }
                    src = &src[2..];
                }
            }
            0xf3 => {
                let Some((&mask, tail)) = src.split_first() else {
                    break;
                };
                src = tail;
                for (i, &rbit) in RGB.iter().enumerate() {
                    if rbit != 0 && (mask & rbit) != 0 {
                        if src.len() < 3 {
                            return count;
                        }
                        src = &src[3..];
                    } else if (mask & (1 << i)) != 0 && number(&mut src).is_err() {
                        return count;
                    }
                }
            }
            0xf5 => {
                if decode_inline_string(&mut src).is_err() {
                    break;
                }
                count += 1;
            }
            0xff => break,
            _ => break,
        }
    }
    count
}

struct StyleReader {
    values: [Style; 16],
    next: usize,
}
impl Default for StyleReader {
    fn default() -> Self {
        Self {
            values: [[0; 5]; 16],
            next: 1,
        }
    }
}
impl StyleReader {
    #[inline]
    fn push(&mut self, style: Style) {
        self.values[self.next] = style;
        self.next = (self.next + 1) & 15;
    }
}

fn step_orthogonal(
    at: usize,
    cols: usize,
    rows: usize,
    allow_back: bool,
    src: &mut &[u8],
) -> Result<usize> {
    let (&hdr, tail) = src.split_first().ok_or(Error::Corrupt)?;
    *src = tail;
    let dir = hdr >> 6;
    let lo = hdr & 0x3f;
    let mag = if lo < 63 {
        usize::from(lo) + 1
    } else {
        let w = usize::from(word(src)?);
        if w == 0 {
            return Err(Error::Corrupt);
        }
        w
    };
    if cols == 0 {
        return Err(Error::Corrupt);
    }
    let (r, c) = (at / cols, at % cols);
    match dir {
        0 if allow_back && mag <= r => Ok(at - mag * cols),
        1 if r.checked_add(mag).is_some_and(|nr| nr < rows) => Ok(at + mag * cols),
        2 if allow_back && mag <= c => Ok(at - mag),
        3 if c.checked_add(mag).is_some_and(|nc| nc < cols) => Ok(at + mag),
        _ => Err(Error::Corrupt),
    }
}

fn apply<const FULL: bool>(
    grid: &mut Screen,
    mut src: &[u8],
    mut glyphs: Option<&mut GlyphTable>,
) -> Result<()> {
    if src.is_empty() {
        return Ok(());
    }
    let size = grid.cells();
    let mut p = StyleReader::default();
    let mut active = [0; 5];
    let mut at = 0usize;
    let mut glyph = 0u32;
    let mut next_inline = GLYPH_FIRST_NON_ASCII;
    while let Some((&b, rest)) = src.split_first() {
        if FULL && (32..=126).contains(&b) && rest.first().is_some_and(|v| (32..=126).contains(v)) {
            let n = src.iter().take_while(|&&c| (32..=126).contains(&c)).count();
            let end = at + n;
            if end > size {
                return Err(Error::Corrupt);
            }
            for (dst, &ch) in grid.data[at..end].iter_mut().zip(src) {
                dst[0] = u32::from(ch - 31);
                dst[1..].copy_from_slice(&active);
            }
            at = end;
            glyph = src[n - 1].into();
            src = &src[n..];
            continue;
        }
        src = rest;
        let count = match b {
            0..=127 => {
                glyph = u32::from(b);
                1
            }
            128..=191 => {
                at += usize::from(b - 127);
                0
            }
            192..=223 => usize::from(b - 191),
            224..=239 => {
                active = p.values[usize::from(b & 15)];
                0
            }
            0xf0 => {
                glyph = number(&mut src)?.checked_add(128).ok_or(Error::Corrupt)?;
                1
            }
            0xf1 => {
                at += word(&mut src)? as usize;
                0
            }
            0xf2 => {
                at = step_orthogonal(at, usize::from(grid.cols), usize::from(grid.rows), !FULL, &mut src)?;
                0
            }
            0xf3 => {
                let (&mask, tail) = src.split_first().ok_or(Error::Corrupt)?;
                src = tail;
                let mut style = [0; 5];
                if mask == 0x63 {
                    let (&[a, b, c, d, e, f], tail) =
                        src.split_first_chunk::<6>().ok_or(Error::Corrupt)?;
                    style[0] = TRUECOLOR_BASE + u32::from_le_bytes([a, b, c, 0]);
                    style[1] = TRUECOLOR_BASE + u32::from_le_bytes([d, e, f, 0]);
                    src = tail;
                } else {
                    for (i, v) in style.iter_mut().enumerate() {
                        if mask & RGB[i] != 0 {
                            if mask & (1 << i) == 0 {
                                return Err(Error::Corrupt);
                            }
                            let (&[r, g, b], tail) =
                                src.split_first_chunk::<3>().ok_or(Error::Corrupt)?;
                            *v = TRUECOLOR_BASE + u32::from_le_bytes([r, g, b, 0]);
                            src = tail;
                        } else if mask & (1 << i) != 0 {
                            *v = number(&mut src)?;
                        }
                    }
                }
                p.push(style);
                active = style;
                0
            }
            0xf5 if FULL => {
                let s = decode_inline_string(&mut src)?;
                let id = if let Some(g) = glyphs.as_deref_mut() {
                    g.push_keyframe_glyph(s)
                } else {
                    let id = next_inline;
                    next_inline += 1;
                    id
                };
                glyph = wire(id);
                1
            }
            0xff if src.is_empty() => return Ok(()),
            _ => return Err(Error::Corrupt),
        };
        if at + count > size {
            return Err(Error::Corrupt);
        }
        if count == 0 {
            continue;
        }
        if FULL {
            let mut cell = [0; 6];
            cell[0] = internal(glyph)?;
            cell[1..].copy_from_slice(&active);
            grid.data[at..at + count].fill(cell);
        } else {
            for cell in &mut grid.data[at..at + count] {
                cell[0] = internal(wire(cell[0]) ^ glyph)?;
                for (f, mask) in cell[1..].iter_mut().zip(active) {
                    *f ^= mask;
                }
            }
        }
        at += count;
    }
    Err(Error::Corrupt)
}

pub(crate) fn decode_xor_cells(
    cols: u16,
    rows: u16,
    mut src: &[u8],
) -> Result<Vec<(usize, [u32; 6])>> {
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let size = usize::from(cols) * usize::from(rows);
    let mut p = StyleReader::default();
    let mut active = [0; 5];
    let mut at = 0usize;
    let mut glyph = 0u32;
    let mut out = Vec::new();
    while let Some((&b, rest)) = src.split_first() {
        src = rest;
        let count = match b {
            0..=127 => {
                glyph = u32::from(b);
                1
            }
            128..=191 => {
                at += usize::from(b - 127);
                0
            }
            192..=223 => usize::from(b - 191),
            224..=239 => {
                active = p.values[usize::from(b & 15)];
                0
            }
            0xf0 => {
                glyph = number(&mut src)?.checked_add(128).ok_or(Error::Corrupt)?;
                1
            }
            0xf1 => {
                at += word(&mut src)? as usize;
                0
            }
            0xf2 => {
                at = step_orthogonal(at, usize::from(cols), usize::from(rows), true, &mut src)?;
                0
            }
            0xf3 => {
                let (&mask, tail) = src.split_first().ok_or(Error::Corrupt)?;
                src = tail;
                let mut style = [0; 5];
                for (i, v) in style.iter_mut().enumerate() {
                    if mask & RGB[i] != 0 {
                        if mask & (1 << i) == 0 {
                            return Err(Error::Corrupt);
                        }
                        let (&[r, g, b], tail) =
                            src.split_first_chunk::<3>().ok_or(Error::Corrupt)?;
                        *v = TRUECOLOR_BASE + u32::from_le_bytes([r, g, b, 0]);
                        src = tail;
                    } else if mask & (1 << i) != 0 {
                        *v = number(&mut src)?;
                    }
                }
                p.push(style);
                active = style;
                0
            }
            0xff if src.is_empty() => return Ok(out),
            _ => return Err(Error::Corrupt),
        };
        if at + count > size {
            return Err(Error::Corrupt);
        }
        for k in 0..count {
            out.push((
                at + k,
                [glyph, active[0], active[1], active[2], active[3], active[4]],
            ));
        }
        at += count;
    }
    Err(Error::Corrupt)
}

pub(crate) fn xor_one_cell(grid: &mut Screen, idx: usize, d: [u32; 6]) -> Result<()> {
    let cell = grid.data.get_mut(idx).ok_or(Error::Corrupt)?;
    cell[0] = internal(wire(cell[0]) ^ d[0])?;
    for (f, mask) in cell[1..].iter_mut().zip(&d[1..]) {
        *f ^= *mask;
    }
    Ok(())
}
