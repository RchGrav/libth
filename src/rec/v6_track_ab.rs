//! Track A (Encoding-independent sub-beat temporal progression) and
//! Track B (Cursor-driven sparse MoveWriter entropy audit & opcode experiments).

use std::collections::HashMap;

use super::chunk::Chunk;
use super::frame::Frame;
use super::moves::{
    read_scroll, scroll_apply, Pen, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOVE, OP_NEXT_ROW, OP_ONE,
    OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SET, OP_SLICE, PAGE,
};
use super::play::Player;
use super::replay::{frames_equivalent, load_chunk_records};
use super::v6_dict::StyleTuple;
use super::v6_hybrid::{HybridArchive, OP_BITMAP_CELL, OP_BITMAP_GS};
use super::{put_var, unzig, zig, Rd, CHUNK_BEATS, L_ATTR, L_BG, L_GLYPH, SLICE_BEATS};
use crate::zstd_native::compress;
use crate::{Error, Result, BEAT_NS};

mod hybrid;
mod sparse;
use hybrid::seek_hybrid_mode;
pub use sparse::{run_track_b_sparse, TrackBSparseReport};

const BLANK_VISIBLE_ATTR: u32 = 16 | 64 | (7 << 8);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProgressionMode {
    /// Existing Format 5: counts every opcode including OP_SET/OP_PAGE/OP_DEFINE.
    RawOpcodes,
    /// Excludes encoder-only pen/code-page opcodes (OP_SET, OP_PAGE, OP_DEFINE).
    ObservableOps,
    /// Excludes encoder-only opcodes AND weights OP_REPEAT(n) by n cells written.
    CellWeighted,
}

#[derive(Clone, Debug, Default)]
pub struct TrackAReport {
    pub checked_subbeats: usize,
    pub raw_op_mismatches: usize,
    pub observable_op_mismatches: usize,
    pub cell_weighted_mismatches: usize,
}

/// Compares Format 5 baseline `.th5` against `HybridArchive` across 3 sub-beat
/// progression modes at `[0.25, 0.50, 0.75]` of sampled beats.
pub fn run_track_a(
    base_th5: &std::path::Path,
    arch: &HybridArchive,
    sample_beats: &[u64],
) -> Result<TrackAReport> {
    let (_, recs) = load_chunk_records(base_th5)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    let mut rep = TrackAReport::default();
    let mut cached_full: Option<(u64, usize, Frame)> = None;

    for &t in sample_beats {
        for &frac in &[0.25f64, 0.50, 0.75] {
            rep.checked_subbeats += 1;
            for mode in [
                ProgressionMode::RawOpcodes,
                ProgressionMode::ObservableOps,
                ProgressionMode::CellWeighted,
            ] {
                let (fb, gb_idx) = seek_f5_mode(&chunks, &by_start, t, frac, mode, &mut cached_full)?;
                let fh = seek_hybrid_mode(arch, t, frac, mode)?;
                if !frames_equivalent(&fb, chunks[gb_idx].glyphs(), &fh, &arch.dicts.glyphs) {
                    match mode {
                        ProgressionMode::RawOpcodes => rep.raw_op_mismatches += 1,
                        ProgressionMode::ObservableOps => rep.observable_op_mismatches += 1,
                        ProgressionMode::CellWeighted => rep.cell_weighted_mismatches += 1,
                    }
                }
            }
        }
    }
    Ok(rep)
}

fn is_encoder_only(op: u8) -> bool {
    matches!(op, 228..=232 | OP_PAGE | OP_DEFINE)
}

fn count_f5_weight(b: &[u8], at: usize, mode: ProgressionMode) -> Result<usize> {
    let mut rd = Rd { b, i: at };
    let (mut w, mut inside) = (0usize, false);
    while !rd.end() {
        let op = rd.byte()?;
        match op {
            OP_BEAT | OP_BEATS | OP_SLICE => break,
            OP_ONE => {
                inside = !inside;
                if inside {
                    w += 1;
                }
                continue;
            }
            OP_REPEAT => {
                let n = rd.var32()? as usize;
                if !inside {
                    w += if mode == ProgressionMode::CellWeighted {
                        n
                    } else {
                        1
                    };
                }
                continue;
            }
            OP_DEFINE | OP_EXTRA => {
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
            OP_MOVE | OP_RESIZE => {
                rd.var()?;
                rd.var()?;
            }
            228..=232 | OP_PAGE | OP_GLYPH => {
                rd.var()?;
            }
            _ => {}
        }
        if !inside && (mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
            w += 1;
        }
    }
    Ok(w)
}

fn seek_f5_mode(
    chunks: &[Chunk],
    by_start: &HashMap<u64, usize>,
    time_ns: u64,
    frac: f64,
    mode: ProgressionMode,
    cached_full: &mut Option<(u64, usize, Frame)>,
) -> Result<(Frame, usize)> {
    let ci = chunks.iter().rposition(|c| c.start_ns <= time_ns).unwrap_or(0);
    let c = &chunks[ci];
    let target_beat: i64 = if time_ns < c.start_ns {
        -1
    } else {
        ((time_ns - c.start_ns) / BEAT_NS).min(CHUNK_BEATS - 1) as i64
    };
    let slice = if target_beat < 0 {
        0
    } else {
        ((target_beat as u32 / SLICE_BEATS) as usize).min(c.slices() - 1)
    };
    let rel_target: i64 = if target_beat < 0 {
        -1
    } else if (target_beat as u32 / SLICE_BEATS) as usize > slice {
        i64::from(SLICE_BEATS)
    } else {
        i64::from(target_beat as u32 % SLICE_BEATS)
    };
    let (mut f, start_pos) = match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
        Some(fs) => {
            if !cached_full
                .as_ref()
                .is_some_and(|x| x.0 == c.start_ns && x.1 == fs)
            {
                let (ff, _) = c.full_at_with_pos(fs)?;
                *cached_full = Some((c.start_ns, fs, ff));
            }
            if fs == slice {
                c.full_at_with_pos(slice)?
            } else {
                c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
            }
        }
        None => {
            let (bns, bs) = c.base().ok_or(Error::Corrupt)?;
            if !cached_full.as_ref().is_some_and(|x| x.0 == bns && x.1 == bs) {
                let bi = *by_start.get(&bns).ok_or(Error::NotFound)?;
                let (ff, _) = chunks[bi].full_at_with_pos(bs)?;
                *cached_full = Some((bns, bs, ff));
            }
            c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)?
        }
    };
    let raw = c.slice_bytes(slice);
    let mut rd = Rd { b: raw, i: start_pos };
    let mut p = Player::default();
    let mut done_w = 0usize;
    let mut limit_w: Option<usize> = None;

    while !rd.end() {
        if i64::from(p.beat) > rel_target {
            break;
        }
        let at = rd.i;
        if i64::from(p.beat) == rel_target && !p.inside && frac < 1.0 {
            let lim = *limit_w.get_or_insert_with(|| {
                let tot = count_f5_weight(raw, at, mode).unwrap_or(0);
                (frac * tot as f64) as usize
            });
            if done_w >= lim {
                break;
            }
        }
        let op = rd.byte()?;
        if op == OP_SLICE {
            break;
        }
        if op == OP_BEAT || op == OP_BEATS {
            let n = if op == OP_BEAT { 1 } else { rd.var32()? };
            if i64::from(p.beat) + i64::from(n) > rel_target {
                break;
            }
            p.beat += n;
            done_w = 0;
            p.inside = false;
            continue;
        }
        if op == OP_REPEAT
            && mode == ProgressionMode::CellWeighted
            && !p.inside
            && i64::from(p.beat) == rel_target
        {
            let n = rd.var32()? as usize;
            let lim = limit_w.unwrap_or(usize::MAX);
            let take = n.min(lim.saturating_sub(done_w));
            let g = p.pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..take {
                let mut cell = p.pen.set;
                cell[L_GLYPH] = if g < c.glyphs().len() { g } else { 0 };
                let (s, idx) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
                f.screens[s].set(idx, &cell);
                f.cursor.1 += 1;
            }
            done_w += take;
            if done_w >= lim {
                break;
            }
            continue;
        }
        if !p.inside && (op == OP_ONE || mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
            done_w += 1;
        }
        p.apply(op, &mut rd, &mut f, c.glyphs(), None)?;
    }
    Ok((f, ci))
}
