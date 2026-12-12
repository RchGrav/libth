//! Dense atomic changes use a row-aligned bit mask, then separate glyph
//! and style streams. The cursor and pen stay at their previous positions.
use super::{frame::Frame, Rd};
use crate::{Error, Result};

pub(super) const OP_BITMAP_GS: u8 = 246;

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn candidate(f: &Frame, rows: &[Option<Vec<super::Cell>>]) -> Option<Vec<u8>> {
    use super::put_var;
    use std::collections::HashMap;
    let cols = usize::from(f.cols);
    let stride = cols.div_ceil(8);
    let screen = &f.screens[usize::from(f.active)];
    if cols * rows.iter().flatten().count() < 512 { return None; }
    let mut mask = vec![0; stride * rows.len()];
    let mut glyphs = Vec::new();
    let mut ids = Vec::new();
    let mut styles = Vec::new();
    let mut dict = HashMap::new();
    for (y, row) in rows.iter().enumerate() {
        let Some(row) = row else { continue };
        for (x, cell) in row.iter().enumerate() {
            if *cell == screen.cell(y * cols + x) { continue; }
            mask[y * stride + x / 8] |= 1 << (x % 8);
            put_var(&mut glyphs, u64::from(cell[0]));
            let next = dict.len() as u64;
            let id = dict.entry(&cell[1..]).or_insert_with(|| {
                for &v in &cell[1..] { put_var(&mut styles, u64::from(v)); }
                next
            });
            put_var(&mut ids, *id);
        }
    }
    if ids.len() < 512 || dict.len() < 8 { return None; }
    put_var(&mut mask, dict.len() as u64);
    mask.extend(styles);
    mask.extend(glyphs);
    mask.extend(ids);
    let mut out = vec![OP_BITMAP_GS];
    put_var(&mut out, mask.len() as u64);
    out.extend(mask);
    Some(out)
}

pub(super) fn apply(rd: &mut Rd, frame: &mut Frame, glyph_count: u32) -> Result<()> {
    let len = rd.var32()? as usize;
    let mut data = Rd::new(rd.take(len)?);
    let cols = usize::from(frame.cols);
    let stride = cols.div_ceil(8);
    let mask = data.take(stride * usize::from(frame.rows))?;
    let n = data.var32()? as usize;
    if n > cols * usize::from(frame.rows) { return Err(Error::Corrupt); }
    let mut styles = Vec::new();
    for _ in 0..n {
        let mut cell = [0; 6];
        for v in &mut cell[1..] { *v = data.var32()?; }
        styles.push(cell);
    }
    let mut glyphs = Rd { b: data.b, i: data.i };
    for &byte in mask {
        for _ in 0..byte.count_ones() { data.var32()?; }
    }
    let screen = &mut frame.screens[usize::from(frame.active)];
    for (i, &byte) in mask.iter().enumerate() {
        for bit in 0..8 {
            if byte & (1 << bit) == 0 { continue; }
            let x = i % stride * 8 + bit;
            let mut cell = *styles.get(data.var32()? as usize).ok_or(Error::Corrupt)?;
            cell[0] = glyphs.var32()?;
            if x >= cols || cell[0] >= glyph_count { return Err(Error::Corrupt); }
            screen.set(i / stride * cols + x, &cell);
        }
    }
    if !data.end() { return Err(Error::Corrupt); }
    Ok(())
}
