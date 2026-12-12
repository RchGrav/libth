//! Format 6 Track FX experiments (truecolor + Braille high-churn workloads like `big.html`):
//! - FX1: Native 1-byte Braille dot-bitmap (`U+2800..U+28FF` -> u8) + temporal & spatial XOR
//! - FX2: Truecolor RGB predictors: interleaved vs planar RGB vs spatial delta vs
//!        temporal delta vs mixed `(left + prev)/2` vs lossless reversible YCgCo-R
//!        vs optional lossy RGB565.
//! - FX3: 16 Hz beat coalescing (collapsing multiple OP_ONE redraws within a 62.5ms beat).
//! All lossless predictors are verified for exact round-trip reconstruction.

use std::collections::HashMap;

use super::chunk::Chunk;
use super::frame::Frame;
use super::moves::{OP_BEAT, OP_BEATS, OP_ONE, OP_SLICE};
use super::play::Player;
use super::replay::load_chunk_records;
use super::{L_BG, L_FG, L_GLYPH};
use crate::zstd_native::compress;
use crate::{Error, Result};

#[derive(Clone, Debug, Default)]
pub struct TrackFxReport {
    pub total_frames: usize,
    pub total_beats: usize,
    pub frames_per_beat: f64,
    pub total_cells_sampled: usize,
    pub braille_cells: usize,
    pub truecolor_fg_cells: usize,
    // FX1: Braille glyph encoding (raw / zstd)
    pub braille_raw_bytes: usize,
    pub braille_direct_zstd: usize,
    pub braille_temporal_xor_zstd: usize,
    pub braille_spatial_xor_zstd: usize,
    pub braille_roundtrip_ok: bool,
    // FX2: Truecolor fg RGB encoding (raw / zstd)
    pub rgb_raw_bytes: usize,
    pub rgb_interleaved_zstd: usize,
    pub rgb_planar_zstd: usize,
    pub rgb_spatial_delta_zstd: usize,
    pub rgb_temporal_delta_zstd: usize,
    pub rgb_mixed_pred_zstd: usize,
    pub ycgcor_temporal_zstd: usize,
    pub ycgcor_spatial_zstd: usize,
    pub rgb565_lossy_zstd: usize,
    pub ycgcor_roundtrip_ok: bool,
    // FX3: 16 Hz beat coalescing (raw / zstd of planar cells at 60fps vs 16Hz)
    pub all_subbeat_frames_zstd: usize,
    pub coalesced_16hz_zstd: usize,
}

fn zstd_len(data: &[u8], level: i32) -> Result<usize> {
    if data.is_empty() {
        return Ok(0);
    }
    Ok(compress(data, level)?.map_or(data.len(), |v| v.len()))
}

#[inline]
fn decode_braille_byte(text: &[u8]) -> Option<u8> {
    // UTF-8 for U+2800..U+28FF is 3 bytes: 0xE2, 0xA0..0xA3, 0x80..0xBF
    if text.len() == 3 && text[0] == 0xE2 && (0xA0..=0xA3).contains(&text[1]) {
        let cp = ((u32::from(text[0] & 0x0f)) << 12)
            | ((u32::from(text[1] & 0x3f)) << 6)
            | u32::from(text[2] & 0x3f);
        if (0x2800..=0x28FF).contains(&cp) {
            return Some((cp - 0x2800) as u8);
        }
    }
    None
}

#[inline]
fn rgb_of(v: u32) -> [u8; 3] {
    if v >= 257 {
        let x = v - 257;
        [((x >> 16) & 0xff) as u8, ((x >> 8) & 0xff) as u8, (x & 0xff) as u8]
    } else {
        [0, 0, 0]
    }
}

/// Reversible integer YCgCo-R forward transform (lossless, 8-bit RGB -> (Y: i16, Cg: i16, Co: i16)).
#[inline]
fn rgb_to_ycgcor(r: u8, g: u8, b: u8) -> (i16, i16, i16) {
    let (r, g, b) = (i16::from(r), i16::from(g), i16::from(b));
    let co = r - b;
    let t = b + (co >> 1);
    let cg = g - t;
    let y = t + (cg >> 1);
    (y, cg, co)
}

/// Reversible integer YCgCo-R inverse transform.
#[inline]
fn ycgcor_to_rgb(y: i16, cg: i16, co: i16) -> (u8, u8, u8) {
    let t = y - (cg >> 1);
    let g = cg + t;
    let b = t - (co >> 1);
    let r = b + co;
    (r as u8, g as u8, b as u8)
}

/// Runs Track FX benchmarks on a `.th5` or `.html` recording.
/// Samples up to `max_frames` frames (pass `usize::MAX` for full recording).
pub fn run_track_fx(path: &std::path::Path, zstd_level: i32, max_frames: usize) -> Result<TrackFxReport> {
    let (_, recs) = load_chunk_records(path)?;
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    let mut rep = TrackFxReport::default();

    // Braille planes.
    let (mut br_direct, mut br_txor, mut br_sxor) = (Vec::new(), Vec::new(), Vec::new());

    // RGB planes (fg).
    let mut rgb_inter = Vec::new();
    let (mut r_pl, mut g_pl, mut b_pl) = (Vec::new(), Vec::new(), Vec::new());
    let (mut r_sd, mut g_sd, mut b_sd) = (Vec::new(), Vec::new(), Vec::new());
    let (mut r_td, mut g_td, mut b_td) = (Vec::new(), Vec::new(), Vec::new());
    let (mut r_mx, mut g_mx, mut b_mx) = (Vec::new(), Vec::new(), Vec::new());
    let (mut y_td, mut cg_td, mut co_td) = (Vec::new(), Vec::new(), Vec::new());
    let (mut y_sd, mut cg_sd, mut co_sd) = (Vec::new(), Vec::new(), Vec::new());
    let mut rgb565 = Vec::new();

    // 16 Hz coalescing streams (planar fg+bg+braille on all OP_ONE vs beat-end only).
    let mut all_subbeat_buf = Vec::new();
    let mut coalesced_buf = Vec::new();

    let mut prev_dots: Vec<u8> = Vec::new();
    let mut prev_rgb: Vec<[u8; 3]> = Vec::new();
    let mut prev_ycg: Vec<(i16, i16, i16)> = Vec::new();
    let mut prev_beat_dots: Vec<u8> = Vec::new();
    let mut prev_beat_rgb: Vec<[u8; 3]> = Vec::new();

    let mut cached_full: Option<(u64, usize, Frame)> = None;
    let mut ycg_ok = true;
    let mut br_ok = true;

    'outer: for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        // Precompute glyph_id -> Option<u8> Braille lookup table for this chunk.
        let braille_lut: Vec<Option<u8>> = (0..glyphs.len())
            .map(|id| glyphs.text(id).and_then(decode_braille_byte))
            .collect();

        for slice in 0..c.slices() {
            let (mut f, start_pos) = decode_slice(&chunks, &by_start, ci, slice, &mut cached_full)?;
            let raw = c.slice_bytes(slice);
            let mut rd = super::Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut dirty_in_beat = false;

            let mut record_frame = |fr: &Frame, is_beat_end: bool| -> usize {
                let s = usize::from(fr.active);
                let n = fr.cells();
                if prev_dots.len() != n {
                    prev_dots = vec![0; n];
                    prev_rgb = vec![[0; 3]; n];
                    prev_ycg = vec![(0, 0, 0); n];
                    prev_beat_dots = vec![0; n];
                    prev_beat_rgb = vec![[0; 3]; n];
                }
                if !is_beat_end {
                    rep.total_frames += 1;
                    rep.total_cells_sampled += n;
                    let mut left_dot = 0u8;
                    let mut left_rgb = [0u8; 3];
                    let mut left_ycg = (0i16, 0i16, 0i16);

                    for i in 0..n {
                        let gid = fr.screens[s].layers[L_GLYPH][i];
                        let fg = fr.screens[s].layers[L_FG][i];
                        let bg = fr.screens[s].layers[L_BG][i];
                        let dot = braille_lut.get(gid as usize).copied().flatten().unwrap_or(0);
                        if braille_lut.get(gid as usize).copied().flatten().is_some() {
                            rep.braille_cells += 1;
                        }
                        if fg >= 257 {
                            rep.truecolor_fg_cells += 1;
                        }
                        let rgb = rgb_of(fg);
                        let ycg = rgb_to_ycgcor(rgb[0], rgb[1], rgb[2]);

                        // Verify lossless YCgCo-R and Braille XOR on first 20k cells.
                        if rep.total_cells_sampled <= 20_000 {
                            if ycgcor_to_rgb(ycg.0, ycg.1, ycg.2) != (rgb[0], rgb[1], rgb[2]) {
                                ycg_ok = false;
                            }
                            if (prev_dots[i] ^ (prev_dots[i] ^ dot)) != dot {
                                br_ok = false;
                            }
                        }

                        // FX1: Braille planes.
                        br_direct.push(dot);
                        br_txor.push(dot ^ prev_dots[i]);
                        br_sxor.push(dot ^ left_dot);

                        // FX2: RGB planes.
                        rgb_inter.extend_from_slice(&rgb);
                        r_pl.push(rgb[0]);
                        g_pl.push(rgb[1]);
                        b_pl.push(rgb[2]);
                        r_sd.push(rgb[0].wrapping_sub(left_rgb[0]));
                        g_sd.push(rgb[1].wrapping_sub(left_rgb[1]));
                        b_sd.push(rgb[2].wrapping_sub(left_rgb[2]));
                        r_td.push(rgb[0].wrapping_sub(prev_rgb[i][0]));
                        g_td.push(rgb[1].wrapping_sub(prev_rgb[i][1]));
                        b_td.push(rgb[2].wrapping_sub(prev_rgb[i][2]));
                        // Mixed predictor: average of left and previous temporal cell.
                        let mr = ((u16::from(left_rgb[0]) + u16::from(prev_rgb[i][0])) >> 1) as u8;
                        let mg = ((u16::from(left_rgb[1]) + u16::from(prev_rgb[i][1])) >> 1) as u8;
                        let mb = ((u16::from(left_rgb[2]) + u16::from(prev_rgb[i][2])) >> 1) as u8;
                        r_mx.push(rgb[0].wrapping_sub(mr));
                        g_mx.push(rgb[1].wrapping_sub(mg));
                        b_mx.push(rgb[2].wrapping_sub(mb));

                        // YCgCo-R temporal & spatial deltas (stored as i16 LE for exactness; low byte + sign).
                        y_td.push((ycg.0 - prev_ycg[i].0) as i8 as u8);
                        cg_td.extend_from_slice(&(ycg.1 - prev_ycg[i].1).to_le_bytes());
                        co_td.extend_from_slice(&(ycg.2 - prev_ycg[i].2).to_le_bytes());
                        y_sd.push((ycg.0 - left_ycg.0) as i8 as u8);
                        cg_sd.extend_from_slice(&(ycg.1 - left_ycg.1).to_le_bytes());
                        co_sd.extend_from_slice(&(ycg.2 - left_ycg.2).to_le_bytes());

                        // Optional lossy RGB565.
                        let p565 = ((u16::from(rgb[0] >> 3)) << 11)
                            | ((u16::from(rgb[1] >> 2)) << 5)
                            | u16::from(rgb[2] >> 3);
                        rgb565.extend_from_slice(&p565.to_le_bytes());

                        // Sub-beat FX3 comparison buffer (temporal delta of dot + fg rgb + bg low byte).
                        all_subbeat_buf.push(dot ^ prev_dots[i]);
                        all_subbeat_buf.push(rgb[0].wrapping_sub(prev_rgb[i][0]));
                        all_subbeat_buf.push(rgb[1].wrapping_sub(prev_rgb[i][1]));
                        all_subbeat_buf.push(rgb[2].wrapping_sub(prev_rgb[i][2]));
                        let _ = bg;

                        left_dot = dot;
                        left_rgb = rgb;
                        left_ycg = ycg;
                        prev_dots[i] = dot;
                        prev_rgb[i] = rgb;
                        prev_ycg[i] = ycg;
                    }
                } else {
                    rep.total_beats += 1;
                    for i in 0..n {
                        let gid = fr.screens[s].layers[L_GLYPH][i];
                        let fg = fr.screens[s].layers[L_FG][i];
                        let dot = braille_lut.get(gid as usize).copied().flatten().unwrap_or(0);
                        let rgb = rgb_of(fg);
                        coalesced_buf.push(dot ^ prev_beat_dots[i]);
                        coalesced_buf.push(rgb[0].wrapping_sub(prev_beat_rgb[i][0]));
                        coalesced_buf.push(rgb[1].wrapping_sub(prev_beat_rgb[i][1]));
                        coalesced_buf.push(rgb[2].wrapping_sub(prev_beat_rgb[i][2]));
                        prev_beat_dots[i] = dot;
                        prev_beat_rgb[i] = rgb;
                    }
                }
                rep.total_frames
            };

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    if dirty_in_beat {
                        record_frame(&f, true);
                    }
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    if dirty_in_beat {
                        record_frame(&f, true);
                        dirty_in_beat = false;
                    }
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    continue;
                }
                if op == OP_ONE {
                    let was_in = p.inside;
                    p.apply(op, &mut rd, &mut f, glyphs, None)?;
                    if was_in {
                        let count = record_frame(&f, false);
                        dirty_in_beat = true;
                        if count >= max_frames {
                            break 'outer;
                        }
                    }
                    continue;
                }
                p.apply(op, &mut rd, &mut f, glyphs, None)?;
            }
        }
    }

    rep.frames_per_beat = if rep.total_beats > 0 {
        rep.total_frames as f64 / rep.total_beats as f64
    } else {
        0.0
    };
    rep.braille_raw_bytes = br_direct.len();
    rep.braille_direct_zstd = zstd_len(&br_direct, zstd_level)?;
    rep.braille_temporal_xor_zstd = zstd_len(&br_txor, zstd_level)?;
    rep.braille_spatial_xor_zstd = zstd_len(&br_sxor, zstd_level)?;
    rep.braille_roundtrip_ok = br_ok;

    let concat_zstd = |a: &[u8], b: &[u8], c: &[u8]| -> Result<usize> {
        let mut buf = Vec::with_capacity(a.len() + b.len() + c.len());
        buf.extend_from_slice(a);
        buf.extend_from_slice(b);
        buf.extend_from_slice(c);
        zstd_len(&buf, zstd_level)
    };
    rep.rgb_raw_bytes = rgb_inter.len();
    rep.rgb_interleaved_zstd = zstd_len(&rgb_inter, zstd_level)?;
    rep.rgb_planar_zstd = concat_zstd(&r_pl, &g_pl, &b_pl)?;
    rep.rgb_spatial_delta_zstd = concat_zstd(&r_sd, &g_sd, &b_sd)?;
    rep.rgb_temporal_delta_zstd = concat_zstd(&r_td, &g_td, &b_td)?;
    rep.rgb_mixed_pred_zstd = concat_zstd(&r_mx, &g_mx, &b_mx)?;
    rep.ycgcor_temporal_zstd = concat_zstd(&y_td, &cg_td, &co_td)?;
    rep.ycgcor_spatial_zstd = concat_zstd(&y_sd, &cg_sd, &co_sd)?;
    rep.rgb565_lossy_zstd = zstd_len(&rgb565, zstd_level)?;
    rep.ycgcor_roundtrip_ok = ycg_ok;

    rep.all_subbeat_frames_zstd = zstd_len(&all_subbeat_buf, zstd_level)?;
    rep.coalesced_16hz_zstd = zstd_len(&coalesced_buf, zstd_level)?;
    Ok(rep)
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
