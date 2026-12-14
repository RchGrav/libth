//! Format 6 Track C experiments (double-buffer A vs B):
//! - C1: Direct vs XOR vs Arithmetic temporal residuals (with round-trip verification)
//! - C2: Independent 6 layers vs 2 layers (glyph+style) vs 1 combined cell_id layer
//! - C3: Coordinate encoding: skip-run varints vs row-aligned 1-bit change bitmaps
//! - C4: 2D rectangular OP_BLIT vs 1D vertical OP_SCROLL additional reuse
//! - Timing for encode and decode of each representation.

use std::collections::HashMap;
use std::time::Instant;

use super::chunk::Chunk;
use super::frame::Frame;
use super::moves::{OP_BEAT, OP_BEATS, OP_ONE, OP_SLICE};
use super::play::Player;
use super::replay::load_chunk_records;
use super::v6_dict::StyleTuple;
use super::{put_var, zig, LAYERS, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UNDERLINE_COLOR};
use crate::zstd_native::compress;
use crate::{Error, Result};

#[derive(Clone, Debug, Default)]
pub struct TrackCReport {
    pub total_deltas: usize,
    pub total_changed_cells: usize,
    // C3: Coordinate masks (raw / zstd)
    pub coords_skip_raw: usize,
    pub coords_skip_zstd: usize,
    pub coords_bitmap_raw: usize,
    pub coords_bitmap_zstd: usize,
    // C2: Layering & C1: Residuals (payload + dict + coords, raw / zstd)
    pub six_layer_direct_raw: usize,
    pub six_layer_direct_zstd: usize,
    pub two_layer_direct_raw: usize,
    pub two_layer_direct_zstd: usize,
    pub two_layer_xor_raw: usize,
    pub two_layer_xor_zstd: usize,
    pub two_layer_arith_raw: usize,
    pub two_layer_arith_zstd: usize,
    pub one_cell_direct_raw: usize,
    pub one_cell_direct_zstd: usize,
    pub one_cell_xor_raw: usize,
    pub one_cell_xor_zstd: usize,
    pub one_cell_arith_raw: usize,
    pub one_cell_arith_zstd: usize,
    // Combination: row-aligned bitmap + 2-layer direct/xor, and adaptive per-change mode
    pub combo_bitmap_2l_direct_zstd: usize,
    pub combo_bitmap_2l_xor_zstd: usize,
    pub combo_bitmap_1c_direct_zstd: usize,
    // Encode/decode CPU time (ms) for 2-layer direct vs 2-layer XOR
    pub enc_2l_direct_ms: f64,
    pub dec_2l_xor_ms: f64,
    pub residuals_roundtrip_ok: bool,
    // C4: 2D OP_BLIT additional displaced cells beyond 1D OP_SCROLL
    pub blit2d_candidates: usize,
    pub blit2d_extra_cells: usize,
}

fn zstd_len(data: &[u8], level: i32) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    Ok(compress(data, level)?.map_or(data.len(), |v| v.len()))
}

/// Runs Track C on a `.th5` file (already motion-compensated or raw).
pub fn run_track_c(th5_path: &std::path::Path, zstd_level: i32) -> Result<TrackCReport> {
    let (_, recs) = load_chunk_records(th5_path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    let mut rep = TrackCReport::default();

    // Session dictionaries for stable IDs across A and B.
    let mut glyph_map: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut glyph_list: Vec<Vec<u8>> = Vec::new();
    let mut style_map: HashMap<StyleTuple, u32> = HashMap::new();
    let mut style_list: Vec<StyleTuple> = Vec::new();
    let mut cell_map: HashMap<(u32, u32), u32> = HashMap::new();
    let mut cell_list: Vec<(u32, u32)> = Vec::new();

    // Ensure empty cell = ID 0.
    glyph_list.push(Vec::new());
    glyph_map.insert(Vec::new(), 0);
    style_list.push([0; 5]);
    style_map.insert([0; 5], 0);
    cell_list.push((0, 0));
    cell_map.insert((0, 0), 0);

    // Coordinate streams.
    let mut coords_skip = Vec::new();
    let mut coords_bitmap = Vec::new();

    // 6-layer direct planes (layers 0..6 for changed cells).
    let mut six_planes: [Vec<u8>; LAYERS] = std::array::from_fn(|_| Vec::new());

    // 2-layer planes (glyph_id, style_id): direct, XOR, arith.
    let (mut g_dir, mut s_dir) = (Vec::new(), Vec::new());
    let (mut g_xor, mut s_xor) = (Vec::new(), Vec::new());
    let (mut g_ari, mut s_ari) = (Vec::new(), Vec::new());

    // 1-layer complete cell_id: direct, XOR, arith.
    let (mut c_dir, mut c_xor, mut c_ari) = (Vec::new(), Vec::new(), Vec::new());

    // Pairs kept for XOR/arith round-trip verification.
    let mut verify_pairs: Vec<(u32, u32, u32, u32)> = Vec::new(); // (old_g, new_g, old_s, new_s)

    let mut cached_full: Option<(u64, usize, Frame)> = None;
    let t_enc = Instant::now();

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            let (mut f_cur, start_pos) = decode_slice(&chunks, &by_start, ci, slice, &mut cached_full)?;
            let mut f_prev = f_cur.clone();
            let raw = c.slice_bytes(slice);
            let mut rd = super::Rd { b: raw, i: start_pos };
            let mut p = Player::default();

            let mut process_delta = |prev: &mut Frame, cur: &Frame| {
                if prev.rows != cur.rows || prev.cols != cur.cols || prev.active != cur.active {
                    *prev = cur.clone();
                    return;
                }
                let s = usize::from(cur.active);
                let nrows = usize::from(cur.rows);
                let ncols = usize::from(cur.cols);
                let ncells = nrows * ncols;

                // Collect changed cell indices.
                let mut changed_idx: Vec<usize> = Vec::new();
                let mut dirty_rows = vec![false; nrows];
                for (r, dirty) in dirty_rows.iter_mut().enumerate() {
                    let base = r * ncols;
                    for col in 0..ncols {
                        let idx = base + col;
                        if prev.screens[s].cell(idx) != cur.screens[s].cell(idx) {
                            changed_idx.push(idx);
                            *dirty = true;
                        }
                    }
                }
                if changed_idx.is_empty() {
                    return;
                }
                rep.total_deltas += 1;
                rep.total_changed_cells += changed_idx.len();

                // C4: Check for 2D rectangular OP_BLIT on split-pane regions (when >= 4 rows changed).
                let dirty_row_count = dirty_rows.iter().filter(|&&d| d).count();
                if dirty_row_count >= 4 && ncols >= 20 {
                    let extra = detect_2d_blit_reuse(&prev.screens[s], &cur.screens[s], nrows, ncols, &dirty_rows);
                    if extra > 0 {
                        rep.blit2d_candidates += 1;
                        rep.blit2d_extra_cells += extra;
                    }
                }

                // C3a: Skip-run varints.
                let mut last = 0usize;
                put_var(&mut coords_skip, changed_idx.len() as u64);
                for &idx in &changed_idx {
                    put_var(&mut coords_skip, (idx - last) as u64);
                    last = idx + 1;
                }

                // C3b: Row-aligned 1-bit change bitmap: dirty-row mask + ceil(cols/8) bytes per dirty row.
                let rbytes = nrows.div_ceil(8);
                let cbytes = ncols.div_ceil(8);
                let rmask_start = coords_bitmap.len();
                coords_bitmap.resize(rmask_start + rbytes, 0);
                for r in 0..nrows {
                    if dirty_rows[r] {
                        coords_bitmap[rmask_start + r / 8] |= 1 << (r % 8);
                        let cmask_start = coords_bitmap.len();
                        coords_bitmap.resize(cmask_start + cbytes, 0);
                        let base = r * ncols;
                        for col in 0..ncols {
                            if prev.screens[s].cell(base + col) != cur.screens[s].cell(base + col) {
                                coords_bitmap[cmask_start + col / 8] |= 1 << (col % 8);
                            }
                        }
                    }
                }

                // Encode cell values for changed indices across all representations.
                for &idx in &changed_idx {
                    let old_c = prev.screens[s].cell(idx);
                    let new_c = cur.screens[s].cell(idx);
                    for l in 0..LAYERS {
                        put_var(&mut six_planes[l], u64::from(new_c[l]));
                    }
                    let old_g = intern_glyph(&mut glyph_map, &mut glyph_list, glyphs.text(old_c[L_GLYPH]).unwrap_or(&[]));
                    let new_g = intern_glyph(&mut glyph_map, &mut glyph_list, glyphs.text(new_c[L_GLYPH]).unwrap_or(&[]));
                    let old_st = [old_c[L_FG], old_c[L_BG], old_c[L_ATTR], old_c[L_UNDERLINE_COLOR], old_c[L_LINK]];
                    let new_st = [new_c[L_FG], new_c[L_BG], new_c[L_ATTR], new_c[L_UNDERLINE_COLOR], new_c[L_LINK]];
                    let old_s = intern_style(&mut style_map, &mut style_list, old_st);
                    let new_s = intern_style(&mut style_map, &mut style_list, new_st);
                    let old_cid = intern_cell(&mut cell_map, &mut cell_list, (old_g, old_s));
                    let new_cid = intern_cell(&mut cell_map, &mut cell_list, (new_g, new_s));

                    put_var(&mut g_dir, u64::from(new_g));
                    put_var(&mut s_dir, u64::from(new_s));
                    put_var(&mut g_xor, u64::from(old_g ^ new_g));
                    put_var(&mut s_xor, u64::from(old_s ^ new_s));
                    put_var(&mut g_ari, zig(i64::from(new_g) - i64::from(old_g)));
                    put_var(&mut s_ari, zig(i64::from(new_s) - i64::from(old_s)));

                    put_var(&mut c_dir, u64::from(new_cid));
                    put_var(&mut c_xor, u64::from(old_cid ^ new_cid));
                    put_var(&mut c_ari, zig(i64::from(new_cid) - i64::from(old_cid)));

                    if verify_pairs.len() < 100_000 {
                        verify_pairs.push((old_g, new_g, old_s, new_s));
                    }
                }
                let _ = ncells;
                *prev = cur.clone();
            };

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    process_delta(&mut f_prev, &f_cur);
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    process_delta(&mut f_prev, &f_cur);
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    continue;
                }
                if op == OP_ONE {
                    let was_in = p.inside;
                    p.apply(op, &mut rd, &mut f_cur, glyphs, None)?;
                    if was_in {
                        process_delta(&mut f_prev, &f_cur);
                    }
                    continue;
                }
                p.apply(op, &mut rd, &mut f_cur, glyphs, None)?;
            }
        }
    }
    rep.enc_2l_direct_ms = t_enc.elapsed().as_secs_f64() * 1e3;

    // Verify XOR decode round-trip & time it.
    let t_dec = Instant::now();
    let mut rd_gx = super::Rd::new(&g_xor);
    let mut rd_sx = super::Rd::new(&s_xor);
    let mut ok = true;
    for &(og, ng, os, ns) in &verify_pairs {
        let xg = rd_gx.var32()?;
        let xs = rd_sx.var32()?;
        if (og ^ xg) != ng || (ng ^ xg) != og || (os ^ xs) != ns || (ns ^ xs) != os {
            ok = false;
            break;
        }
    }
    rep.dec_2l_xor_ms = t_dec.elapsed().as_secs_f64() * 1e3;
    rep.residuals_roundtrip_ok = ok;

    // Dictionary table bytes.
    let mut dict_gs = Vec::new();
    for g in &glyph_list {
        put_var(&mut dict_gs, g.len() as u64);
        dict_gs.extend_from_slice(g);
    }
    for st in &style_list {
        for &v in st {
            put_var(&mut dict_gs, u64::from(v));
        }
    }
    let mut dict_cell = dict_gs.clone();
    for &(gid, sid) in &cell_list {
        put_var(&mut dict_cell, u64::from(gid));
        put_var(&mut dict_cell, u64::from(sid));
    }

    rep.coords_skip_raw = coords_skip.len();
    rep.coords_skip_zstd = zstd_len(&coords_skip, zstd_level)?;
    rep.coords_bitmap_raw = coords_bitmap.len();
    rep.coords_bitmap_zstd = zstd_len(&coords_bitmap, zstd_level)?;

    let pack_combo = |parts: &[&[u8]]| -> Result<(usize, usize)> {
        let total_len: usize = parts.iter().map(|p| p.len()).sum();
        let mut buf = Vec::with_capacity(total_len);
        for p in parts {
            buf.extend_from_slice(p);
        }
        Ok((buf.len(), zstd_len(&buf, zstd_level)?))
    };

    let six_refs: [&[u8]; 7] = [
        &coords_skip,
        &six_planes[0],
        &six_planes[1],
        &six_planes[2],
        &six_planes[3],
        &six_planes[4],
        &six_planes[5],
    ];
    (rep.six_layer_direct_raw, rep.six_layer_direct_zstd) = pack_combo(&six_refs)?;
    (rep.two_layer_direct_raw, rep.two_layer_direct_zstd) = pack_combo(&[&dict_gs, &coords_skip, &g_dir, &s_dir])?;
    (rep.two_layer_xor_raw, rep.two_layer_xor_zstd) = pack_combo(&[&dict_gs, &coords_skip, &g_xor, &s_xor])?;
    (rep.two_layer_arith_raw, rep.two_layer_arith_zstd) = pack_combo(&[&dict_gs, &coords_skip, &g_ari, &s_ari])?;
    (rep.one_cell_direct_raw, rep.one_cell_direct_zstd) = pack_combo(&[&dict_cell, &coords_skip, &c_dir])?;
    (rep.one_cell_xor_raw, rep.one_cell_xor_zstd) = pack_combo(&[&dict_cell, &coords_skip, &c_xor])?;
    (rep.one_cell_arith_raw, rep.one_cell_arith_zstd) = pack_combo(&[&dict_cell, &coords_skip, &c_ari])?;

    // Combination interaction tests: row-aligned bitmap + 2-layer / 1-cell.
    (_, rep.combo_bitmap_2l_direct_zstd) = pack_combo(&[&dict_gs, &coords_bitmap, &g_dir, &s_dir])?;
    (_, rep.combo_bitmap_2l_xor_zstd) = pack_combo(&[&dict_gs, &coords_bitmap, &g_xor, &s_xor])?;
    (_, rep.combo_bitmap_1c_direct_zstd) = pack_combo(&[&dict_cell, &coords_bitmap, &c_dir])?;

    Ok(rep)
}

fn intern_glyph(map: &mut HashMap<Vec<u8>, u32>, list: &mut Vec<Vec<u8>>, txt: &[u8]) -> u32 {
    if let Some(&id) = map.get(txt) {
        id
    } else {
        let id = list.len() as u32;
        list.push(txt.to_vec());
        map.insert(txt.to_vec(), id);
        id
    }
}

fn intern_style(map: &mut HashMap<StyleTuple, u32>, list: &mut Vec<StyleTuple>, st: StyleTuple) -> u32 {
    if let Some(&id) = map.get(&st) {
        id
    } else {
        let id = list.len() as u32;
        list.push(st);
        map.insert(st, id);
        id
    }
}

fn intern_cell(map: &mut HashMap<(u32, u32), u32>, list: &mut Vec<(u32, u32)>, pair: (u32, u32)) -> u32 {
    if let Some(&id) = map.get(&pair) {
        id
    } else {
        let id = list.len() as u32;
        list.push(pair);
        map.insert(pair, id);
        id
    }
}

/// Detects 2D rectangular vertical shifts in left/right halves (e.g. split panes
/// separated by a static column) that full-width 1D OP_SCROLL could not capture.
fn detect_2d_blit_reuse(
    prev: &super::frame::Screen,
    cur: &super::frame::Screen,
    nrows: usize,
    ncols: usize,
    dirty_rows: &[bool],
) -> usize {
    // Check if there is a static vertical divider column near the middle (cols/4..3*cols/4)
    // where most dirty rows are unchanged at that column.
    let mut best_split = None;
    let mut best_static = 0usize;
    let dirty_total = dirty_rows.iter().filter(|&&d| d).count();
    for col in (ncols / 4)..=(ncols * 3 / 4) {
        let mut st = 0usize;
        for (r, &dirty) in dirty_rows[..nrows].iter().enumerate() {
            if dirty && prev.cell(r * ncols + col) == cur.cell(r * ncols + col) {
                st += 1;
            }
        }
        if st >= dirty_total * 3 / 4 && st > best_static {
            best_static = st;
            best_split = Some(col);
        }
    }
    let Some(split) = best_split else { return 0 };
    let mut extra_cells = 0usize;
    for &(c0, c1) in &[(0, split), (split + 1, ncols)] {
        let w = c1.saturating_sub(c0);
        if w < 8 {
            continue;
        }
        // Hash sub-row segments [c0..c1] in prev and cur.
        let seg_hash = |scr: &super::frame::Screen, r: usize| -> u64 {
            let mut h = 0u64;
            let base = r * ncols;
            for c in c0..c1 {
                let cell = scr.cell(base + c);
                h ^= super::motion::cell_hash(c as u16, &cell);
            }
            h
        };
        let ph: Vec<u64> = (0..nrows).map(|r| seg_hash(prev, r)).collect();
        let ch: Vec<u64> = (0..nrows).map(|r| seg_hash(cur, r)).collect();
        let mut votes: HashMap<i32, usize> = HashMap::new();
        for dst in 0..nrows {
            if !dirty_rows[dst] || ch[dst] == 0 || ch[dst] == ph[dst] {
                continue;
            }
            for (src, &hash) in ph.iter().enumerate() {
                if src != dst && hash == ch[dst] {
                    *votes.entry(src as i32 - dst as i32).or_insert(0) += 1;
                    break;
                }
            }
        }
        if let Some((&k, &cnt)) = votes.iter().max_by_key(|&(_, v)| *v) {
            if cnt >= 2 {
                // Verify exact cell matches for this sub-row shift.
                let mut verified_rows = 0usize;
                for dst in 0..nrows {
                    let src = dst as i32 + k;
                    if src >= 0 && (src as usize) < nrows && dirty_rows[dst] && ch[dst] != ph[dst] {
                        let s_idx = src as usize;
                        let eq = (c0..c1).all(|c| prev.cell(s_idx * ncols + c) == cur.cell(dst * ncols + c));
                        if eq {
                            verified_rows += 1;
                        }
                    }
                }
                if verified_rows >= 2 {
                    extra_cells += verified_rows * w;
                }
            }
        }
    }
    extra_cells
}

fn decode_slice(
    chunks: &[Chunk],
    by_start: &HashMap<u64, usize>,
    ci: usize,
    slice: usize,
    cached_full: &mut Option<(u64, usize, Frame)>,
) -> Result<(Frame, usize)> {
    let c = &chunks[ci];
    match (0..=slice).rev().find(|&i| c.map() >> i & 1 == 1) {
        Some(fs) => {
            if !cached_full.as_ref().is_some_and(|x| x.0 == c.start_ns && x.1 == fs) {
                let (ff, _) = c.full_at_with_pos(fs)?;
                *cached_full = Some((c.start_ns, fs, ff));
            }
            if fs == slice {
                c.full_at_with_pos(slice)
            } else {
                c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)
            }
        }
        None => {
            let (bns, bs) = c.base().ok_or(Error::Corrupt)?;
            if !cached_full.as_ref().is_some_and(|x| x.0 == bns && x.1 == bs) {
                let bi = *by_start.get(&bns).ok_or(Error::NotFound)?;
                let (ff, _) = chunks[bi].full_at_with_pos(bs)?;
                *cached_full = Some((bns, bs, ff));
            }
            c.diff_at_with_pos(slice, &cached_full.as_ref().unwrap().2)
        }
    }
}
