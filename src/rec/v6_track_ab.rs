//! Track A (Encoding-independent sub-beat temporal progression) and
//! Track B (Cursor-driven sparse MoveWriter entropy audit & opcode experiments).

use std::collections::HashMap;

use super::chunk::Chunk;
use super::frame::Frame;
use super::moves::{
    Pen, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOVE,
    OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SET, OP_SLICE,
    PAGE,
};
use super::play::Player;
use super::replay::{frames_equivalent, load_chunk_records};
use super::v6_dict::StyleTuple;
use super::v6_hybrid::{HybridArchive, OP_BITMAP_CELL, OP_BITMAP_GS};
use super::{put_var, unzig, zig, Rd, CHUNK_BEATS, LAYERS, L_ATTR, L_BG, L_GLYPH, SLICE_BEATS};
use crate::zstd_native::compress;
use crate::{Error, Result, BEAT_NS};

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
                    w += if mode == ProgressionMode::CellWeighted { n } else { 1 };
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
    let ci = chunks
        .iter()
        .rposition(|c| c.start_ns <= time_ns)
        .unwrap_or(0);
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
            if !cached_full.as_ref().is_some_and(|x| x.0 == c.start_ns && x.1 == fs) {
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
        if op == OP_REPEAT && mode == ProgressionMode::CellWeighted && !p.inside && i64::from(p.beat) == rel_target {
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
        if !p.inside {
            if op == OP_ONE {
                done_w += 1;
            } else if mode == ProgressionMode::RawOpcodes || !is_encoder_only(op) {
                done_w += 1;
            }
        }
        p.apply(op, &mut rd, &mut f, c.glyphs(), None)?;
    }
    Ok((f, ci))
}

fn seek_hybrid_mode(arch: &HybridArchive, time_ns: u64, frac: f64, mode: ProgressionMode) -> Result<Frame> {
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
        chunk.slice_starts.iter().rposition(|&(b, _)| i64::from(b) <= target_beat).unwrap_or(0)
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
    let mut done_w = 0usize;
    let mut limit_w: Option<usize> = None;

    let count_hyb = |b: &[u8], at: usize, fr: &Frame| -> usize {
        let mut r = Rd { b, i: at };
        let (mut w, mut ins) = (0usize, false);
        let (mut rows, mut cols) = (usize::from(fr.rows), usize::from(fr.cols));
        while let Ok(op) = r.byte() {
            match op {
                OP_BEAT | OP_BEATS | OP_SLICE => break,
                OP_ONE => {
                    ins = !ins;
                    if ins {
                        w += 1;
                    }
                    continue;
                }
                OP_REPEAT => {
                    let n = r.var32().unwrap_or(0) as usize;
                    if !ins {
                        w += if mode == ProgressionMode::CellWeighted { n } else { 1 };
                    }
                    continue;
                }
                OP_BITMAP_CELL | OP_BITMAP_GS => {
                    let _ = (r.var(), r.var());
                    let (rb, cb) = (rows.div_ceil(8), cols.div_ceil(8));
                    if let Ok(rm) = r.take(rb) {
                        let mut cnt = 0usize;
                        for row in 0..rows {
                            if (rm[row / 8] >> (row % 8)) & 1 != 0 {
                                if let Ok(cm) = r.take(cb) {
                                    cnt += cm.iter().map(|x| x.count_ones() as usize).sum::<usize>();
                                }
                            }
                        }
                        let vals = if op == OP_BITMAP_CELL { cnt } else { cnt * 2 };
                        for _ in 0..vals {
                            let _ = r.var();
                        }
                    }
                }
                OP_EXTRA => {
                    if let Ok(l) = r.var() {
                        let _ = r.take(l as usize);
                    }
                }
                OP_CURSOR | OP_SCREEN => {
                    let _ = r.byte();
                }
                OP_SCROLL => {
                    let _ = (r.var(), r.var(), r.var());
                }
                OP_RESIZE => {
                    rows = r.var().unwrap_or(1) as usize;
                    cols = r.var().unwrap_or(1) as usize;
                }
                OP_MOVE => {
                    let _ = (r.var(), r.var());
                }
                228..=232 | OP_PAGE | OP_GLYPH => {
                    let _ = r.var();
                }
                _ => {}
            }
            if !ins && (mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
                w += 1;
            }
        }
        w
    };

    while !rd.end() {
        if beat > target_beat {
            break;
        }
        let at = rd.i;
        if beat == target_beat && !inside && frac < 1.0 {
            let lim = *limit_w.get_or_insert_with(|| (frac * count_hyb(&chunk.raw_body, at, &f) as f64) as usize);
            if done_w >= lim {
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
            done_w = 0;
            inside = false;
            continue;
        }
        if op == OP_REPEAT && mode == ProgressionMode::CellWeighted && !inside && beat == target_beat {
            let n = rd.var32()? as usize;
            let lim = limit_w.unwrap_or(usize::MAX);
            let take = n.min(lim.saturating_sub(done_w));
            let g = pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..take {
                let cell = if g == 0 {
                    [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
                } else {
                    let mut c = pen.set;
                    c[L_GLYPH] = g;
                    c
                };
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
        if !inside && (op == OP_ONE || mode == ProgressionMode::RawOpcodes || !is_encoder_only(op)) {
            done_w += 1;
        }
        // Apply op via v6_hybrid_play-compatible inline step (or delegate).
        apply_one_fast(op, &mut rd, &mut f, &mut pen, &mut inside, &arch.dicts)?;
    }
    Ok(f)
}

fn apply_one_fast(
    op: u8,
    rd: &mut Rd,
    f: &mut Frame,
    pen: &mut Pen,
    inside: &mut bool,
    dicts: &super::v6_hybrid::HybridDicts,
) -> Result<()> {
    let put = |f: &mut Frame, pen: &mut Pen, g: u32| {
        let cell = if g == 0 {
            [0, 0, pen.set[L_BG], pen.set[L_ATTR] & BLANK_VISIBLE_ATTR, 0, 0]
        } else {
            let mut c = pen.set;
            c[L_GLYPH] = g;
            c
        };
        let (s, idx) = (usize::from(f.active), f.index(f.cursor.0, f.cursor.1));
        f.screens[s].set(idx, &cell);
        f.cursor.1 += 1;
        pen.last = Some(g);
    };
    match op {
        0..=223 => put(f, pen, pen.page * PAGE + u32::from(op)),
        OP_ONE => *inside = !*inside,
        OP_MOVE => {
            f.cursor.0 = (i64::from(f.cursor.0) + unzig(rd.var()?)) as u16;
            f.cursor.1 = (i64::from(f.cursor.1) + unzig(rd.var()?)) as u16;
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
                let reg = &mut f.screens[s].layers[l][a..b];
                let len = reg.len();
                if k > 0 {
                    reg.copy_within(n.., 0);
                    reg[len - n..].fill(0);
                } else {
                    reg.copy_within(..len - n, n);
                    reg[..n].fill(0);
                }
            }
        }
        OP_REPEAT => {
            let g = pen.last.ok_or(Error::Corrupt)?;
            for _ in 0..rd.var32()? {
                put(f, pen, g);
            }
        }
        OP_PAGE => pen.page = rd.var32()?,
        OP_GLYPH => {
            let g = rd.var32()?;
            put(f, pen, g);
        }
        OP_RESIZE => {
            let (r, c) = (rd.var()? as u16, rd.var()? as u16);
            f.resize(r, c);
        }
        OP_CURSOR => f.cursor_flags = rd.byte()? & 15,
        OP_BELL => {}
        OP_SCREEN => f.active = rd.byte()? & 1,
        OP_EXTRA => {
            let n = rd.var()? as usize;
            f.extra = rd.take(n)?.to_vec();
        }
        OP_BITMAP_CELL | OP_BITMAP_GS => {
            let (cr, cc) = (rd.var()? as u16, rd.var()? as u16);
            let (nr, nc, s) = (usize::from(f.rows), usize::from(f.cols), usize::from(f.active));
            let (rb, cb) = (nr.div_ceil(8), nc.div_ceil(8));
            let rm = rd.take(rb)?;
            let mut pos = Vec::new();
            for r in 0..nr {
                if (rm[r / 8] >> (r % 8)) & 1 != 0 {
                    let cm = rd.take(cb)?;
                    for col in 0..nc {
                        if (cm[col / 8] >> (col % 8)) & 1 != 0 {
                            pos.push(r * nc + col);
                        }
                    }
                }
            }
            if op == OP_BITMAP_CELL {
                for idx in pos {
                    let (gid, sid) = dicts.cells[rd.var32()? as usize];
                    let st = dicts.styles[sid as usize];
                    f.screens[s].set(idx, &[gid, st[0], st[1], st[2], st[3], st[4]]);
                }
            } else {
                let mut gids = Vec::with_capacity(pos.len());
                for _ in 0..pos.len() {
                    gids.push(rd.var32()?);
                }
                for (idx, gid) in pos.into_iter().zip(gids) {
                    let st = dicts.styles[rd.var32()? as usize];
                    f.screens[s].set(idx, &[gid, st[0], st[1], st[2], st[3], st[4]]);
                }
            }
            f.cursor = (cr, cc);
        }
        _ => return Err(Error::Corrupt),
    }
    Ok(())
}

/// Track B: Entropy audit & sparse MoveWriter opcode compression experiments.
#[derive(Clone, Debug, Default)]
pub struct TrackBSparseReport {
    pub total_raw_bytes: usize,
    pub total_zstd_bytes: usize,
    // Byte shares by category
    pub bytes_literals: usize,
    pub bytes_move: usize,
    pub bytes_set: usize,
    pub bytes_repeat: usize,
    pub bytes_meta: usize,
    // Cursor displacement stats
    pub moves_total: usize,
    pub moves_same_row_small: usize, // dr==0, 1<=dc<=16
    pub moves_next_row_nonzero: usize, // dr==1, dc!=0
    // Style transition clustering
    pub set_runs_total: usize,
    pub set_runs_multi_layer: usize,
    // Experimental sparse encodings (raw / zstd)
    pub op_style_raw: usize,
    pub op_style_zstd: usize,
    pub short_move_raw: usize,
    pub short_move_zstd: usize,
    pub style_and_short_move_raw: usize,
    pub style_and_short_move_zstd: usize,
    pub split_streams_raw: usize,
    pub split_streams_zstd: usize,
}

fn zlen(b: &[u8], level: i32) -> Result<usize> {
    if b.is_empty() {
        return Ok(0);
    }
    Ok(compress(b, level)?.map_or(b.len(), |v| v.len()))
}

/// Audits the sparse MoveWriter stream inside `arch` and benchmarks Track B optimizations.
pub fn run_track_b_sparse(arch: &HybridArchive, zstd_level: i32) -> Result<TrackBSparseReport> {
    let mut rep = TrackBSparseReport::default();
    let mut orig_moves = Vec::new();
    let mut style_stream = Vec::new();
    let mut short_move_stream = Vec::new();
    let mut both_stream = Vec::new();

    // Split streams: ops+literals, coords, styles, repeats/other
    let (mut sp_ops, mut sp_coords, mut sp_styles, mut sp_args) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    let mut style_map: HashMap<StyleTuple, u32> = HashMap::new();
    let mut style_list: Vec<StyleTuple> = vec![[0; 5]];
    style_map.insert([0; 5], 0);

    for ch in &arch.chunks {
        for (si, &(_, off)) in ch.slice_starts.iter().enumerate() {
            let end = ch.slice_starts.get(si + 1).map_or(ch.raw_body.len(), |x| x.1);
            let mut rd = Rd { b: &ch.raw_body[..end], i: off };
            let _cols = Frame::skip(&mut rd)?;
            let slice_start = rd.i;
            orig_moves.extend_from_slice(&ch.raw_body[slice_start..end]);

            let mut pen = Pen::default();
            let mut pending_set_count = 0usize;

            let flush_style = |pen: &Pen,
                               pending: &mut usize,
                               style_map: &mut HashMap<StyleTuple, u32>,
                               style_list: &mut Vec<StyleTuple>,
                               s_out: &mut Vec<u8>,
                               b_out: &mut Vec<u8>,
                               sp_ops: &mut Vec<u8>,
                               sp_styles: &mut Vec<u8>,
                               rep: &mut TrackBSparseReport| {
                if *pending == 0 {
                    return;
                }
                rep.set_runs_total += 1;
                if *pending > 1 {
                    rep.set_runs_multi_layer += 1;
                }
                let st: StyleTuple = [pen.set[1], pen.set[2], pen.set[3], pen.set[4], pen.set[5]];
                let sid = *style_map.entry(st).or_insert_with(|| {
                    let id = style_list.len() as u32;
                    style_list.push(st);
                    id
                });
                // Emit 1-opcode OP_STYLE (247) + varint sid.
                s_out.push(247);
                put_var(s_out, u64::from(sid));
                b_out.push(247);
                put_var(b_out, u64::from(sid));
                sp_ops.push(247);
                put_var(sp_styles, u64::from(sid));
                *pending = 0;
            };

            while !rd.end() {
                let op_start = rd.i;
                let op = rd.byte()?;
                if (228..=232).contains(&op) {
                    let v = rd.var32()?;
                    pen.set[usize::from(op - OP_SET) + 1] = v;
                    pending_set_count += 1;
                    rep.bytes_set += rd.i - op_start;
                    short_move_stream.extend_from_slice(&ch.raw_body[op_start..rd.i]);
                    continue;
                }
                flush_style(
                    &pen,
                    &mut pending_set_count,
                    &mut style_map,
                    &mut style_list,
                    &mut style_stream,
                    &mut both_stream,
                    &mut sp_ops,
                    &mut sp_styles,
                    &mut rep,
                );
                match op {
                    0..=223 => {
                        rep.bytes_literals += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                    OP_MOVE => {
                        let dr = unzig(rd.var()?);
                        let dc = unzig(rd.var()?);
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_move += raw_slice.len();
                        rep.moves_total += 1;
                        style_stream.extend_from_slice(raw_slice);
                        sp_ops.push(OP_MOVE);
                        put_var(&mut sp_coords, zig(dr));
                        put_var(&mut sp_coords, zig(dc));
                        if dr == 0 && (1..=16).contains(&dc) {
                            rep.moves_same_row_small += 1;
                            // 1-byte short skip (248..=255 or 2-byte) -> test 1-byte code for 1..=8, 2-byte for 9..=16.
                            let code = 248u8;
                            short_move_stream.push(code);
                            both_stream.push(code);
                            if dc > 8 {
                                short_move_stream.push(dc as u8);
                                both_stream.push(dc as u8);
                            }
                        } else if dr == 1 && dc != 0 {
                            rep.moves_next_row_nonzero += 1;
                            short_move_stream.push(249);
                            put_var(&mut short_move_stream, zig(dc));
                            both_stream.push(249);
                            put_var(&mut both_stream, zig(dc));
                        } else {
                            short_move_stream.extend_from_slice(raw_slice);
                            both_stream.extend_from_slice(raw_slice);
                        }
                    }
                    OP_NEXT_ROW => {
                        rep.bytes_move += 1;
                        rep.moves_total += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                    OP_REPEAT => {
                        let n = rd.var32()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_repeat += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        put_var(&mut sp_args, u64::from(n));
                    }
                    OP_SLICE => {
                        rep.bytes_meta += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                        break;
                    }
                    OP_BITMAP_CELL | OP_BITMAP_GS => {
                        // Copy rest of slice verbatim (already optimal bitmap).
                        let rest = &ch.raw_body[op_start..end];
                        style_stream.extend_from_slice(rest);
                        short_move_stream.extend_from_slice(rest);
                        both_stream.extend_from_slice(rest);
                        sp_args.extend_from_slice(rest);
                        break;
                    }
                    OP_EXTRA => {
                        let l = rd.var()? as usize;
                        rd.take(l)?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_SCROLL => {
                        for _ in 0..3 {
                            rd.var()?;
                        }
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        sp_args.extend_from_slice(&raw_slice[1..]);
                    }
                    OP_RESIZE => {
                        rd.var()?;
                        rd.var()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_CURSOR | OP_SCREEN => {
                        rd.byte()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_args.extend_from_slice(raw_slice);
                    }
                    OP_BEATS | OP_PAGE | OP_GLYPH => {
                        rd.var()?;
                        let raw_slice = &ch.raw_body[op_start..rd.i];
                        rep.bytes_meta += raw_slice.len();
                        style_stream.extend_from_slice(raw_slice);
                        short_move_stream.extend_from_slice(raw_slice);
                        both_stream.extend_from_slice(raw_slice);
                        sp_ops.push(op);
                        sp_args.extend_from_slice(&raw_slice[1..]);
                    }
                    _ => {
                        rep.bytes_meta += 1;
                        style_stream.push(op);
                        short_move_stream.push(op);
                        both_stream.push(op);
                        sp_ops.push(op);
                    }
                }
            }
        }
    }

    // Serialize style table overhead once.
    let mut st_tbl = Vec::new();
    for st in &style_list {
        for &v in st {
            put_var(&mut st_tbl, u64::from(v));
        }
    }
    style_stream.extend_from_slice(&st_tbl);
    both_stream.extend_from_slice(&st_tbl);

    let mut split_all = Vec::with_capacity(sp_ops.len() + sp_coords.len() + sp_styles.len() + sp_args.len() + st_tbl.len());
    split_all.extend_from_slice(&st_tbl);
    split_all.extend_from_slice(&sp_ops);
    split_all.extend_from_slice(&sp_coords);
    split_all.extend_from_slice(&sp_styles);
    split_all.extend_from_slice(&sp_args);

    rep.total_raw_bytes = orig_moves.len();
    rep.total_zstd_bytes = zlen(&orig_moves, zstd_level)?;
    rep.op_style_raw = style_stream.len();
    rep.op_style_zstd = zlen(&style_stream, zstd_level)?;
    rep.short_move_raw = short_move_stream.len();
    rep.short_move_zstd = zlen(&short_move_stream, zstd_level)?;
    rep.style_and_short_move_raw = both_stream.len();
    rep.style_and_short_move_zstd = zlen(&both_stream, zstd_level)?;
    rep.split_streams_raw = split_all.len();
    rep.split_streams_zstd = zlen(&split_all, zstd_level)?;

    Ok(rep)
}
