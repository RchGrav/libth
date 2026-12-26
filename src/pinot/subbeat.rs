//! Unindexed, strictly ordered intra-beat sub-beat transitions.
//!
//! A beat stores its final state. Each `SubBeatEntry` is a self-inverse XOR
//! from the picture before that step to the one after it. `is_run` marks a
//! single contiguous progressive cell run so `a -> ab -> abc` costs 1 XOR
//! packet instead of `N`. During playback, transitions are smoothed evenly
//! across the `62.5 ms` beat (`BEAT_NS`) at the viewer's native refresh rate.
use super::{
    block::{BeatOp, BeatRecord, SubBeatEntry},
    color::attr,
    layers::{Screen, SpatialState},
    rle::{apply_spatial_xor, decode_xor_cells, xor_one_cell},
    undo::{UndoArena, UndoEntry},
    BEAT_NS,
};
use crate::{Error, Result};

pub(super) fn close(group: &mut Vec<SubBeatEntry>, last: Vec<u8>, burst: bool) {
    // In internal before-write burst capture, the first picture is visible from
    // the start of the beat; never unwind back into the previous beat's picture.
    if burst && !group.is_empty() {
        group.remove(0);
    }
    if burst || !last.is_empty() {
        group.push(SubBeatEntry {
            is_run: false,
            payload: last,
        });
    }
}

type RunGlyphs = (Vec<(usize, [u32; 6])>, Vec<usize>);

/// Decode an `is_run` payload and return `(cell_ops, glyph_starts)`,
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
    if !entry.is_run {
        return 1;
    }
    split_run_glyphs(cols, rows, &entry.payload)
        .map(|(_, starts)| starts.len().max(1))
        .unwrap_or(1)
}

/// Total ordered transition steps across all `BeatOp::SubBeat` entries in
/// `frame.ops`, resolving the active `(cols, rows)` geometry for each run.
pub(super) fn total_steps(
    frame: &BeatRecord,
    undo: &UndoArena,
    final_cols: u16,
    final_rows: u16,
) -> usize {
    let mut total = 0usize;
    let mut cur = (final_cols, final_rows);
    let mut barrier: Option<u64> = None;
    for (i, op) in frame.ops.iter().enumerate().rev() {
        match op {
            BeatOp::SpatialResize { prev_spatial_undo_off, .. } => {
                barrier = Some(*prev_spatial_undo_off);
            }
            BeatOp::SubBeat(group) => {
                for entry in group.iter().rev() {
                    if let Some(off) = barrier.take() {
                        if let Some(BeatOp::SpatialResize {
                            new_w, new_h_spatial, ..
                        }) = frame.ops[..i]
                            .iter()
                            .rev()
                            .find(|op| matches!(op, BeatOp::SpatialResize { .. }))
                        {
                            cur = (*new_w, *new_h_spatial);
                        } else if let Ok(UndoEntry::SpatialResize {
                            old_w, old_h_spatial, ..
                        }) = undo.get(off)
                        {
                            cur = (old_w, old_h_spatial);
                        }
                    }
                    total += entry_step_count(entry, cur.0, cur.1);
                }
            }
            _ => {}
        }
    }
    total
}

/// Map `ns_in_beat` (`0 <= ns < BEAT_NS`) to the number of steps to unwind from
/// the end-of-beat state across `P = total + 1` evenly spaced pictures.
#[inline]
pub(super) fn steps_to_unwind(total: usize, ns_in_beat: u64) -> usize {
    if total == 0 {
        return 0;
    }
    let pictures = (total + 1) as u128;
    let k = ((u128::from(ns_in_beat.min(BEAT_NS)) * pictures) / u128::from(BEAT_NS)) as usize;
    total.saturating_sub(k.min(total))
}

/// Re-apply the last `unwound_steps` self-inverse sub-beat transitions in
/// forward chronological order on a non-resize beat to restore the end-of-beat
/// grid with zero extra `Screen` allocations and valid intermediate cells.
pub(super) fn reapply_unwound_no_resize(
    grid: &mut Screen,
    frame: &BeatRecord,
    mut unwound_steps: usize,
) -> Result<()> {
    if unwound_steps == 0 {
        return Ok(());
    }
    enum UndoRef<'a> {
        Whole(&'a [u8]),
        RunSlice { payload: &'a [u8], start_g: usize },
    }
    let mut stack: Vec<UndoRef<'_>> = Vec::new();
    'collect: for op in frame.ops.iter().rev() {
        if let BeatOp::SubBeat(group) = op {
            for entry in group.iter().rev() {
                if unwound_steps == 0 {
                    break 'collect;
                }
                if entry.is_run {
                    let (_, starts) = split_run_glyphs(grid.cols, grid.rows, &entry.payload)?;
                    let take = unwound_steps.min(starts.len());
                    stack.push(UndoRef::RunSlice {
                        payload: &entry.payload,
                        start_g: starts.len() - take,
                    });
                    unwound_steps -= take;
                } else {
                    stack.push(UndoRef::Whole(&entry.payload));
                    unwound_steps -= 1;
                }
            }
        }
    }
    for item in stack.into_iter().rev() {
        match item {
            UndoRef::Whole(payload) => apply_spatial_xor(grid, payload)?,
            UndoRef::RunSlice { payload, start_g } => {
                let (ops, starts) = split_run_glyphs(grid.cols, grid.rows, payload)?;
                for j in start_g..starts.len() {
                    let end = starts.get(j + 1).copied().unwrap_or(ops.len());
                    for &(cell_idx, delta) in &ops[starts[j]..end] {
                        xor_one_cell(grid, cell_idx, delta)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn apply_resize_barrier(
    state: &mut SpatialState,
    frame: &BeatRecord,
    op_idx: usize,
    off: u64,
    undo: &UndoArena,
) -> Result<u64> {
    if let Some(BeatOp::SpatialResize {
        new_w,
        new_h_spatial,
        new_term_rows,
        flags,
        ..
    }) = frame.ops[..op_idx]
        .iter()
        .rev()
        .find(|op| matches!(op, BeatOp::SpatialResize { .. }))
    {
        state.resize_spatial(*new_w, *new_h_spatial, *new_term_rows, *flags);
    } else if let UndoEntry::SpatialResize {
        old_w,
        old_h_spatial,
        old_term_rows,
        old_flags,
        ..
    } = undo.get(off)?
    {
        state.resize_spatial(old_w, old_h_spatial, old_term_rows, old_flags);
    } else {
        return Err(Error::Corrupt);
    }
    Ok(u64::from(state.h_spatial == 1 && !state.alt_screen()))
}

pub(super) fn reverse(
    state: &mut SpatialState,
    frame: &BeatRecord,
    undo: &UndoArena,
    ns_in_beat: Option<u64>,
    mut pictures: Option<&mut Vec<Screen>>,
) -> Result<u64> {
    let mut remaining = match ns_in_beat {
        Some(ns) => {
            let total = total_steps(frame, undo, state.grid.cols, state.grid.rows);
            let u = steps_to_unwind(total, ns);
            if u == 0 {
                return Ok(0);
            }
            Some(u)
        }
        None => None,
    };
    let mut withdrawn = 0u64;
    let mut barrier = None;
    for (i, op) in frame.ops.iter().enumerate().rev() {
        match op {
            BeatOp::SpatialResize {
                prev_spatial_undo_off, ..
            } => barrier = Some(*prev_spatial_undo_off),
            BeatOp::SubBeat(group) => {
                for entry in group.iter().rev() {
                    if remaining == Some(0) {
                        return Ok(withdrawn);
                    }
                    // A group closed by a resize ends against an empty grid
                    // in the outgoing geometry. Never XOR across dimensions.
                    if let Some(off) = barrier.take() {
                        withdrawn += apply_resize_barrier(state, frame, i, off, undo)?;
                    }
                    if entry.is_run {
                        let (ops, starts) =
                            split_run_glyphs(state.grid.cols, state.grid.rows, &entry.payload)?;
                        for j in (0..starts.len()).rev() {
                            if remaining == Some(0) {
                                return Ok(withdrawn);
                            }
                            let end = starts.get(j + 1).copied().unwrap_or(ops.len());
                            for &(cell_idx, delta) in &ops[starts[j]..end] {
                                xor_one_cell(&mut state.grid, cell_idx, delta)?;
                            }
                            if let Some(r) = remaining.as_mut() {
                                *r -= 1;
                            }
                            if let Some(out) = pictures.as_deref_mut() {
                                out.push(state.grid.clone());
                            }
                        }
                    } else {
                        apply_spatial_xor(&mut state.grid, &entry.payload)?;
                        if let Some(r) = remaining.as_mut() {
                            *r -= 1;
                        }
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
    let mut withdrawn = 0u64;
    let mut barrier = None;
    for (i, op) in frame.ops.iter().enumerate().rev() {
        match op {
            BeatOp::SpatialResize {
                prev_spatial_undo_off, ..
            } => barrier = Some(*prev_spatial_undo_off),
            BeatOp::SubBeat(group) => {
                for entry in group.iter().rev() {
                    if let Some(off) = barrier.take() {
                        withdrawn += apply_resize_barrier(state, frame, i, off, undo)?;
                    }
                    if entry.is_run {
                        let (ops, _) =
                            split_run_glyphs(state.grid.cols, state.grid.rows, &entry.payload)?;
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
/// (keeping glyph 0 visible from the start of the beat) plus ONE `is_run`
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
    let mut entries = vec![SubBeatEntry {
        is_run: false,
        payload: p0,
    }];
    let rest_count = count_glyphs(grid, first_end, grid.data.len());
    if rest_count > 0 {
        let rest = super::rle::encode_cell_xor(&blank, grid, Some((first_end, grid.data.len())));
        if !rest.is_empty() {
            entries.push(SubBeatEntry {
                is_run: rest_count > 1,
                payload: rest,
            });
        }
    }
    rec.pending_subbeats = entries;
    rec.pending_subbeats_burst = true;
}

/// Encode arrival runs (including out-of-order row/col jumps via orthogonal
/// `0xF2` `Up`/`Down`/`Left`/`Right` moves) into a single `is_run` payload
/// after isolating glyph 0 so `close()` drops only glyph 0.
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
                entries.push(SubBeatEntry {
                    is_run: false,
                    payload: p0,
                });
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
            entries.push(SubBeatEntry {
                is_run: rest_glyphs > 1,
                payload,
            });
        }
    }
    if !entries.is_empty() {
        rec.pending_subbeats = entries;
        rec.pending_subbeats_burst = true;
    }
}
