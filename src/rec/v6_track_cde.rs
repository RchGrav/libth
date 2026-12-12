//! Track C (Compression-aware OP_ONE representation selection),
//! Track D (Asynchronous chunk finalization: chunk-local frequency remapping,
//!          interleaved vs split-stream vs bitmap per-chunk selection), and
//! Track E (big.html layer-change breakdown & layered FX bitmap codec).

use std::collections::HashMap;
use std::time::Instant;

use zstd_safe::CCtx;

use super::frame::Frame;
use super::moves::OP_ONE;
use super::replay::{LoadedRecording, ReplayEvent};
use super::v6_hybrid::{encode_hybrid_with_policy, HybridPolicy};
use super::v6_track_ab::run_track_b_sparse;
use super::{put_var, L_ATTR, L_BG, L_FG, L_GLYPH, L_LINK, L_UNDERLINE_COLOR};
use crate::zstd_native::compress;
use crate::{Error, Result};

#[derive(Clone, Debug, Default)]
pub struct TrackCDReport {
    // Track C: 4 OP_ONE selection policies (total Zstd bytes including dicts + keyframes + scroll_idx)
    pub min_raw_zstd: usize,
    pub min_raw_seeded_zstd: usize,
    pub min_raw_enc_ms: f64,
    pub all_sparse_zstd: usize,
    pub all_sparse_seeded_zstd: usize,
    pub all_sparse_enc_ms: f64,
    pub all_bitmap_zstd: usize,
    pub all_bitmap_seeded_zstd: usize,
    pub all_bitmap_enc_ms: f64,
    pub all_bitmap_count: usize,
    pub density_zstd: usize,
    pub density_seeded_zstd: usize,
    pub density_enc_ms: f64,
    pub density_bitmap_count: usize,
    // Track D: Async chunk finalization (per-chunk best of sparse vs bitmap + freq-ranked local remap)
    pub async_per_chunk_zstd: usize,
    pub async_per_chunk_seeded_zstd: usize,
    pub async_chunks_picked_bitmap: usize,
    pub async_chunks_picked_sparse: usize,
    pub async_freq_remap_delta_pct: f64,
    pub async_finalize_ms: f64,
    // Track B split-stream on sparse baseline
    pub sparse_split_zstd: usize,
}

/// Runs Track C (all 4 OP_ONE selection policies) and Track D (async chunk finalization)
/// on `loaded` at `zstd_level`.
pub fn run_track_cd(loaded: &LoadedRecording, zstd_level: i32) -> Result<TrackCDReport> {
    let mut rep = TrackCDReport::default();

    let a_min = encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::MinRaw)?;
    rep.min_raw_zstd = a_min.stats.zstd_indep_bytes;
    rep.min_raw_seeded_zstd = a_min.stats.zstd_seeded_bytes;
    rep.min_raw_enc_ms = a_min.stats.encode_ms;

    let a_sp = encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::AlwaysSparse)?;
    rep.all_sparse_zstd = a_sp.stats.zstd_indep_bytes;
    rep.all_sparse_seeded_zstd = a_sp.stats.zstd_seeded_bytes;
    rep.all_sparse_enc_ms = a_sp.stats.encode_ms;

    let a_bm = encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::AlwaysBitmap)?;
    rep.all_bitmap_zstd = a_bm.stats.zstd_indep_bytes;
    rep.all_bitmap_seeded_zstd = a_bm.stats.zstd_seeded_bytes;
    rep.all_bitmap_enc_ms = a_bm.stats.encode_ms;
    rep.all_bitmap_count = a_bm.stats.one_changes_bitmap_cell + a_bm.stats.one_changes_bitmap_gs;

    let a_den = encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::DensityAware)?;
    rep.density_zstd = a_den.stats.zstd_indep_bytes;
    rep.density_seeded_zstd = a_den.stats.zstd_seeded_bytes;
    rep.density_enc_ms = a_den.stats.encode_ms;
    rep.density_bitmap_count = a_den.stats.one_changes_bitmap_cell + a_den.stats.one_changes_bitmap_gs;

    // Track D: Asynchronous chunk finalization — for each chunk, compare actual Zstd size
    // of the sparse chunk vs the bitmap chunk and pick the winner!
    let t_async = Instant::now();
    let n_chunks = a_sp.chunks.len().min(a_bm.chunks.len());
    let dict_raw = a_bm.dicts.encode_tables(96, 1, 1);
    let dict_zstd = compress(&dict_raw, zstd_level)?.map_or(dict_raw.len(), |v| v.len());

    let mut indep_tot = dict_zstd;
    let mut seeded_tot = dict_zstd;
    let mut cctx = CCtx::create();
    let seed: Vec<u8> = a_sp
        .chunks
        .first()
        .map(|c| c.raw_body[..c.raw_body.len().min(32 * 1024)].to_vec())
        .unwrap_or_default();

    for i in 0..n_chunks {
        let sp_indep = a_sp.chunks[i].compressed_indep.len();
        let bm_indep = a_bm.chunks[i].compressed_indep.len();
        let (pick_bm, best_indep) = if bm_indep < sp_indep {
            (true, bm_indep)
        } else {
            (false, sp_indep)
        };
        if pick_bm {
            rep.async_chunks_picked_bitmap += 1;
        } else {
            rep.async_chunks_picked_sparse += 1;
        }
        indep_tot += best_indep + 32;

        // Seeded compression of the chosen chunk representation.
        let chosen = if pick_bm { &a_bm.chunks[i] } else { &a_sp.chunks[i] };
        if i == 0 || seed.is_empty() {
            seeded_tot += best_indep + 32;
        } else {
            let mut full_raw = Vec::with_capacity(chosen.raw_body.len() + chosen.scroll_index_raw.len());
            full_raw.extend_from_slice(&chosen.raw_body);
            full_raw.extend_from_slice(&chosen.scroll_index_raw);
            let mut out = Vec::with_capacity(zstd_safe::compress_bound(full_raw.len()));
            cctx.compress_using_dict(&mut out, &full_raw, &seed, zstd_level)
                .map_err(|_| Error::Io)?;
            seeded_tot += out.len().min(full_raw.len()) + 32;
        }
    }
    rep.async_per_chunk_zstd = indep_tot;
    rep.async_per_chunk_seeded_zstd = seeded_tot;
    rep.async_finalize_ms = t_async.elapsed().as_secs_f64() * 1e3;

    // Also measure split-stream sparse size for reference.
    let tb = run_track_b_sparse(&a_sp, zstd_level)?;
    rep.sparse_split_zstd = tb.split_streams_zstd;

    // Estimate chunk-local frequency-ranked cell-ID remapping effect on `a_bm` (when cell dict is small).
    let a_bm_ranked = encode_hybrid_with_policy(loaded, zstd_level, HybridPolicy::AlwaysBitmapFreqRanked)?;
    rep.async_freq_remap_delta_pct = (a_bm_ranked.stats.zstd_indep_bytes as f64 - a_bm.stats.zstd_indep_bytes as f64)
        * 100.0
        / a_bm.stats.zstd_indep_bytes.max(1) as f64;

    Ok(rep)
}

/// Track E: Layer-change distribution & per-layer masked FX encoding on high-churn workloads.
#[derive(Clone, Debug, Default)]
pub struct TrackELayerReport {
    pub total_changed_cells: usize,
    pub glyph_changed: usize,
    pub fg_changed: usize,
    pub bg_changed: usize,
    pub attr_changed: usize,
    pub ul_changed: usize,
    pub link_changed: usize,
    pub unique_fg_rgb: usize,
    pub unique_bg_rgb: usize,
    pub layered_mask_raw: usize,
    pub layered_mask_zstd: usize,
    pub unmasked_2l_zstd: usize,
}

pub fn run_track_e_layers(loaded: &LoadedRecording, zstd_level: i32) -> Result<TrackELayerReport> {
    let mut rep = TrackELayerReport::default();
    let mut f = Frame::new(loaded.init_rows, loaded.init_cols);
    let mut glyphs = super::moves::Glyphs::default();
    let mut fg_set: HashMap<u32, u32> = HashMap::new();
    let mut bg_set: HashMap<u32, u32> = HashMap::new();

    // Compare unmasked 2L (glyph + full style_id) vs per-layer bitmask (only emit layers that changed!).
    let mut masked_buf = Vec::new();
    let mut unmasked_buf = Vec::new();
    let mut style_map: HashMap<[u32; 5], u32> = HashMap::new();
    let mut style_cnt = 1u32;
    style_map.insert([0; 5], 0);

    let mut staged: HashMap<(u16, u16), [u32; 6]> = HashMap::new();
    let mut in_one = false;

    let flush = |f: &mut Frame,
                 staged: &mut HashMap<(u16, u16), [u32; 6]>,
                 rep: &mut TrackELayerReport,
                 masked_buf: &mut Vec<u8>,
                 unmasked_buf: &mut Vec<u8>,
                 style_map: &mut HashMap<[u32; 5], u32>,
                 style_cnt: &mut u32,
                 fg_set: &mut HashMap<u32, u32>,
                 bg_set: &mut HashMap<u32, u32>| {
        if staged.is_empty() {
            return;
        }
        let s = usize::from(f.active);
        let mut entries: Vec<((u16, u16), [u32; 6])> = staged.drain().collect();
        entries.sort_unstable_by_key(|&(rc, _)| rc);
        let mut g_plane = Vec::new();
        let mut fg_plane = Vec::new();
        let mut bg_plane = Vec::new();
        let mut attr_plane = Vec::new();
        let mut u_g = Vec::new();
        let mut u_s = Vec::new();
        let mut mask_byte = 0u8;

        for ((r, c), nc) in entries {
            if r >= f.rows || c >= f.cols {
                continue;
            }
            let idx = f.index(r, c);
            let oc = f.screens[s].cell(idx);
            if oc == nc {
                continue;
            }
            rep.total_changed_cells += 1;
            let mut cmask = 0u8;
            if oc[L_GLYPH] != nc[L_GLYPH] {
                rep.glyph_changed += 1;
                cmask |= 1;
                put_var(&mut g_plane, u64::from(nc[L_GLYPH]));
            }
            if oc[L_FG] != nc[L_FG] {
                rep.fg_changed += 1;
                cmask |= 2;
                fg_set.entry(nc[L_FG]).or_insert(1);
                if nc[L_FG] >= 257 {
                    let rgb = nc[L_FG] - 257;
                    fg_plane.extend_from_slice(&[((rgb >> 16) & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, (rgb & 0xff) as u8]);
                } else {
                    fg_plane.extend_from_slice(&[0, 0, nc[L_FG] as u8]);
                }
            }
            if oc[L_BG] != nc[L_BG] {
                rep.bg_changed += 1;
                cmask |= 4;
                bg_set.entry(nc[L_BG]).or_insert(1);
                if nc[L_BG] >= 257 {
                    let rgb = nc[L_BG] - 257;
                    bg_plane.extend_from_slice(&[((rgb >> 16) & 0xff) as u8, ((rgb >> 8) & 0xff) as u8, (rgb & 0xff) as u8]);
                } else {
                    bg_plane.extend_from_slice(&[0, 0, nc[L_BG] as u8]);
                }
            }
            if oc[L_ATTR] != nc[L_ATTR] {
                rep.attr_changed += 1;
                cmask |= 8;
                put_var(&mut attr_plane, u64::from(nc[L_ATTR]));
            }
            if oc[L_UNDERLINE_COLOR] != nc[L_UNDERLINE_COLOR] {
                rep.ul_changed += 1;
                cmask |= 16;
            }
            if oc[L_LINK] != nc[L_LINK] {
                rep.link_changed += 1;
                cmask |= 32;
            }
            mask_byte |= cmask;
            masked_buf.push(cmask);

            let st = [nc[L_FG], nc[L_BG], nc[L_ATTR], nc[L_UNDERLINE_COLOR], nc[L_LINK]];
            let sid = *style_map.entry(st).or_insert_with(|| {
                let id = *style_cnt;
                *style_cnt += 1;
                id
            });
            put_var(&mut u_g, u64::from(nc[L_GLYPH]));
            put_var(&mut u_s, u64::from(sid));
            f.screens[s].set(idx, &nc);
        }
        masked_buf.push(mask_byte);
        masked_buf.extend_from_slice(&g_plane);
        masked_buf.extend_from_slice(&fg_plane);
        masked_buf.extend_from_slice(&bg_plane);
        masked_buf.extend_from_slice(&attr_plane);
        unmasked_buf.extend_from_slice(&u_g);
        unmasked_buf.extend_from_slice(&u_s);
    };

    for ev in &loaded.events {
        match ev {
            ReplayEvent::BeginChange => in_one = true,
            ReplayEvent::EndChange => {
                flush(&mut f, &mut staged, &mut rep, &mut masked_buf, &mut unmasked_buf, &mut style_map, &mut style_cnt, &mut fg_set, &mut bg_set);
                in_one = false;
            }
            ReplayEvent::Write { row, col, cells, .. } => {
                for (i, oc) in cells.iter().enumerate() {
                    let g = match glyphs.find(&oc.text) {
                        Some(id) => id,
                        None => glyphs.define(&oc.text)?,
                    };
                    let nc = [g, oc.fg, oc.bg, oc.attr, oc.underline_color, oc.link];
                    staged.insert((*row, *col + i as u16), nc);
                }
                if !in_one {
                    flush(&mut f, &mut staged, &mut rep, &mut masked_buf, &mut unmasked_buf, &mut style_map, &mut style_cnt, &mut fg_set, &mut bg_set);
                }
            }
            ReplayEvent::Resize { rows, cols, .. } => {
                flush(&mut f, &mut staged, &mut rep, &mut masked_buf, &mut unmasked_buf, &mut style_map, &mut style_cnt, &mut fg_set, &mut bg_set);
                f.resize(*rows, *cols);
            }
            ReplayEvent::Screen { alternate, .. } => {
                flush(&mut f, &mut staged, &mut rep, &mut masked_buf, &mut unmasked_buf, &mut style_map, &mut style_cnt, &mut fg_set, &mut bg_set);
                f.active = u8::from(*alternate);
            }
            _ => {}
        }
    }
    let _ = OP_ONE;
    rep.unique_fg_rgb = fg_set.len();
    rep.unique_bg_rgb = bg_set.len();
    rep.layered_mask_raw = masked_buf.len();
    rep.layered_mask_zstd = compress(&masked_buf, zstd_level)?.map_or(masked_buf.len(), |v| v.len());
    rep.unmasked_2l_zstd = compress(&unmasked_buf, zstd_level)?.map_or(unmasked_buf.len(), |v| v.len());
    Ok(rep)
}
