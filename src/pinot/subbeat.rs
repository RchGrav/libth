//! A beat stores the final state. A transition at `t` takes us from the
//! picture before `t` to the one at `t`. The same XOR works in reverse.
//! Bit 7 (`SUBBEAT_RUN_FLAG`) marks a single contiguous progressive cell run
//! so initial overstrikes (`a -> ab -> abc`) cost 1 XOR packet instead of `N`.
use super::{
    beat_op::SUBBEAT_RUN_FLAG,
    block::{BeatOp, BeatRecord, SubBeatEntry},
    color::attr,
    layers::{Screen, SpatialState},
    rle::{apply_spatial_xor, decode_xor_cells, xor_one_cell},
    undo::{UndoArena, UndoEntry},
};
use crate::{Error, Result};

/// Only in memory while collecting a burst without individual timestamps.
pub(super) const UNTIMED: u8 = 0x7f;
pub(super) const UNTIMED_RUN: u8 = UNTIMED | SUBBEAT_RUN_FLAG;

pub(super) fn close(group: &mut Vec<SubBeatEntry>, last: Vec<u8>) {
    let burst = (group[0].subtick & 0x7f) == UNTIMED;
    if burst {
        // The first picture is visible from the start of the interval.
        group.remove(0);
    }
    if burst || !last.is_empty() {
        group.push(SubBeatEntry {
            subtick: if burst { UNTIMED } else { 63 },
            payload: last,
        });
    }
}

type RunGlyphs = (Vec<(usize, [u32; 6])>, Vec<usize>);

/// Decode a `SUBBEAT_RUN_FLAG` payload and return `(cell_ops, glyph_starts)`,
/// grouping paired `WIDE_LEAD` + `WIDE_TRAIL` cells as a single glyph step.
fn split_run_glyphs(cols: u16, rows: u16, payload: &[u8]) -> Result<RunGlyphs> {
    let ops = decode_xor_cells(cols, rows, payload)?;
    let mut starts = Vec::with_capacity(ops.len());
    let mut i = 0;
    while i < ops.len() {
        starts.push(i);
        let is_wide = (ops[i].1[3] & attr::WIDE_LEAD) != 0
            && i + 1 < ops.len()
            && ops[i + 1].0 == ops[i].0 + 1
            && (ops[i + 1].1[3] & attr::WIDE_TRAIL) != 0;
        i += 1 + usize::from(is_wide);
    }
    Ok((ops, starts))
}

fn entry_step_count(entry: &SubBeatEntry, cols: u16, rows: u16) -> usize {
    if (entry.subtick & SUBBEAT_RUN_FLAG) == 0 {
        return 1;
    }
    split_run_glyphs(cols, rows, &entry.payload)
        .map(|(_, starts)| starts.len().max(1))
        .unwrap_or(1)
}

pub(super) fn resolve_times_with_dims(ops: &mut [BeatOp], final_cols: u16, final_rows: u16) {
    let (mut cur_cols, mut cur_rows) = (final_cols, final_rows);
    let mut total = 0usize;
    for op in ops.iter() {
        match op {
            BeatOp::SpatialResize { new_w, new_h_spatial, .. } => {
                cur_cols = *new_w;
                cur_rows = *new_h_spatial;
            }
            BeatOp::SubBeat(g) => {
                for entry in g {
                    total += entry_step_count(entry, cur_cols, cur_rows);
                }
            }
            _ => {}
        }
    }
    let (mut cur_cols, mut cur_rows) = (final_cols, final_rows);
    let mut n = 0usize;
    for op in ops {
        match op {
            BeatOp::SpatialResize { new_w, new_h_spatial, .. } => {
                cur_cols = *new_w;
                cur_rows = *new_h_spatial;
            }
            BeatOp::SubBeat(g) => {
                for entry in g {
                    let flag = entry.subtick & SUBBEAT_RUN_FLAG;
                    let k = entry_step_count(entry, cur_cols, cur_rows);
                    n += k;
                    if (entry.subtick & 0x7f) == UNTIMED {
                        entry.subtick = ((n * 64).div_ceil(total + 1).min(63) as u8) | flag;
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn reverse(
    state: &mut SpatialState,
    frame: &BeatRecord,
    undo: &UndoArena,
    sub: Option<u8>,
    clock: Option<(&super::clock::PlaybackClock, u64)>,
    mut pictures: Option<&mut Vec<Screen>>,
) -> Result<u64> {
    let mut withdrawn = 0;
    let mut back = 0;
    if let (Some(t), Some((clock, ns))) = (sub, clock) {
        let n = frame
            .ops
            .iter()
            .map(|op| match op {
                BeatOp::SubBeat(group) => group.iter().filter(|e| (e.subtick & 63) == t).count() as u64,
                _ => 0,
            })
            .sum::<u64>();
        if n > 1 {
            back = n - clock.ordinal(ns, n);
        }
    }
    let mut barrier = None;
    for (i, op) in frame.ops.iter().enumerate().rev() {
        match op {
            BeatOp::SpatialResize { prev_spatial_undo_off, .. } => barrier = Some(*prev_spatial_undo_off),
            BeatOp::SubBeat(group) => {
                for (idx, entry) in group.iter().enumerate().rev() {
                    let prev_tick = if idx == 0 { 0 } else { group[idx - 1].subtick & 63 };
                    let tick = entry.subtick & 63;
                    let is_run = (entry.subtick & SUBBEAT_RUN_FLAG) != 0;
                    if let Some(t) = sub {
                        if tick < t || (tick == t && back == 0) {
                            return Ok(withdrawn);
                        }
                        if !is_run && tick == t {
                            back -= 1;
                        }
                    }
                    // A group closed by a resize ends against an empty grid
                    // in the outgoing geometry. Never XOR across dimensions.
                    if let Some(off) = barrier.take() {
                        if let Some(BeatOp::SpatialResize {
                            new_w, new_h_spatial, new_term_rows, flags, ..
                        }) = frame.ops[..i].iter().rev().find(|op| matches!(op, BeatOp::SpatialResize { .. }))
                        {
                            state.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                        } else if let UndoEntry::SpatialResize {
                            old_w, old_h_spatial, old_term_rows, old_flags, ..
                        } = undo.get(off)?
                        {
                            state.resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
                        } else {
                            return Err(Error::Corrupt);
                        }
                        if state.h_spatial == 1 && !state.alt_screen() {
                            withdrawn += 1;
                        }
                    }
                    if is_run {
                        let (ops, starts) = split_run_glyphs(state.grid.cols, state.grid.rows, &entry.payload)?;
                        let k = starts.len();
                        let span = usize::from(tick.saturating_sub(prev_tick));
                        for j in (0..k).rev() {
                            let gt = prev_tick + (((j + 1) * span).div_ceil(k.max(1)) as u8);
                            if let Some(t) = sub {
                                if gt < t || (gt == t && back == 0) {
                                    return Ok(withdrawn);
                                }
                                if gt == t {
                                    back -= 1;
                                }
                            }
                            let end = starts.get(j + 1).copied().unwrap_or(ops.len());
                            for &(cell_idx, delta) in &ops[starts[j]..end] {
                                xor_one_cell(&mut state.grid, cell_idx, delta)?;
                            }
                            if let Some(out) = pictures.as_deref_mut() {
                                out.push(state.grid.clone());
                            }
                        }
                    } else {
                        apply_spatial_xor(&mut state.grid, &entry.payload)?;
                        if let Some(out) = pictures.as_deref_mut() {
                            out.push(state.grid.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(withdrawn)
}

pub(super) fn reverse_count(
    state: &mut SpatialState,
    frame: &BeatRecord,
    undo: &UndoArena,
    mut unwind_ops: usize,
) -> Result<u64> {
    if unwind_ops == 0 {
        return Ok(0);
    }
    let mut withdrawn = 0;
    let mut barrier = None;
    for (i, op) in frame.ops.iter().enumerate().rev() {
        match op {
            BeatOp::SpatialResize { prev_spatial_undo_off, .. } => barrier = Some(*prev_spatial_undo_off),
            BeatOp::SubBeat(group) => {
                for entry in group.iter().rev() {
                    if let Some(off) = barrier.take() {
                        if let Some(BeatOp::SpatialResize {
                            new_w, new_h_spatial, new_term_rows, flags, ..
                        }) = frame.ops[..i].iter().rev().find(|op| matches!(op, BeatOp::SpatialResize { .. }))
                        {
                            state.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
                        } else if let UndoEntry::SpatialResize {
                            old_w, old_h_spatial, old_term_rows, old_flags, ..
                        } = undo.get(off)?
                        {
                            state.resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
                        } else {
                            return Err(Error::Corrupt);
                        }
                        if state.h_spatial == 1 && !state.alt_screen() {
                            withdrawn += 1;
                        }
                    }
                    if (entry.subtick & SUBBEAT_RUN_FLAG) != 0 {
                        let (ops, _) = split_run_glyphs(state.grid.cols, state.grid.rows, &entry.payload)?;
                        for &(cell_idx, delta) in ops.iter().rev() {
                            xor_one_cell(&mut state.grid, cell_idx, delta)?;
                        }
                    } else {
                        apply_spatial_xor(&mut state.grid, &entry.payload)?;
                    }
                    unwind_ops -= 1;
                    if unwind_ops == 0 {
                        return Ok(withdrawn);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(withdrawn)
}

fn count_glyphs(grid: &Screen, lo: usize, hi: usize) -> usize {
    let mut n = 0usize;
    let mut i = lo;
    while i < hi.min(grid.data.len()) {
        if grid.data[i] != [0; 6] {
            n += 1;
            let wide = (grid.data[i][3] & attr::WIDE_LEAD) != 0;
            i += 1 + usize::from(wide);
        } else {
            i += 1;
        }
    }
    n
}

/// Encode a new console line overwritten in-beat as a dropped first glyph
/// (`UNTIMED`, keeping glyph 0 visible at `t = 0`) plus ONE `SUBBEAT_RUN_FLAG`
/// XOR packet for the remaining contiguous run.
pub(super) fn initial_run(rec: &mut super::recorder::PinotRecorder) {
    let grid = &rec.spatial_curr.grid;
    if rec.pending_subbeats.len() != 1 || grid.rows != 1 {
        return;
    }
    let Some(first_idx) = grid.data.iter().position(|c| *c != [0; 6]) else {
        return;
    };
    let first_wide = (grid.data[first_idx][3] & attr::WIDE_LEAD) != 0;
    let first_end = (first_idx + 1 + usize::from(first_wide)).min(grid.data.len());
    let blank = Screen::new(0, grid.cols);
    let p0 = super::rle::encode_cell_xor(&blank, grid, Some((first_idx, first_end)));
    let mut entries = vec![SubBeatEntry { subtick: UNTIMED, payload: p0 }];
    let rest_count = count_glyphs(grid, first_end, grid.data.len());
    if rest_count > 0 {
        let rest = super::rle::encode_cell_xor(&blank, grid, Some((first_end, grid.data.len())));
        if !rest.is_empty() {
            let subtick = if rest_count > 1 { UNTIMED_RUN } else { UNTIMED };
            entries.push(SubBeatEntry { subtick, payload: rest });
        }
    }
    rec.pending_subbeats = entries;
}

/// Encode arrival runs (including out-of-order row/col jumps via orthogonal
/// `0xF2` `Up`/`Down`/`Left`/`Right` moves) into a single `SUBBEAT_RUN_FLAG`
/// payload after isolating glyph 0 so `close()` drops only glyph 0.
pub(super) fn initial_inline(rec: &mut super::recorder::PinotRecorder, top: u16) {
    let grid = &rec.spatial_curr.grid;
    let order = &mut rec.initial_order;
    if rec.pending_subbeats.len() != 1 || order.is_empty() {
        return;
    }
    let blank = Screen::new(0, grid.cols);
    let mut entries = Vec::new();
    let mut first_done = false;
    let mut rest_indices = Vec::new();
    let mut rest_glyphs = 0usize;
    for (row, col) in order.drain(..) {
        if row < top || row - top >= grid.rows || col >= grid.cols {
            continue;
        }
        let i = grid.idx(row - top, col);
        let wide = (grid.data[i][3] & attr::WIDE_LEAD) != 0;
        if !first_done {
            let end = i + 1 + usize::from(wide);
            let p0 = super::rle::encode_cell_xor(&blank, grid, Some((i, end)));
            if !p0.is_empty() {
                entries.push(SubBeatEntry { subtick: UNTIMED, payload: p0 });
            }
            first_done = true;
            continue;
        }
        rest_indices.push(i);
        if wide && i + 1 < grid.data.len() {
            rest_indices.push(i + 1);
        }
        rest_glyphs += 1;
    }
    if !rest_indices.is_empty() {
        let payload = super::rle::encode_cell_order_xor(grid, &rest_indices);
        if !payload.is_empty() {
            let subtick = if rest_glyphs > 1 { UNTIMED_RUN } else { UNTIMED };
            entries.push(SubBeatEntry { subtick, payload });
        }
    }
    if !entries.is_empty() {
        rec.pending_subbeats = entries;
    }
}
