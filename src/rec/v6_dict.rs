//! Format 6 Track B experiments:
//! - B1: Space-preserving foreground pen (`L_FG` / non-visible `L_ATTR` on `L_GLYPH == 0`)
//! - B2: Three dictionaries (Glyph, Style, Complete-Cell) cardinality & Zstd-19 encoding
//!       including 4-bit frequent-cell bit packing + overflow array.

use std::collections::HashMap;

use super::chunk::Chunk;
use super::frame::Frame;
use super::moves::{
    MoveWriter, Pen, FIRST_DEFINED, OP_BEAT, OP_BEATS, OP_BELL, OP_CURSOR, OP_DEFINE, OP_EXTRA,
    OP_GLYPH, OP_MOVE, OP_NEXT_ROW, OP_ONE, OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL,
    OP_SLICE,
};
use super::play::Player;
use super::replay::load_chunk_records;
use super::v6_space_pen::{decode_space_preserving, put_beats, put_scroll, write_space_preserving};
use super::{put_var, unzig, Rd, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UNDERLINE_COLOR};
use crate::zstd_native::compress;
use crate::{Error, Result};

/// Style tuple for dictionary deduplication (layers 1..=5).
pub type StyleTuple = [u32; 5];

#[derive(Clone, Debug, Default)]
pub struct TrackBReport {
    // B1: Space-preserving foreground pen
    pub f5_moves_raw: usize,
    pub f5_moves_zstd: usize,
    pub space_pen_raw: usize,
    pub space_pen_zstd: usize,
    pub space_pen_flips_saved: usize,
    pub space_pen_verified: bool,
    // B2: Three dictionaries cardinality
    pub total_cell_writes: usize,
    pub unique_glyphs: usize,
    pub unique_styles: usize,
    pub unique_cells: usize,
    pub top15_cell_coverage_pct: f64,
    pub top63_cell_coverage_pct: f64,
    pub top255_cell_coverage_pct: f64,
    // Saturation curve at [10%, 25%, 50%, 75%, 100%] of writes: (glyphs, styles, cells)
    pub saturation: [(usize, usize, usize); 5],
    // B2: Encoded cell-payload sizes (raw / zstd)
    pub sep_glyph_style_raw: usize,
    pub sep_glyph_style_zstd: usize,
    pub cell_id_varint_raw: usize,
    pub cell_id_varint_zstd: usize,
    pub cell_id_u16_raw: usize,
    pub cell_id_u16_zstd: usize,
    pub cell_adaptive_bits: u8,
    pub cell_adaptive_raw: usize,
    pub cell_adaptive_zstd: usize,
    pub cell_nibble_freq_raw: usize,
    pub cell_nibble_freq_zstd: usize,
    pub dict_roundtrip_ok: bool,
}

fn zstd_len(data: &[u8], level: i32) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    Ok(compress(data, level)?.map_or(data.len(), |v| v.len()))
}

/// Runs Track B (B1 space-preserving pen + B2 three dictionaries) on a `.th5` file.
pub fn run_track_b(th5_path: &std::path::Path, zstd_level: i32) -> Result<TrackBReport> {
    let (_, recs) = load_chunk_records(th5_path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    let mut rep = TrackBReport::default();
    let mut f5_stream = Vec::new();
    let mut sp_stream = Vec::new();

    // Session-wide dictionaries for B2.
    let mut glyph_map: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut glyph_list: Vec<Vec<u8>> = Vec::new();
    let mut style_map: HashMap<StyleTuple, u32> = HashMap::new();
    let mut style_list: Vec<StyleTuple> = Vec::new();
    let mut cell_map: HashMap<(u32, u32), u32> = HashMap::new();
    let mut cell_list: Vec<(u32, u32)> = Vec::new();
    let mut cell_counts: Vec<u64> = Vec::new();

    // Sequence of written (glyph_id, style_id, cell_id) for B2 encoding benchmark.
    let mut written_glyphs: Vec<u32> = Vec::new();
    let mut written_styles: Vec<u32> = Vec::new();
    let mut written_cells: Vec<u32> = Vec::new();

    let mut cached_full: Option<(u64, usize, Frame)> = None;
    let mut all_verified = true;

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            let (mut f_orig, start_pos) = decode_slice(&chunks, &by_start, ci, slice, &mut cached_full)?;
            let mut f_reenc = f_orig.clone();
            let mut f_sp_dec = f_orig.clone();

            let raw = c.slice_bytes(slice);
            let mut rd = Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut mw_f5 = MoveWriter::default();
            let mut sp_pen = Pen::default();
            let sp_slice_start = sp_stream.len();

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    mw_f5.beats(&mut f5_stream, n);
                    put_beats(&mut sp_stream, n);
                    continue;
                }
                match op {
                    0..=223 | OP_REPEAT | OP_GLYPH => {
                        let start_row = f_orig.cursor.0;
                        let start_col = f_orig.cursor.1;
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        let end_col = f_orig.cursor.1;
                        let s = usize::from(f_orig.active);
                        let mut cells = Vec::with_capacity(usize::from(end_col - start_col));
                        for col in start_col..end_col {
                            let cell = f_orig.screens[s].cell(f_orig.index(start_row, col));
                            cells.push(cell);
                            // Collect B2 dictionary stats.
                            let txt = glyphs.text(cell[L_GLYPH]).unwrap_or(&[]);
                            let gid = match glyph_map.get(txt) {
                                Some(&id) => id,
                                None => {
                                    let id = glyph_list.len() as u32;
                                    glyph_list.push(txt.to_vec());
                                    glyph_map.insert(txt.to_vec(), id);
                                    id
                                }
                            };
                            let st: StyleTuple = [
                                cell[L_FG],
                                cell[L_BG],
                                cell[L_ATTR],
                                cell[L_UNDERLINE_COLOR],
                                cell[L_LINK],
                            ];
                            let sid = match style_map.get(&st) {
                                Some(&id) => id,
                                None => {
                                    let id = style_list.len() as u32;
                                    style_list.push(st);
                                    style_map.insert(st, id);
                                    id
                                }
                            };
                            let cid = match cell_map.get(&(gid, sid)) {
                                Some(&id) => {
                                    cell_counts[id as usize] += 1;
                                    id
                                }
                                None => {
                                    let id = cell_list.len() as u32;
                                    cell_list.push((gid, sid));
                                    cell_counts.push(1);
                                    cell_map.insert((gid, sid), id);
                                    id
                                }
                            };
                            written_glyphs.push(gid);
                            written_styles.push(sid);
                            written_cells.push(cid);
                        }
                        // Re-encode with unmodified MoveWriter (baseline).
                        mw_f5.write(&mut f5_stream, &mut f_reenc, start_row, start_col, &cells)?;
                        // Re-encode with space-preserving pen (B1).
                        let flips = write_space_preserving(&mut sp_stream, &mut sp_pen, &mut f_sp_dec, start_row, start_col, &cells);
                        rep.space_pen_flips_saved += flips;
                    }
                    OP_SCROLL => {
                        let saved = rd.i;
                        let top = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let bottom = u16::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                        let k = i32::try_from(unzig(rd.var()?)).map_err(|_| Error::Corrupt)?;
                        rd.i = saved;
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.scroll(&mut f5_stream, &mut f_reenc, top, bottom, k)?;
                        put_scroll(&mut sp_stream, &mut f_sp_dec, top, bottom, k)?;
                    }
                    OP_RESIZE => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.resize(&mut f5_stream, &mut f_reenc, f_orig.rows, f_orig.cols);
                        sp_stream.push(OP_RESIZE);
                        put_var(&mut sp_stream, u64::from(f_orig.rows));
                        put_var(&mut sp_stream, u64::from(f_orig.cols));
                        f_sp_dec.resize(f_orig.rows, f_orig.cols);
                    }
                    OP_SCREEN => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.screen(&mut f5_stream, &mut f_reenc, f_orig.active != 0);
                        sp_stream.extend_from_slice(&[OP_SCREEN, f_orig.active]);
                        f_sp_dec.active = f_orig.active;
                    }
                    OP_CURSOR => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.cursor_flags(&mut f5_stream, &mut f_reenc, f_orig.cursor_flags);
                        sp_stream.extend_from_slice(&[OP_CURSOR, f_orig.cursor_flags]);
                        f_sp_dec.cursor_flags = f_orig.cursor_flags;
                    }
                    OP_EXTRA => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.extra(&mut f5_stream, &mut f_reenc, &f_orig.extra);
                        sp_stream.push(OP_EXTRA);
                        put_var(&mut sp_stream, f_orig.extra.len() as u64);
                        sp_stream.extend_from_slice(&f_orig.extra);
                        f_sp_dec.extra = f_orig.extra.clone();
                    }
                    OP_BELL => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        mw_f5.bell(&mut f5_stream);
                        sp_stream.push(OP_BELL);
                    }
                    OP_ONE => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                        f5_stream.push(OP_ONE);
                        sp_stream.push(OP_ONE);
                    }
                    OP_MOVE | OP_NEXT_ROW => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                    }
                    OP_DEFINE | 228..=232 | OP_PAGE => {
                        p.apply(op, &mut rd, &mut f_orig, glyphs, None)?;
                    }
                    _ => return Err(Error::Corrupt),
                }
            }
            // Verify B1 round-trip decode on this slice.
            let decoded = decode_space_preserving(
                &sp_stream[sp_slice_start..],
                decode_slice(&chunks, &by_start, ci, slice, &mut cached_full)?.0,
                glyphs.len(),
            )?;
            if decoded.screens != f_orig.screens {
                all_verified = false;
            }
        }
    }

    rep.f5_moves_raw = f5_stream.len();
    rep.f5_moves_zstd = zstd_len(&f5_stream, zstd_level)?;
    rep.space_pen_raw = sp_stream.len();
    rep.space_pen_zstd = zstd_len(&sp_stream, zstd_level)?;
    rep.space_pen_verified = all_verified;

    // B2 dictionary cardinality, saturation curve & coverage.
    rep.total_cell_writes = written_cells.len();
    rep.unique_glyphs = glyph_list.len();
    rep.unique_styles = style_list.len();
    rep.unique_cells = cell_list.len();

    // Compute saturation curve at 10%, 25%, 50%, 75%, 100% of writes.
    if !written_cells.is_empty() {
        let n = written_cells.len();
        let marks = [n / 10, n / 4, n / 2, (n * 3) / 4, n];
        let (mut mg, mut ms, mut mc) = (0usize, 0usize, 0usize);
        let mut mi = 0usize;
        for i in 0..n {
            mg = mg.max(written_glyphs[i] as usize + 1);
            ms = ms.max(written_styles[i] as usize + 1);
            mc = mc.max(written_cells[i] as usize + 1);
            while mi < 5 && i + 1 >= marks[mi].max(1) {
                rep.saturation[mi] = (mg, ms, mc);
                mi += 1;
            }
        }
    }

    let mut ranked: Vec<(u32, u64)> = cell_counts.iter().enumerate().map(|(i, &c)| (i as u32, c)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    let tot = written_cells.len().max(1) as f64;
    let sum_top = |k: usize| ranked.iter().take(k).map(|x| x.1).sum::<u64>() as f64 * 100.0 / tot;
    rep.top15_cell_coverage_pct = sum_top(15);
    rep.top63_cell_coverage_pct = sum_top(63);
    rep.top255_cell_coverage_pct = sum_top(255);

    // Dictionary table overhead bytes (serialized once for the session).
    let mut glyph_dict_bytes = Vec::new();
    for g in &glyph_list {
        put_var(&mut glyph_dict_bytes, g.len() as u64);
        glyph_dict_bytes.extend_from_slice(g);
    }
    let mut style_dict_bytes = Vec::new();
    for st in &style_list {
        for &v in st {
            put_var(&mut style_dict_bytes, u64::from(v));
        }
    }
    let mut cell_dict_bytes = Vec::new();
    for &(gid, sid) in &cell_list {
        put_var(&mut cell_dict_bytes, u64::from(gid));
        put_var(&mut cell_dict_bytes, u64::from(sid));
    }

    // 1. Separated glyph_id + style_id planes (+ glyph & style dict).
    let mut sep_buf = Vec::new();
    sep_buf.extend_from_slice(&glyph_dict_bytes);
    sep_buf.extend_from_slice(&style_dict_bytes);
    for &g in &written_glyphs {
        put_var(&mut sep_buf, u64::from(g));
    }
    for &s in &written_styles {
        put_var(&mut sep_buf, u64::from(s));
    }
    rep.sep_glyph_style_raw = sep_buf.len();
    rep.sep_glyph_style_zstd = zstd_len(&sep_buf, zstd_level)?;

    // 2. Complete-cell ID varint stream (frequency-ranked IDs so hot cells are 1 byte!).
    let mut rank_of = vec![0u32; cell_list.len()];
    for (rank, &(cid, _)) in ranked.iter().enumerate() {
        rank_of[cid as usize] = rank as u32;
    }
    let mut cid_var_buf = Vec::new();
    cid_var_buf.extend_from_slice(&glyph_dict_bytes);
    cid_var_buf.extend_from_slice(&style_dict_bytes);
    cid_var_buf.extend_from_slice(&cell_dict_bytes);
    for &c in &written_cells {
        put_var(&mut cid_var_buf, u64::from(rank_of[c as usize]));
    }
    rep.cell_id_varint_raw = cid_var_buf.len();
    rep.cell_id_varint_zstd = zstd_len(&cid_var_buf, zstd_level)?;

    // 3. Complete-cell ID fixed u16 (when unique_cells <= 65535; else varint fallback).
    let mut cid_u16_buf = Vec::new();
    cid_u16_buf.extend_from_slice(&glyph_dict_bytes);
    cid_u16_buf.extend_from_slice(&style_dict_bytes);
    cid_u16_buf.extend_from_slice(&cell_dict_bytes);
    for &c in &written_cells {
        let r = rank_of[c as usize];
        if cell_list.len() <= 65536 {
            cid_u16_buf.extend_from_slice(&(r as u16).to_le_bytes());
        } else {
            put_var(&mut cid_u16_buf, u64::from(r));
        }
    }
    rep.cell_id_u16_raw = cid_u16_buf.len();
    rep.cell_id_u16_zstd = zstd_len(&cid_u16_buf, zstd_level)?;

    // 3b. Adaptive bit-width packing: ceil(log2(unique_cells)) bits per cell ID.
    let bits = if cell_list.len() <= 1 {
        1u8
    } else {
        (usize::BITS - (cell_list.len() - 1).leading_zeros()) as u8
    };
    rep.cell_adaptive_bits = bits;
    let packed_bits = pack_bits(&written_cells, &rank_of, bits);
    let mut adapt_buf = Vec::new();
    adapt_buf.extend_from_slice(&glyph_dict_bytes);
    adapt_buf.extend_from_slice(&style_dict_bytes);
    adapt_buf.extend_from_slice(&cell_dict_bytes);
    adapt_buf.extend_from_slice(&packed_bits);
    rep.cell_adaptive_raw = adapt_buf.len();
    rep.cell_adaptive_zstd = zstd_len(&adapt_buf, zstd_level)?;

    // 4. 4-bit frequent-cell index (1..=15 = top 15 cells, 0 = overflow) + overflow varint array.
    let mut nibbles = Vec::with_capacity(written_cells.len().div_ceil(2));
    let mut overflow = Vec::new();
    for pair in written_cells.chunks(2) {
        let mut pack_one = |cid: u32| -> u8 {
            let r = rank_of[cid as usize];
            if r < 15 {
                (r + 1) as u8
            } else {
                put_var(&mut overflow, u64::from(r - 15));
                0
            }
        };
        let lo = pack_one(pair[0]);
        let hi = if pair.len() > 1 { pack_one(pair[1]) } else { 0 };
        nibbles.push(lo | (hi << 4));
    }
    let mut freq_buf = Vec::new();
    freq_buf.extend_from_slice(&glyph_dict_bytes);
    freq_buf.extend_from_slice(&style_dict_bytes);
    freq_buf.extend_from_slice(&cell_dict_bytes);
    freq_buf.extend_from_slice(&nibbles);
    freq_buf.extend_from_slice(&overflow);
    rep.cell_nibble_freq_raw = freq_buf.len();
    rep.cell_nibble_freq_zstd = zstd_len(&freq_buf, zstd_level)?;

    // Verify nibble+overflow round-trip exactness!
    let mut ov_rd = Rd::new(&overflow);
    let mut roundtrip_ok = true;
    for (i, &orig_cid) in written_cells.iter().enumerate() {
        let byte = nibbles[i / 2];
        let nib = if i % 2 == 0 { byte & 0x0f } else { byte >> 4 };
        let r = if nib > 0 {
            u32::from(nib - 1)
        } else {
            ov_rd.var32()? + 15
        };
        if ranked[r as usize].0 != orig_cid {
            roundtrip_ok = false;
            break;
        }
    }
    rep.dict_roundtrip_ok = roundtrip_ok && ov_rd.end();

    let _ = FIRST_DEFINED;
    Ok(rep)
}

fn pack_bits(written_cells: &[u32], rank_of: &[u32], bits: u8) -> Vec<u8> {
    let b = usize::from(bits);
    let mut out = Vec::with_capacity((written_cells.len() * b).div_ceil(8) + 1);
    let mut acc = 0u64;
    let mut acc_bits = 0usize;
    for &c in written_cells {
        let v = u64::from(rank_of[c as usize]);
        acc |= v << acc_bits;
        acc_bits += b;
        while acc_bits >= 8 {
            out.push((acc & 0xff) as u8);
            acc >>= 8;
            acc_bits -= 8;
        }
    }
    if acc_bits > 0 {
        out.push((acc & 0xff) as u8);
    }
    out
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
