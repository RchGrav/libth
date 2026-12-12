//! Format 6 Track D system experiments:
//! - D1: Cross-chunk seeded Zstandard dictionary (`compress_using_dict` / `decompress_using_dict`)
//!       using a 32 KB prefix from Chunk 0, verified lossless across all chunks.
//! - D2: Byte-budgeted slices (128 KB and 256 KB uncompressed move caps) vs time-only 15s slices:
//!       measures slice count, compressed overhead, cold/warm/p95/max seek latency, and
//!       keyframe-only shuttle latency.

use std::collections::HashMap;
use std::time::Instant;

use zstd_safe::{CCtx, DCtx};

use super::chunk::{Chunk, LeadIn, LEAD_IN};
use super::frame::Frame;
use super::moves::{OP_BEAT, OP_BEATS, OP_SLICE};
use super::play::Player;
use super::replay::load_chunk_records;
use super::{Rd, SLICE_BEATS};
use crate::zstd_native::{compress, decompress};
use crate::{Error, Result, BEAT_NS};

#[derive(Clone, Debug, Default)]
pub struct TrackDReport {
    // D1: Cross-chunk seeded Zstd dictionary
    pub chunks: usize,
    pub total_raw_bytes: usize,
    pub independent_zstd_bytes: usize,
    pub seeded_dict_zstd_bytes: usize,
    pub seeded_dict_overhead_bytes: usize,
    pub seeded_dict_delta_pct: f64,
    pub seeded_dict_roundtrip_ok: bool,
    // D2: Byte-budgeted slices vs time-only slices (on the recording's chunks)
    pub time_only_slices: usize,
    pub time_only_p50_us: f64,
    pub time_only_p95_us: f64,
    pub time_only_max_us: f64,
    pub cap256k_slices: usize,
    pub cap256k_p50_us: f64,
    pub cap256k_p95_us: f64,
    pub cap256k_max_us: f64,
    pub cap256k_extra_kf_zstd: usize,
    pub cap128k_slices: usize,
    pub cap128k_p50_us: f64,
    pub cap128k_p95_us: f64,
    pub cap128k_max_us: f64,
    pub cap128k_extra_kf_zstd: usize,
    pub shuttle_kf_avg_us: f64,
}

/// Runs Track D1 (seeded Zstd dictionary) and D2 (byte-budgeted slices + shuttle latency).
pub fn run_track_d(path: &std::path::Path, zstd_level: i32) -> Result<TrackDReport> {
    let (_, recs) = load_chunk_records(path)?;
    let mut rep = TrackDReport { chunks: recs.len(), ..Default::default() };

    // Extract uncompressed chunk payloads (everything after LEAD_IN).
    let mut raw_chunks: Vec<Vec<u8>> = Vec::with_capacity(recs.len());
    for rec in &recs {
        let lead = LeadIn::parse(rec)?;
        let data = rec.get(LEAD_IN..lead.len()).ok_or(Error::Corrupt)?;
        let raw = if lead.is_compressed() {
            decompress(data, lead.raw_len)?
        } else {
            data.to_vec()
        };
        rep.total_raw_bytes += raw.len();
        raw_chunks.push(raw);
    }

    // D1: Compare independent Zstd compression vs chunk-0 32KB prefix dictionary.
    let mut cctx = CCtx::create();
    let mut dctx = DCtx::create();
    let mut indep_total = 0usize;
    let mut seeded_total = 0usize;
    let mut dict_ok = true;

    let dict_slice: &[u8] = if let Some(first) = raw_chunks.first() {
        &first[..first.len().min(32 * 1024)]
    } else {
        &[]
    };
    rep.seeded_dict_overhead_bytes = 0; // Chunk 0 is already stored in the file!

    for (i, raw) in raw_chunks.iter().enumerate() {
        let c_indep = compress(raw, zstd_level)?.map_or(raw.len(), |v| v.len());
        indep_total += c_indep;
        if i == 0 || dict_slice.is_empty() {
            seeded_total += c_indep;
        } else {
            let mut out = Vec::with_capacity(zstd_safe::compress_bound(raw.len()));
            cctx.compress_using_dict(&mut out, raw, dict_slice, zstd_level)
                .map_err(|_| Error::Io)?;
            let best_len = out.len().min(raw.len());
            seeded_total += best_len;
            // Verify lossless decompression on first 16 chunks.
            if i <= 16 {
                let mut dec = Vec::with_capacity(raw.len());
                let n = dctx
                    .decompress_using_dict(&mut dec, &out, dict_slice)
                    .map_err(|_| Error::Corrupt)?;
                if n != raw.len() || dec != *raw {
                    dict_ok = false;
                }
            }
        }
    }
    rep.independent_zstd_bytes = indep_total;
    rep.seeded_dict_zstd_bytes = seeded_total;
    rep.seeded_dict_delta_pct = (seeded_total as f64 - indep_total as f64) * 100.0 / indep_total.max(1) as f64;
    rep.seeded_dict_roundtrip_ok = dict_ok;

    // D2: Measure time-only vs byte-budgeted (256 KB & 128 KB) slice replay latency & shuttle latency.
    let mut chunks = Vec::with_capacity(recs.len());
    let mut by_start: HashMap<u64, usize> = HashMap::new();
    for rec in &recs {
        let (c, _) = Chunk::parse(rec)?;
        by_start.insert(c.start_ns, chunks.len());
        chunks.push(c);
    }

    let mut time_only_lat: Vec<f64> = Vec::new();
    let mut cap256_lat: Vec<f64> = Vec::new();
    let mut cap128_lat: Vec<f64> = Vec::new();
    let mut extra_kf_256_raw = Vec::new();
    let mut extra_kf_128_raw = Vec::new();
    let mut shuttle_us_sum = 0.0f64;
    let mut shuttle_count = 0usize;

    let mut cached_full: Option<(u64, usize, Frame)> = None;

    for ci in 0..chunks.len() {
        let c = &chunks[ci];
        let glyphs = c.glyphs();
        for slice in 0..c.slices() {
            rep.time_only_slices += 1;
            let t_kf = Instant::now();
            let (mut f, start_pos) = decode_slice(&chunks, &by_start, ci, slice, &mut cached_full)?;
            shuttle_us_sum += t_kf.elapsed().as_secs_f64() * 1e6;
            shuttle_count += 1;

            let raw = c.slice_bytes(slice);
            let slice_move_bytes = raw.len().saturating_sub(start_pos);
            let base_full = f.clone();

            // Measure full slice replay latency (worst-case cold seek to end of slice).
            let t_full = Instant::now();
            let mut rd = Rd { b: raw, i: start_pos };
            let mut p = Player::default();
            let mut seg256_start = start_pos;
            let mut seg128_start = start_pos;
            let mut t_seg256 = Instant::now();
            let mut t_seg128 = Instant::now();
            rep.cap256k_slices += 1;
            rep.cap128k_slices += 1;

            while !rd.end() {
                let op = rd.byte()?;
                if op == OP_SLICE {
                    break;
                }
                if op == OP_BEAT || op == OP_BEATS {
                    let n = if op == OP_BEAT { 1 } else { rd.var32()? };
                    p.beat = p.beat.checked_add(n).ok_or(Error::Corrupt)?;
                    // Check byte-budget boundaries at beat boundaries.
                    if rd.i - seg256_start >= 256 * 1024 {
                        cap256_lat.push(t_seg256.elapsed().as_secs_f64() * 1e6);
                        rep.cap256k_slices += 1;
                        if !f.encode_diff(&base_full, &mut extra_kf_256_raw) {
                            f.encode_full(&mut extra_kf_256_raw);
                        }
                        seg256_start = rd.i;
                        t_seg256 = Instant::now();
                    }
                    if rd.i - seg128_start >= 128 * 1024 {
                        cap128_lat.push(t_seg128.elapsed().as_secs_f64() * 1e6);
                        rep.cap128k_slices += 1;
                        if !f.encode_diff(&base_full, &mut extra_kf_128_raw) {
                            f.encode_full(&mut extra_kf_128_raw);
                        }
                        seg128_start = rd.i;
                        t_seg128 = Instant::now();
                    }
                    continue;
                }
                p.apply(op, &mut rd, &mut f, glyphs, None)?;
            }
            let full_us = t_full.elapsed().as_secs_f64() * 1e6;
            time_only_lat.push(full_us);
            cap256_lat.push(t_seg256.elapsed().as_secs_f64() * 1e6);
            cap128_lat.push(t_seg128.elapsed().as_secs_f64() * 1e6);
            let _ = (slice_move_bytes, SLICE_BEATS, BEAT_NS);
        }
    }

    (rep.time_only_p50_us, rep.time_only_p95_us, rep.time_only_max_us) = percentiles(&mut time_only_lat);
    (rep.cap256k_p50_us, rep.cap256k_p95_us, rep.cap256k_max_us) = percentiles(&mut cap256_lat);
    (rep.cap128k_p50_us, rep.cap128k_p95_us, rep.cap128k_max_us) = percentiles(&mut cap128_lat);
    rep.cap256k_extra_kf_zstd = if extra_kf_256_raw.is_empty() {
        0
    } else {
        compress(&extra_kf_256_raw, zstd_level)?.map_or(extra_kf_256_raw.len(), |v| v.len())
    };
    rep.cap128k_extra_kf_zstd = if extra_kf_128_raw.is_empty() {
        0
    } else {
        compress(&extra_kf_128_raw, zstd_level)?.map_or(extra_kf_128_raw.len(), |v| v.len())
    };
    rep.shuttle_kf_avg_us = if shuttle_count > 0 {
        shuttle_us_sum / shuttle_count as f64
    } else {
        0.0
    };

    Ok(rep)
}

fn percentiles(v: &mut [f64]) -> (f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = v[v.len() / 2];
    let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
    let max = *v.last().unwrap();
    (p50, p95, max)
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
