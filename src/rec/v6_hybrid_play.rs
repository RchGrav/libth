//! Reversible player and forward/reverse/sub-beat verifier for `HybridArchive`.

use super::frame::Frame;
use super::moves::{
    Pen, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_EXTRA, OP_GLYPH, OP_MOVE, OP_NEXT_ROW, OP_ONE,
    OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SET, OP_SLICE, PAGE,
};
use super::play::{undo, Note};
use super::replay::frames_equivalent;
use super::v6_hybrid::{HybridArchive, HybridDicts, OP_BITMAP_CELL, OP_BITMAP_GS};
use super::{unzig, Rd, CHUNK_BEATS, LAYERS, L_ATTR, L_BG, L_GLYPH};
use crate::{Error, Result, BEAT_NS};

/// Reversible hybrid player supporting forward, reverse (`Note` undo), and sub-beat `spread` seeks.
pub fn seek_hybrid(
    arch: &HybridArchive,
    time_ns: u64,
    spread: bool,
    notes_out: Option<&mut Vec<Note>>,
) -> Result<Frame> {
    let chunk = arch
        .chunks
        .iter()
        .rev()
        .find(|c| c.start_ns <= time_ns)
        .or_else(|| arch.chunks.first())
        .ok_or(Error::NotFound)?;
    let target_beat: i64 = if time_ns < chunk.start_ns {
        -1
    } else {
        ((time_ns - chunk.start_ns) / BEAT_NS).min(CHUNK_BEATS - 1) as i64
    };
    let slice_idx = if target_beat < 0 {
        0
    } else {
        chunk
            .slice_starts
            .iter()
            .rposition(|&(b, _)| i64::from(b) <= target_beat)
            .unwrap_or(0)
    };
    let full_idx = (0..=slice_idx).rev().find(|&i| chunk.full_map[i]).ok_or(Error::Corrupt)?;
    let mut rd_full = Rd { b: &chunk.raw_body, i: chunk.slice_starts[full_idx].1 };
    let full_f = Frame::decode(&mut rd_full, None)?;
    let (mut f, mut rd) = if full_idx == slice_idx {
        (full_f, rd_full)
    } else {
        let mut r = Rd { b: &chunk.raw_body, i: chunk.slice_starts[slice_idx].1 };
        let df = Frame::decode(&mut r, Some(&full_f))?;
        (df, r)
    };
    let mut beat = i64::from(chunk.slice_starts[slice_idx].0);
    let mut pen = Pen::default();
    let mut inside = false;
    let mut done = 0usize;
    let part = if spread && time_ns >= chunk.start_ns {
        ((time_ns - chunk.start_ns) % BEAT_NS) as f64 / BEAT_NS as f64
    } else {
        1.0
    };
    let mut target_limit: Option<usize> = None;
    let mut notes_local: Vec<Note> = Vec::new();
    let use_notes = notes_out.is_some();

    while !rd.end() {
        if beat > target_beat {
            break;
        }
        let at = rd.i;
        if beat == target_beat && !inside && part < 1.0 {
            let lim = *target_limit.get_or_insert_with(|| {
                let tot = count_hybrid_moves(&chunk.raw_body, at, &f).unwrap_or(0);
                (part * tot as f64) as usize
            });
            if done >= lim {
                break;
            }
        }
        let op = rd.byte()?;
        if op == OP_SLICE {
            break;
        }
        if op == OP_BEAT || op == OP_BEATS {
            let n = if op == OP_BEAT { 1 } else { i64::from(rd.var32()?) };
            if beat + n > target_beat {
                break;
            }
            beat += n;
            done = 0;
            inside = false;
            continue;
        }
        if !inside {
            done += 1;
        }
        apply_hybrid_op(
            op,
            &mut rd,
            &mut f,
            &mut pen,
            &mut inside,
            &arch.dicts,
            if use_notes { Some(&mut notes_local) } else { None },
        )?;
    }
    if let Some(out) = notes_out {
        *out = notes_local;
    }
    Ok(f)
}

/// Plays a slice forward with `Note` recording and unwinds backward to every beat
/// boundary, verifying bit-identical reverse playback.
pub fn verify_hybrid_reverse_slice(arch: &HybridArchive, chunk_idx: usize, slice_idx: usize) -> Result<(usize, usize)> {
    let chunk = &arch.chunks[chunk_idx];
    let full_idx = (0..=slice_idx).rev().find(|&i| chunk.full_map[i]).ok_or(Error::Corrupt)?;
    let mut rd_full = Rd { b: &chunk.raw_body, i: chunk.slice_starts[full_idx].1 };
    let full_f = Frame::decode(&mut rd_full, None)?;
    let (mut f, mut rd) = if full_idx == slice_idx {
        (full_f, rd_full)
    } else {
        let mut r = Rd { b: &chunk.raw_body, i: chunk.slice_starts[slice_idx].1 };
        let df = Frame::decode(&mut r, Some(&full_f))?;
        (df, r)
    };
    let mut snaps: Vec<(usize, Frame)> = vec![(0, f.clone())];
    let mut notes = Vec::new();
    let mut pen = Pen::default();
    let mut inside = false;
    while !rd.end() {
        let op = rd.byte()?;
        if op == OP_SLICE {
            break;
        }
        if op == OP_BEAT || op == OP_BEATS {
            if op == OP_BEATS {
                rd.var32()?;
            }
            snaps.push((notes.len(), f.clone()));
            continue;
        }
        apply_hybrid_op(op, &mut rd, &mut f, &mut pen, &mut inside, &arch.dicts, Some(&mut notes))?;
    }
    let mut mismatches = 0usize;
    for (keep, expected) in snaps.iter().rev() {
        undo(&mut f, &mut notes, *keep);
        if !frames_equivalent(&f, &arch.dicts.glyphs, expected, &arch.dicts.glyphs) {
            mismatches += 1;
        }
    }
    Ok((snaps.len(), mismatches))
}

fn count_hybrid_moves(b: &[u8], at: usize, f: &Frame) -> Result<usize> {
    let mut rd = Rd { b, i: at };
    let (mut n, mut inside) = (0, false);
    let (mut rows, mut cols) = (usize::from(f.rows), usize::from(f.cols));
    while !rd.end() {
        let op = rd.byte()?;
        match op {
            OP_BEAT | OP_BEATS | OP_SLICE => break,
            OP_ONE => {
                inside = !inside;
                n += usize::from(inside);
                continue;
            }
            OP_BITMAP_CELL | OP_BITMAP_GS => {
                let _r = rd.var()?;
                let _c = rd.var()?;
                let rbytes = rows.div_ceil(8);
                let cbytes = cols.div_ceil(8);
                let rmask = rd.take(rbytes)?;
                let mut count = 0usize;
                for r in 0..rows {
                    if (rmask[r / 8] >> (r % 8)) & 1 != 0 {
                        let cmask = rd.take(cbytes)?;
                        for &byte in cmask {
                            count += byte.count_ones() as usize;
                        }
                    }
                }
                let vals = if op == OP_BITMAP_CELL { count } else { count * 2 };
                for _ in 0..vals {
                    rd.var()?;
                }
            }
            OP_EXTRA => {
                let l = rd.var()? as usize;
                rd.take(l)?;
            }
            OP_CURSOR | OP_SCREEN => {
                rd.byte()?;
            }
            OP_SCROLL => {
                for _ in 0..3 {
                    rd.var()?;
                }
            }
            OP_RESIZE => {
                rows = rd.var()? as usize;
                cols = rd.var()? as usize;
            }
            OP_MOVE => {
                rd.var()?;
                rd.var()?;
            }
            228..=232 | OP_REPEAT | OP_PAGE | OP_GLYPH => {
                rd.var()?;
            }
            _ => {}
        }
        n += usize::from(!inside);
    }
    Ok(n)
}

fn apply_hybrid_op(
    op: u8,
    rd: &mut Rd,
    f: &mut Frame,
    pen: &mut Pen,
    inside: &mut bool,
    dicts: &HybridDicts,
    mut notes: Option<&mut Vec<Note>>,
) -> Result<()> {
    macro_rules! note {
        ($n:expr) => {
            if let Some(v) = notes.as_deref_mut() {
                v.push($n);
            }
        };
    }
    const BLANK_VISIBLE_ATTR: u32 = 16 | 64 | (7 << 8);
    let put_cell = |f: &mut Frame, pen: &mut Pen, g: u32, notes: &mut Option<&mut Vec<Note>>| -> Result<()> {
        let cell = if g == 0 {
            [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
        } else {
            let mut c = pen.set;
            c[L_GLYPH] = g;
            c
        };
        let s = usize::from(f.active);
        let idx = f.index(f.cursor.0, f.cursor.1);
        if let Some(v) = notes.as_deref_mut() {
            v.push(Note::Cell { screen: f.active, index: idx as u32, old: f.screens[s].cell(idx) });
        }
        f.screens[s].set(idx, &cell);
        f.cursor.1 += 1;
        pen.last = Some(g);
        Ok(())
    };
    match op {
        0..=223 => {
            let g = pen.page * PAGE + u32::from(op);
            put_cell(f, pen, g, &mut notes)?;
        }
        OP_ONE => *inside = !*inside,
        OP_MOVE => {
            let r = (i64::from(f.cursor.0) + unzig(rd.var()?)) as u16;
            let c = (i64::from(f.cursor.1) + unzig(rd.var()?)) as u16;
            note!(Note::Cursor(f.cursor));
            f.cursor = (r, c);
        }
        OP_NEXT_ROW => {
            note!(Note::Cursor(f.cursor));
            f.cursor = (f.cursor.0 + 1, 0);
        }
        228..=232 => pen.set[usize::from(op - OP_SET) + 1] = rd.var32()?,
        OP_SCROLL => {
            let top = rd.var()? as u16;
            let bottom = rd.var()? as u16;
            let k = unzig(rd.var()?) as i32;
            let (a, b) = (f.index(top, 0), f.index(bottom, 0) + usize::from(f.cols));
            let n = k.unsigned_abs() as usize * usize::from(f.cols);
            let s = usize::from(f.active);
            let gone: [Vec<u32>; LAYERS] = std::array::from_fn(|l| {
                let region = &mut f.screens[s].layers[l][a..b];
                let len = region.len();
                if k > 0 {
                    let g = region[..n].to_vec();
                    region.copy_within(n.., 0);
                    region[len - n..].fill(0);
                    g
                } else {
                    let g = region[len - n..].to_vec();
                    region.copy_within(..len - n, n);
                    region[..n].fill(0);
                    g
                }
            });
            note!(Note::Scroll { screen: f.active, top, bottom, k, gone });
        }
        OP_REPEAT => {
            let g = pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..rd.var32()? {
                put_cell(f, pen, g, &mut notes)?;
            }
        }
        OP_PAGE => pen.page = rd.var32()?,
        OP_GLYPH => {
            let g = rd.var32()?;
            put_cell(f, pen, g, &mut notes)?;
        }
        OP_RESIZE => {
            let r = rd.var()? as u16;
            let c = rd.var()? as u16;
            note!(Note::Whole(Box::new(f.clone())));
            f.resize(r, c);
        }
        OP_CURSOR => {
            note!(Note::CursorFlags(f.cursor_flags));
            f.cursor_flags = rd.byte()? & 15;
        }
        OP_BELL => {}
        OP_SCREEN => {
            note!(Note::Screen(f.active));
            f.active = rd.byte()? & 1;
        }
        OP_EXTRA => {
            let n = rd.var()? as usize;
            let bytes = rd.take(n)?.to_vec();
            let old = std::mem::replace(&mut f.extra, bytes);
            note!(Note::Extra(old));
        }
        OP_BITMAP_CELL | OP_BITMAP_GS => {
            let cur_r = rd.var()? as u16;
            let cur_c = rd.var()? as u16;
            let nrows = usize::from(f.rows);
            let ncols = usize::from(f.cols);
            let s = usize::from(f.active);
            let rbytes = nrows.div_ceil(8);
            let cbytes = ncols.div_ceil(8);
            let rmask = rd.take(rbytes)?;
            let mut positions: Vec<usize> = Vec::new();
            for r in 0..nrows {
                if (rmask[r / 8] >> (r % 8)) & 1 != 0 {
                    let cmask = rd.take(cbytes)?;
                    let base = r * ncols;
                    for col in 0..ncols {
                        if (cmask[col / 8] >> (col % 8)) & 1 != 0 {
                            positions.push(base + col);
                        }
                    }
                }
            }
            note!(Note::Cursor(f.cursor));
            if op == OP_BITMAP_CELL {
                for idx in positions {
                    let cid = rd.var32()? as usize;
                    let (gid, sid) = dicts.cells[cid];
                    let st = dicts.styles[sid as usize];
                    let cell = [gid, st[0], st[1], st[2], st[3], st[4]];
                    note!(Note::Cell { screen: f.active, index: idx as u32, old: f.screens[s].cell(idx) });
                    f.screens[s].set(idx, &cell);
                }
            } else {
                let mut gids = Vec::with_capacity(positions.len());
                for _ in 0..positions.len() {
                    gids.push(rd.var32()?);
                }
                for (idx, gid) in positions.into_iter().zip(gids) {
                    let sid = rd.var32()? as usize;
                    let st = dicts.styles[sid];
                    let cell = [gid, st[0], st[1], st[2], st[3], st[4]];
                    note!(Note::Cell { screen: f.active, index: idx as u32, old: f.screens[s].cell(idx) });
                    f.screens[s].set(idx, &cell);
                }
            }
            f.cursor = (cur_r, cur_c);
        }
        _ => return Err(Error::Corrupt),
    }
    Ok(())
}
