//! Space-preserving `MoveWriter` encoder & round-trip decoder (Experiment B1).
//!
//! When a cell is visually neutral blank (`L_GLYPH == 0` and no visible blank
//! attributes such as reverse, strike, or underline), `L_FG`, `L_ATTR`,
//! `L_UNDERLINE_COLOR`, and `L_LINK` are not emitted or reset on the pen. The
//! decoder normalizes blank cells back to `[0, 0, pen.set[L_BG], 0, 0, 0]`,
//! preserving exact 6-layer equivalence.

use super::frame::Frame;
use super::moves::{
    Pen, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_EXTRA, OP_GLYPH, OP_MOVE, OP_NEXT_ROW, OP_ONE,
    OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SET, PAGE,
};
use super::{put_var, unzig, zig, Cell, Rd, LAYERS, L_ATTR, L_BG, L_GLYPH};
use crate::{Error, Result};

/// Visible attribute bits that matter on a blank cell (reverse, strike, underline type).
const BLANK_VISIBLE_ATTR: u32 = 16 | 64 | (7 << 8);

pub(super) fn put_beats(out: &mut Vec<u8>, n: u32) {
    match n {
        0 => {}
        1 => out.push(OP_BEAT),
        n => {
            out.push(OP_BEATS);
            put_var(out, u64::from(n));
        }
    }
}

fn put_go(out: &mut Vec<u8>, f: &mut Frame, row: u16, col: u16) {
    if f.cursor == (row, col) {
        return;
    }
    if col == 0 && u32::from(row) == u32::from(f.cursor.0) + 1 {
        out.push(OP_NEXT_ROW);
    } else {
        out.push(OP_MOVE);
        put_var(out, zig(i64::from(row) - i64::from(f.cursor.0)));
        put_var(out, zig(i64::from(col) - i64::from(f.cursor.1)));
    }
    f.cursor = (row, col);
}

pub(super) fn put_scroll(out: &mut Vec<u8>, f: &mut Frame, top: u16, bottom: u16, k: i32) -> Result<()> {
    out.push(OP_SCROLL);
    put_var(out, u64::from(top));
    put_var(out, u64::from(bottom));
    put_var(out, zig(i64::from(k)));
    let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
    let n = k.unsigned_abs() as usize * usize::from(f.cols);
    let s = usize::from(f.active);
    for l in 0..LAYERS {
        let region = &mut f.screens[s].layers[l][a..b];
        let len = region.len();
        if k > 0 {
            region.copy_within(n.., 0);
            region[len - n..].fill(0);
        } else {
            region.copy_within(..len - n, n);
            region[..n].fill(0);
        }
    }
    Ok(())
}

pub(super) fn write_space_preserving(
    out: &mut Vec<u8>,
    pen: &mut Pen,
    f: &mut Frame,
    row: u16,
    col: u16,
    cells: &[Cell],
) -> usize {
    let s = usize::from(f.active);
    let base = f.index(row, col);
    let differs = |f: &Frame, i: usize| f.screens[s].cell(base + i) != cells[i];
    let mut flips_saved = 0usize;
    let mut i = 0;
    while i < cells.len() {
        if !differs(f, i) {
            i += 1;
            continue;
        }
        let (mut end, mut j, mut same) = (i + 1, i + 1, 0);
        while j < cells.len() && same < 3 {
            if differs(f, j) {
                same = 0;
                end = j + 1;
            } else {
                same += 1;
            }
            j += 1;
        }
        put_go(out, f, row, col + i as u16);
        let mut rep = 0u32;
        let flush = |out: &mut Vec<u8>, pen: &Pen, rep: &mut u32| {
            match (*rep, pen.last) {
                (0, _) | (_, None) => {}
                (1, Some(g)) if g / PAGE == pen.page => out.push((g % PAGE) as u8),
                (n, _) => {
                    out.push(OP_REPEAT);
                    put_var(out, u64::from(n));
                }
            }
            *rep = 0;
        };
        for k in i..end {
            let c = &cells[k];
            let neutral_blank = c[L_GLYPH] == 0 && (c[L_ATTR] & BLANK_VISIBLE_ATTR) == 0;
            for (l, &value) in c.iter().enumerate().skip(1) {
                if neutral_blank && l != L_BG {
                    // Must still clear visible blank attributes (reverse/strike/underline) if set on pen!
                    if l == L_ATTR && (pen.set[L_ATTR] & BLANK_VISIBLE_ATTR) != 0 {
                        flush(out, pen, &mut rep);
                        out.push(OP_SET + l as u8 - 1);
                        put_var(out, u64::from(value));
                        pen.set[l] = value;
                        continue;
                    }
                    if value != pen.set[l] {
                        flips_saved += 1;
                    }
                    continue;
                }
                if value != pen.set[l] {
                    flush(out, pen, &mut rep);
                    out.push(OP_SET + l as u8 - 1);
                    put_var(out, u64::from(value));
                    pen.set[l] = value;
                }
            }
            let g = c[L_GLYPH];
            if pen.last == Some(g) {
                rep += 1;
            } else {
                flush(out, pen, &mut rep);
                if g / PAGE == pen.page {
                    out.push((g % PAGE) as u8);
                } else if k + 1 < end && cells[k + 1][L_GLYPH] / PAGE == g / PAGE {
                    out.push(OP_PAGE);
                    put_var(out, u64::from(g / PAGE));
                    pen.page = g / PAGE;
                    out.push((g % PAGE) as u8);
                } else {
                    out.push(OP_GLYPH);
                    put_var(out, u64::from(g));
                }
                pen.last = Some(g);
            }
            f.screens[s].set(base + k, c);
        }
        flush(out, pen, &mut rep);
        f.cursor = (row, col + end as u16);
        i = end;
    }
    flips_saved
}

pub(super) fn decode_space_preserving(bytes: &[u8], mut f: Frame, glyph_count: u32) -> Result<Frame> {
    let mut rd = Rd::new(bytes);
    let mut pen = Pen::default();
    let put_cell = |f: &mut Frame, pen: &mut Pen, g: u32| -> Result<()> {
        let g = if g < glyph_count { g } else { 0 };
        let cell = if g == 0 {
            [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
        } else {
            let mut c = pen.set;
            c[L_GLYPH] = g;
            c
        };
        let s = usize::from(f.active);
        let idx = f.index(f.cursor.0, f.cursor.1);
        f.screens[s].set(idx, &cell);
        f.cursor.1 += 1;
        pen.last = Some(g);
        Ok(())
    };
    while !rd.end() {
        let op = rd.byte()?;
        match op {
            0..=223 => {
                let g = pen.page * PAGE + u32::from(op);
                put_cell(&mut f, &mut pen, g)?;
            }
            OP_BEAT | OP_ONE | OP_BELL => {}
            OP_BEATS => {
                rd.var32()?;
            }
            OP_MOVE => {
                let r = i64::from(f.cursor.0) + unzig(rd.var()?);
                let c = i64::from(f.cursor.1) + unzig(rd.var()?);
                f.cursor = (r as u16, c as u16);
            }
            OP_NEXT_ROW => f.cursor = (f.cursor.0 + 1, 0),
            228..=232 => pen.set[usize::from(op - OP_SET) + 1] = rd.var32()?,
            OP_SCROLL => {
                let top = rd.var()? as u16;
                let bottom = rd.var()? as u16;
                let k = unzig(rd.var()?) as i32;
                let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
                let n = k.unsigned_abs() as usize * usize::from(f.cols);
                let s = usize::from(f.active);
                for l in 0..LAYERS {
                    let region = &mut f.screens[s].layers[l][a..b];
                    let len = region.len();
                    if k > 0 {
                        region.copy_within(n.., 0);
                        region[len - n..].fill(0);
                    } else {
                        region.copy_within(..len - n, n);
                        region[..n].fill(0);
                    }
                }
            }
            OP_REPEAT => {
                let g = pen.last.ok_or(Error::Corrupt)?;
                for _ in 0..rd.var32()? {
                    put_cell(&mut f, &mut pen, g)?;
                }
            }
            OP_PAGE => pen.page = rd.var32()?,
            OP_GLYPH => {
                let g = rd.var32()?;
                put_cell(&mut f, &mut pen, g)?;
            }
            OP_RESIZE => {
                let r = rd.var()? as u16;
                let c = rd.var()? as u16;
                f.resize(r, c);
            }
            OP_CURSOR => f.cursor_flags = rd.byte()? & 15,
            OP_SCREEN => f.active = rd.byte()? & 1,
            OP_EXTRA => {
                let n = rd.var()? as usize;
                f.extra = rd.take(n)?.to_vec();
            }
            _ => return Err(Error::Corrupt),
        }
    }
    Ok(f)
}
