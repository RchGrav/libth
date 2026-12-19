//! A keyframe: the whole state, in layers, each layer in runs.
//!
//! A full keyframe stands alone. A diff holds, layer by layer, only the
//! stretches that differ from a full keyframe.

use super::mouse::MouseState;
use super::plane::Layer;
use super::{put_var, Cell, Rd, LAYERS};
use crate::{Error, Result};

/// The largest screen a keyframe may describe, in cells.
pub(crate) const MAX_CELLS: usize = 1 << 22;

pub(crate) fn valid_size(rows: u16, cols: u16) -> bool {
    rows != 0 && cols != 0 && usize::from(rows) * usize::from(cols) <= MAX_CELLS
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Screen {
    pub layers: [Layer; LAYERS],
}

impl Screen {
    fn new(cells: usize) -> Screen {
        Screen { layers: std::array::from_fn(|_| Layer::new(cells)) }
    }
    pub fn cell(&self, i: usize) -> Cell {
        std::array::from_fn(|l| self.layers[l].get(i))
    }
    pub fn set(&mut self, i: usize, c: &Cell) {
        for (layer, v) in self.layers.iter_mut().zip(c) {
            layer.set(i, *v);
        }
    }
}

/// Everything a player needs to draw one moment.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame {
    pub rows: u16,
    pub cols: u16,
    /// 0 the primary screen, 1 the alternate.
    pub screens: [Screen; 2],
    pub active: u8,
    pub cursor: (u16, u16),
    /// Bit 0 visible, bit 1 blink, bits 2-3 the shape.
    pub cursor_flags: u8,
    /// State that is not cells (title, palette, modes), as the host packs it.
    pub extra: Vec<u8>,
    /// Mouse layer checkpoint state (0 bytes in keyframe when unused).
    pub mouse: MouseState,
}

impl Frame {
    /// BM6T bit 1 records whether the application requested mouse reports.
    pub(crate) fn mouse_reporting(&self) -> bool {
        matches!(self.extra.strip_prefix(b"\0BM6T"), Some([flags, ..]) if flags & 2 != 0)
    }

    pub fn new(rows: u16, cols: u16) -> Frame {
        let cells = usize::from(rows) * usize::from(cols);
        Frame { rows, cols, screens: [Screen::new(cells), Screen::new(cells)], active: 0, cursor: (0, 0), cursor_flags: 1, extra: Vec::new(), mouse: MouseState::default() }
    }

    pub fn cells(&self) -> usize {
        usize::from(self.rows) * usize::from(self.cols)
    }

    pub fn index(&self, row: u16, col: u16) -> usize {
        usize::from(row) * usize::from(self.cols) + usize::from(col)
    }

    /// A new size. Cells that are in both sizes keep their content.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let mut next = Frame::new(rows, cols);
        for s in 0..2 {
            for l in 0..LAYERS {
                for r in 0..rows.min(self.rows) {
                    let n = usize::from(cols.min(self.cols));
                    let (a, b) = (self.index(r, 0), next.index(r, 0));
                    next.screens[s].layers[l].copy(b, &self.screens[s].layers[l], a..a + n);
                }
            }
        }
        next.active = self.active;
        next.cursor = (self.cursor.0.min(rows.saturating_sub(1)), self.cursor.1.min(cols.saturating_sub(1)));
        next.cursor_flags = self.cursor_flags;
        next.extra = std::mem::take(&mut self.extra);
        // OP_RESIZE never clamps or resets the mouse coordinate reference.
        next.mouse = self.mouse;
        *self = next;
    }

    fn head(&self, out: &mut Vec<u8>, full: bool, extra: bool, mouse: bool) {
        out.push(
            u8::from(full)
                | (self.active & 1) << 1
                | u8::from(extra) << 2
                | (self.cursor_flags & 15) << 3
                | u8::from(mouse) << 7,
        );
        for v in [self.rows, self.cols, self.cursor.0, self.cursor.1] {
            put_var(out, u64::from(v));
        }
        if extra {
            put_var(out, self.extra.len() as u64);
            out.extend_from_slice(&self.extra);
        }
        if mouse {
            self.mouse.encode_checkpoint(out);
        }
    }

    pub fn encode_full(&self, out: &mut Vec<u8>) {
        self.head(out, true, true, !self.mouse.is_unused());
        for s in &self.screens {
            for layer in &s.layers {
                put_runs(out, layer, 0, layer.len());
            }
        }
    }

    /// The difference from `base`. False, and nothing written, when the two
    /// differ in size: such a keyframe must be full.
    pub fn encode_diff(&self, base: &Frame, out: &mut Vec<u8>) -> bool {
        if (self.rows, self.cols) != (base.rows, base.cols) {
            return false;
        }
        self.head(out, false, self.extra != base.extra, self.mouse != base.mouse);
        for (s, b) in self.screens.iter().zip(&base.screens) {
            for (layer, was) in s.layers.iter().zip(&b.layers) {
                put_diff(out, was, layer);
            }
        }
        true
    }

    /// Reads one keyframe. A diff needs the full keyframe it was made from.
    pub(crate) fn decode(rd: &mut Rd, base: Option<&Frame>) -> Result<Frame> {
        let flags = rd.byte()?;
        let full = flags & 1 != 0;
        let mut v = [0u16; 4];
        for x in &mut v {
            *x = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        }
        let [rows, cols, crow, ccol] = v;
        if !valid_size(rows, cols) {
            return Err(Error::Corrupt);
        }
        let mut f = if full {
            Frame::new(rows, cols)
        } else {
            let b = base.ok_or(Error::Corrupt)?;
            if (b.rows, b.cols) != (rows, cols) {
                return Err(Error::Corrupt);
            }
            b.clone()
        };
        f.active = flags >> 1 & 1;
        f.cursor_flags = flags >> 3 & 15;
        f.cursor = (crow, ccol);
        if flags & 4 != 0 {
            let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
            f.extra = rd.take(n)?.to_vec();
        }
        if flags & 0x80 != 0 {
            f.mouse = MouseState::decode_checkpoint(rd)?;
        }
        for s in &mut f.screens {
            for layer in &mut s.layers {
                if full {
                    get_runs(rd, layer, 0, layer.len())?;
                } else {
                    get_diff(rd, layer)?;
                }
            }
        }
        Ok(f)
    }

    /// Skips one keyframe and returns its column count without allocating.
    pub(crate) fn skip(rd: &mut Rd) -> Result<u16> {
        let flags = rd.byte()?;
        let full = flags & 1 != 0;
        let rows = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let cols = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let _crow = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let _ccol = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let cells = usize::from(rows) * usize::from(cols);
        if !valid_size(rows, cols) {
            return Err(Error::Corrupt);
        }
        if flags & 4 != 0 {
            let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
            rd.take(n)?;
        }
        if flags & 0x80 != 0 {
            let _ = MouseState::decode_checkpoint(rd)?;
        }
        for _ in 0..2 * LAYERS {
            if full {
                skip_runs(rd, cells)?;
            } else {
                skip_diff(rd, cells)?;
            }
        }
        Ok(cols)
    }
}

fn skip_runs(rd: &mut Rd, len: usize) -> Result<()> {
    let mut i = 0;
    while i < len {
        let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        rd.var32()?;
        i = i.checked_add(n).filter(|&e| n > 0 && e <= len).ok_or(Error::Corrupt)?;
    }
    Ok(())
}

fn skip_diff(rd: &mut Rd, len: usize) -> Result<()> {
    let mut pos = 0;
    while pos < len {
        let skip = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        pos = pos.checked_add(skip).filter(|&p| p <= len).ok_or(Error::Corrupt)?;
        if pos == len {
            break;
        }
        let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let end = pos.checked_add(n).filter(|&e| n > 0 && e <= len).ok_or(Error::Corrupt)?;
        skip_runs(rd, n)?;
        pos = end;
    }
    Ok(())
}

fn put_runs(out: &mut Vec<u8>, vals: &Layer, mut i: usize, end: usize) {
    if vals.bytes() == 0 && i < end { put_var(out, (end - i) as u64); out.push(0); return; }
    while i < end {
        let mut j = i + 1;
        while j < end && vals.get(j) == vals.get(i) {
            j += 1;
        }
        put_var(out, (j - i) as u64);
        put_var(out, u64::from(vals.get(i)));
        i = j;
    }
}

fn get_runs(rd: &mut Rd, dst: &mut Layer, mut i: usize, limit: usize) -> Result<()> {
    while i < limit {
        let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let v = rd.var32()?;
        let end = i.checked_add(n).filter(|&e| n > 0 && e <= limit).ok_or(Error::Corrupt)?;
        dst.fill(i..end, v);
        i = end;
    }
    Ok(())
}

/// Stretches closer than this are written as one: a new stretch costs two
/// numbers.
const JOIN: usize = 3;

fn put_diff(out: &mut Vec<u8>, base: &Layer, cur: &Layer) {
    let n = cur.len();
    let mut pos = 0;
    while pos < n {
        let Some(i) = (pos..n).find(|&i| cur.get(i) != base.get(i)) else {
            put_var(out, (n - pos) as u64);
            return;
        };
        let (mut j, mut same) = (i + 1, 0);
        let mut end = j;
        while j < n && same < JOIN {
            if cur.get(j) != base.get(j) {
                same = 0;
                end = j + 1;
            } else {
                same += 1;
            }
            j += 1;
        }
        put_var(out, (i - pos) as u64);
        put_var(out, (end - i) as u64);
        put_runs(out, cur, i, end);
        pos = end;
    }
}

fn get_diff(rd: &mut Rd, dst: &mut Layer) -> Result<()> {
    let n = dst.len();
    let mut pos = 0;
    while pos < n {
        let skip = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        pos = pos.checked_add(skip).filter(|&p| p <= n).ok_or(Error::Corrupt)?;
        if pos == n {
            break;
        }
        let len = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
        let end = pos.checked_add(len).filter(|&e| len > 0 && e <= n).ok_or(Error::Corrupt)?;
        get_runs(rd, dst, pos, end)?;
        pos = end;
    }
    Ok(())
}
