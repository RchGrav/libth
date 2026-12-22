//! Reversible row-major cell instructions. The damage offset is private
//! to this instruction stream and is never the terminal cursor.
use super::{get_varint, layers::Screen, put_varint};
use crate::{Error, Result};

type Style = [u32; 5];
// High F3 mask bits select packed RGB in FG, BG and underline respectively.
// A residual outside the literal RGB interval still uses a full varint.
const RGB: [u8; 5] = [32, 64, 0, 128, 0];

// The VT uses compact printable IDs 1..95. XOR in ASCII space so a
// literal on a blank screen is the actual character byte.
fn wire(id: u32) -> u32 {
    match id {
        0 => 0,
        1..=95 => id + 31,
        _ => id + 32,
    }
}
fn internal(id: u32) -> Result<u32> {
    match id {
        0 => Ok(0),
        32..=126 => Ok(id - 31),
        128.. => Ok(id - 32),
        _ => Err(Error::Corrupt),
    }
}

fn skip(o: &mut Vec<u8>, mut n: usize, at: usize, cols: u16) {
    if n > 65535 {
        o.push(0xf2);
        o.extend_from_slice(&((at / cols as usize) as u16).to_le_bytes());
        o.extend_from_slice(&((at % cols as usize) as u16).to_le_bytes());
    } else if n > 128 {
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

#[derive(Default)]
struct Palette([Style; 16]);
impl Palette {
    fn select(&mut self, slot: usize, style: Style) {
        self.0[..=slot].rotate_right(1);
        self.0[0] = style;
    }
    fn write(&mut self, out: &mut Vec<u8>, style: Style) {
        if self.0[0] == style {
            return;
        }
        if let Some(i) = self.0.iter().position(|s| *s == style) {
            out.push(0xe0 + i as u8);
            self.select(i, style);
        } else {
            out.push(0xf3);
            let mask = out.len();
            out.push(0);
            for (i, v) in style.into_iter().enumerate() {
                if v != 0 {
                    out[mask] |= 1 << i;
                    if RGB[i] != 0 && (16384..=0x10000ff).contains(&v) {
                        out[mask] |= RGB[i];
                        out.extend_from_slice(&(v - 256).to_le_bytes()[..3]);
                    } else {
                        put_varint(out, u64::from(v));
                    }
                }
            }
            self.select(15, style);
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
                out.push(d[0] as u8)
            } else {
                out.push(0xf0);
                // F0 implies at least 128. A glyph on a blank cell
                // now carries its zero-based dictionary slot.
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
        out.push(0xff)
    }
    (out, diff_cells)
}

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
pub fn apply_spatial_xor(grid: &mut Screen, src: &[u8]) -> Result<()> {
    apply::<false>(grid, src)
}

/// Full pictures start blank and the encoder visits each cell once. Repeats
/// can fill an entire span without reading its old value at every cell.
pub(super) fn read_full(grid: &mut Screen, src: &[u8]) -> Result<()> {
    apply::<true>(grid, src)
}

// Maintain recency by moving the 16 one-byte indexes only. A dense
// truecolor frame may install a different 20-byte style at every cell.
struct StyleReader {
    values: [Style; 16],
    order: [u8; 16],
}
impl StyleReader {
    fn select(&mut self, i: usize) -> usize {
        let slot = self.order[i];
        self.order.copy_within(..i, 1);
        self.order[0] = slot;
        slot as usize
    }
}

fn apply<const FULL: bool>(grid: &mut Screen, mut src: &[u8]) -> Result<()> {
    if src.is_empty() {
        return Ok(());
    }
    let size = grid.cells();
    let mut p = StyleReader {
        values: [[0; 5]; 16],
        order: std::array::from_fn(|i| i as u8),
    };
    let mut active = [0; 5];
    let mut at = 0usize;
    let mut glyph = 0;
    while let Some((&b, rest)) = src.split_first() {
        // Full pictures start on blank cells. A run of printable
        // literals can share bounds checks and a single style fill.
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
                let i = usize::from(b & 15);
                let slot = p.select(i);
                active = p.values[slot];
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
                let y = word(&mut src)?;
                let x = word(&mut src)?;
                if x >= grid.cols || y >= grid.rows {
                    return Err(Error::Corrupt);
                }
                let offset = grid.idx(y, x);
                if FULL && offset < at {
                    return Err(Error::Corrupt);
                }
                at = offset;
                0
            }
            0xf3 => {
                let (&mask, tail) = src.split_first().ok_or(Error::Corrupt)?;
                src = tail;
                // Truecolor foreground and background with no additional
                // style fields are contiguous. Check the pair only once.
                let mut style = [0; 5];
                if mask == 0x63 {
                    let (&[a, b, c, d, e, f], tail) =
                        src.split_first_chunk::<6>().ok_or(Error::Corrupt)?;
                    style[0] = 256 + u32::from_le_bytes([a, b, c, 0]);
                    style[1] = 256 + u32::from_le_bytes([d, e, f, 0]);
                    src = tail;
                } else {
                    for (i, v) in style.iter_mut().enumerate() {
                        if mask & RGB[i] != 0 {
                            if mask & (1 << i) == 0 {
                                return Err(Error::Corrupt);
                            }
                            let (&[r, g, b], tail) =
                                src.split_first_chunk::<3>().ok_or(Error::Corrupt)?;
                            *v = 256 + u32::from_le_bytes([r, g, b, 0]);
                            src = tail;
                        } else if mask & (1 << i) != 0 {
                            *v = number(&mut src)?
                        }
                    }
                }
                let slot = p.select(15);
                p.values[slot] = style;
                active = style;
                0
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
/// Decode a cell XOR stream into ordered `(cell_idx, xor_delta)` tuples for
/// progressive reverse peeling of `SUBBEAT_RUN_FLAG` contiguous runs.
pub(super) fn decode_xor_cells(cols: u16, rows: u16, mut src: &[u8]) -> Result<Vec<(usize, [u32; 6])>> {
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let size = usize::from(cols) * usize::from(rows);
    let mut p = StyleReader { values: [[0; 5]; 16], order: std::array::from_fn(|i| i as u8) };
    let mut active = [0; 5];
    let mut at = 0usize;
    let mut glyph = 0u32;
    let mut out = Vec::new();
    while let Some((&b, rest)) = src.split_first() {
        src = rest;
        let count = match b {
            0..=127 => { glyph = u32::from(b); 1 }
            128..=191 => { at += usize::from(b - 127); 0 }
            192..=223 => usize::from(b - 191),
            224..=239 => { let slot = p.select(usize::from(b & 15)); active = p.values[slot]; 0 }
            0xf0 => { glyph = number(&mut src)?.checked_add(128).ok_or(Error::Corrupt)?; 1 }
            0xf1 => { at += word(&mut src)? as usize; 0 }
            0xf2 => {
                let y = word(&mut src)?;
                let x = word(&mut src)?;
                if x >= cols || y >= rows { return Err(Error::Corrupt); }
                at = usize::from(y) * usize::from(cols) + usize::from(x);
                0
            }
            0xf3 => {
                let (&mask, tail) = src.split_first().ok_or(Error::Corrupt)?;
                src = tail;
                let mut style = [0; 5];
                for (i, v) in style.iter_mut().enumerate() {
                    if mask & RGB[i] != 0 {
                        if mask & (1 << i) == 0 { return Err(Error::Corrupt); }
                        let (&[r, g, b], tail) = src.split_first_chunk::<3>().ok_or(Error::Corrupt)?;
                        *v = 256 + u32::from_le_bytes([r, g, b, 0]);
                        src = tail;
                    } else if mask & (1 << i) != 0 {
                        *v = number(&mut src)?;
                    }
                }
                let slot = p.select(15);
                p.values[slot] = style;
                active = style;
                0
            }
            0xff if src.is_empty() => return Ok(out),
            _ => return Err(Error::Corrupt),
        };
        if at + count > size { return Err(Error::Corrupt); }
        for k in 0..count {
            out.push((at + k, [glyph, active[0], active[1], active[2], active[3], active[4]]));
        }
        at += count;
    }
    Err(Error::Corrupt)
}

/// Apply one `(cell_idx, wire_xor_delta)` tuple onto `grid` (self-inverse).
pub(super) fn xor_one_cell(grid: &mut Screen, idx: usize, d: [u32; 6]) -> Result<()> {
    let cell = grid.data.get_mut(idx).ok_or(Error::Corrupt)?;
    cell[0] = internal(wire(cell[0]) ^ d[0])?;
    for (f, mask) in cell[1..].iter_mut().zip(&d[1..]) {
        *f ^= *mask;
    }
    Ok(())
}

/// Detect a vertical scroll in `prev -> curr` and encode as a bijective circular
/// row rotation `[top..=bot]` by `k` plus a residual cell XOR delta.
/// Returns `Some((top, bot, k, xor_payload))` only when strictly smaller than `raw_xor_len`.
pub fn detect_spatial_rotate(
    prev: &mut Screen,
    curr: &Screen,
    raw_xor_len: usize,
) -> Option<(u16, u16, i16, Vec<u8>)> {
    if raw_xor_len <= 5 || prev.rows != curr.rows || prev.cols != curr.cols || prev.rows < 4 {
        return None;
    }
    let rows = usize::from(prev.rows);
    // Compare slices directly. Most candidate shifts fail on the
    // first glyph span, without hashing every byte of both pictures.
    let cols = usize::from(prev.cols);
    let same = |p: usize, c: usize| {
        let (a, b) = (p * cols, c * cols);
        prev.data[a..a + cols]
            .iter()
            .zip(&curr.data[b..b + cols])
            .all(|(l, r)| l == r)
    };
    let mut top = 0usize;
    while top < rows && same(top, top) {
        top += 1;
    }
    if top >= rows {
        return None;
    }
    let mut bot = rows - 1;
    while bot > top && same(bot, bot) {
        bot -= 1;
    }
    let span = bot - top + 1;
    if span < 4 {
        return None;
    }
    let max_k = (span / 2).min(12) as i32;
    let mut best_k = 0i32;
    let mut best_matches = 0usize;
    let mut best_bounds = (top, bot);
    for k in -max_k..=max_k {
        if k == 0 {
            continue;
        }
        let ak = k.unsigned_abs() as usize;
        let mut matched = 0usize;
        let mut lo = usize::MAX;
        let mut hi = 0usize;
        for r in top..=(bot - ak) {
            let (pr, cr) = if k > 0 { (r + ak, r) } else { (r, r + ak) };
            if same(pr, cr) && !prev.row_is_blank(pr as u16) {
                matched += 1;
                lo = lo.min(pr.min(cr));
                hi = hi.max(pr.max(cr));
            }
        }
        if matched > best_matches {
            best_matches = matched;
            best_k = k;
            best_bounds = (lo, hi);
        }
    }
    if best_matches < 3 {
        return None;
    }
    let (rt, rb) = best_bounds;
    if rb <= rt {
        return None;
    }
    // Trial the shift on the comparison grid, then restore the base.
    prev.rotate_rows(rt as u16, rb as u16, best_k);
    let delta = encode_spatial_xor(prev, curr, None);
    prev.rotate_rows(rt as u16, rb as u16, -best_k);
    if super::rotation::cost(rt as u16, rb as u16, best_k as i16, delta.len()) < raw_xor_len {
        Some((rt as u16, rb as u16, best_k as i16, delta))
    } else {
        None
    }
}
