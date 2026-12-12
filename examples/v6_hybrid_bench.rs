//! Integrated Format 6 hybrid encoder benchmark with exact forward, reverse,
//! and sub-beat equivalence verification against unmodified Format 5.
//!
//! Usage:
//!   cargo run --release -p libth --example v6_hybrid_bench -- [--level N] <file...>

use std::path::{Path, PathBuf};
use std::time::Instant;

use th::rec::chunk::pack;
use th::rec::file::Recording;
use th::rec::playhead::Playhead;
use th::rec::recorder::Recorder;
use th::rec::replay::{extract_replay, frames_equivalent, replay_into};
use th::rec::v6_hybrid::encode_hybrid;
use th::rec::v6_hybrid_play::{seek_hybrid, verify_hybrid_reverse_slice};
use th::{Error, Result, BEAT_NS};

fn bench_one(path: &Path, zstd_level: i32) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
    let loaded = extract_replay(path)?;

    // 1. Unmodified Format 5 baseline.
    let tmp_dir = std::env::temp_dir().join("backmux_hybrid_bench");
    std::fs::create_dir_all(&tmp_dir).map_err(|_| Error::Io)?;
    let base_path = tmp_dir.join(format!("{name}.base.th5"));

    let t_b0 = Instant::now();
    let mut rec_base = Recorder::new(loaded.init_rows, loaded.init_cols, loaded.origin_ns);
    replay_into(&mut rec_base, &loaded.events)?;
    let base_enc_ms = t_b0.elapsed().as_secs_f64() * 1e3;
    let base_chunks = rec_base.take_chunks();
    let t_bp = Instant::now();
    let mut base_out = Vec::new();
    base_out.extend_from_slice(b"THREC005");
    base_out.extend_from_slice(&loaded.origin_ns.to_le_bytes());
    let mut base_raw = 0usize;
    for rc in &base_chunks {
        base_raw += rc.len();
        let p = pack(rc, zstd_level)?;
        base_out.extend_from_slice(&p);
    }
    let base_pack_ms = t_bp.elapsed().as_secs_f64() * 1e3;
    let base_zstd = base_out.len();
    std::fs::write(&base_path, &base_out).map_err(|_| Error::Io)?;

    // 2. Integrated Format 6 hybrid encoder.
    let arch = encode_hybrid(&loaded, zstd_level)?;
    let st = &arch.stats;

    // 3. Exact forward + sub-beat equivalence against unmodified Format 5.
    let mut rec_f5 = Recording::open(&base_path)?;
    let mut ph_f5 = Playhead::default();
    let step = (loaded.beat_timestamps.len() / 300).max(1);
    let sample_beats: Vec<u64> = loaded.beat_timestamps.iter().copied().step_by(step).collect();
    let mut fwd_checked = 0usize;
    let mut fwd_mismatches = 0usize;
    let mut sub_checked = 0usize;
    let mut sub_mismatches = 0usize;

    let t_play_hyb = Instant::now();
    for &t in &sample_beats {
        let fb = ph_f5.seek(&mut rec_f5, t, false)?.clone();
        let gb = rec_f5.glyphs_at(t)?;
        let fh = seek_hybrid(&arch, t, false, None)?;
        fwd_checked += 1;
        if !frames_equivalent(&fb, gb, &fh, &arch.dicts.glyphs) {
            if fwd_mismatches < 2 {
                eprintln!("  [DBG fwd mm] t={} base(act={},cur={:?},cf={},rc={}x{},ex={}) hyb(act={},cur={:?},cf={},rc={}x{},ex={}) cells_eq={}",
                    t, fb.active, fb.cursor, fb.cursor_flags, fb.rows, fb.cols, fb.extra.len(),
                    fh.active, fh.cursor, fh.cursor_flags, fh.rows, fh.cols, fh.extra.len(),
                    fb.screens[usize::from(fb.active)].layers[1..] == fh.screens[usize::from(fh.active)].layers[1..]);
            }
            fwd_mismatches += 1;
        }
        // Sub-beat spread at 0.5 of beat.
        let t_sub = t + BEAT_NS / 2;
        let fb_s = ph_f5.seek(&mut rec_f5, t_sub, true)?.clone();
        let gb_s = rec_f5.glyphs_at(t_sub)?;
        let fh_s = seek_hybrid(&arch, t_sub, true, None)?;
        sub_checked += 1;
        if !frames_equivalent(&fb_s, gb_s, &fh_s, &arch.dicts.glyphs) {
            sub_mismatches += 1;
        }
    }
    let hyb_play_ms = t_play_hyb.elapsed().as_secs_f64() * 1e3;

    // 4. Exact reverse playback equivalence via Note undo stack across sampled slices.
    let mut rev_beats = 0usize;
    let mut rev_mismatches = 0usize;
    let chunk_step = (arch.chunks.len() / 16).max(1);
    for ci in (0..arch.chunks.len()).step_by(chunk_step) {
        let slice_step = (arch.chunks[ci].slice_starts.len() / 4).max(1);
        for si in (0..arch.chunks[ci].slice_starts.len()).step_by(slice_step) {
            let (b_cnt, mm) = verify_hybrid_reverse_slice(&arch, ci, si)?;
            rev_beats += b_cnt;
            rev_mismatches += mm;
        }
    }

    let indep_pct = (st.zstd_indep_bytes as f64 - base_zstd as f64) * 100.0 / base_zstd.max(1) as f64;
    let seeded_pct = (st.zstd_seeded_bytes as f64 - base_zstd as f64) * 100.0 / base_zstd.max(1) as f64;

    println!("==================================================================");
    println!("HYBRID V6: {name}  (level={zstd_level}, {} chunks, {} slices, {} byte-splits)",
        arch.chunks.len(), st.slices_total, st.slices_byte_split);
    println!("  F5 Baseline:   raw={} B  zstd{}={} B  enc={:.1}ms  pack={:.1}ms",
        base_raw, zstd_level, base_zstd, base_enc_ms, base_pack_ms);
    println!("  V6 Hybrid:     raw={} B  indep={} B ({:+.2}%)  seeded={} B ({:+.2}%)  enc={:.1}ms  pack={:.1}ms",
        st.raw_total_bytes, st.zstd_indep_bytes, indep_pct, st.zstd_seeded_bytes, seeded_pct,
        st.encode_ms, st.pack_seeded_ms);
    println!("  OP_ONE modes:  sparse={}  bitmap_cell={}  bitmap_gs={}  scrolls={} | dict(G={},S={},C={}) | scroll_idx={}B zstd",
        st.one_changes_sparse, st.one_changes_bitmap_cell, st.one_changes_bitmap_gs, st.one_scrolls_emitted,
        arch.dicts.glyphs.len(), arch.dicts.styles.len(), arch.dicts.cells.len(), st.scroll_index_zstd_bytes);
    println!("  Equivalence:   fwd={}/{} (mm={})  subbeat={}/{} (mm={})  rev={}/{} (mm={})  play_check={:.1}ms",
        fwd_checked - fwd_mismatches, fwd_checked, fwd_mismatches,
        sub_checked - sub_mismatches, sub_checked, sub_mismatches,
        rev_beats - rev_mismatches, rev_beats, rev_mismatches, hyb_play_ms);

    let _ = std::fs::remove_file(&base_path);
    Ok(())
}

fn main() -> Result<()> {
    let mut zstd_level = 19i32;
    let mut paths = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--level" {
            if let Some(v) = it.next() {
                zstd_level = v.parse().unwrap_or(19);
            }
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() {
        eprintln!("Usage: v6_hybrid_bench [--level N] <file...>");
        std::process::exit(1);
    }
    for p in &paths {
        if let Err(e) = bench_one(p, zstd_level) {
            eprintln!("ERROR on {}: {:?}", p.display(), e);
        }
    }
    Ok(())
}
