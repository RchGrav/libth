//! Tracks C, D, and E benchmark runner:
//! - Track C: OP_ONE selection policies (MinRaw vs AlwaysSparse vs AlwaysBitmap vs DensityAware)
//! - Track D: Async chunk finalization (per-chunk Zstd winner, seeded dict, split-stream)
//! - Track E: big.html at Zstd 9/12/19 + per-layer change distribution & layered mask codec.
//!
//! Usage:
//!   cargo run --release -p libth --example v6_cde_bench -- [--level N] [--track-e] <file...>

use std::path::{Path, PathBuf};

use th::rec::replay::extract_replay;
use th::rec::v6_track_cde::{run_track_cd, run_track_e_layers};
use th::Result;

fn run_one(path: &Path, zstd_level: i32, run_e: bool) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
    let loaded = extract_replay(path)?;

    if run_e {
        let e = run_track_e_layers(&loaded, zstd_level)?;
        let tot = e.total_changed_cells.max(1) as f64;
        println!("==================================================================");
        println!("TRACK E LAYERS: {name}  (zstd{zstd_level}, changed_cells={})", e.total_changed_cells);
        println!("  Layer activity: glyph={:.1}% fg={:.1}% bg={:.1}% attr={:.1}% ul={:.2}% link={:.2}%",
            e.glyph_changed as f64 * 100.0 / tot,
            e.fg_changed as f64 * 100.0 / tot,
            e.bg_changed as f64 * 100.0 / tot,
            e.attr_changed as f64 * 100.0 / tot,
            e.ul_changed as f64 * 100.0 / tot,
            e.link_changed as f64 * 100.0 / tot);
        println!("  Unique colors:  fg={} bg={}", e.unique_fg_rgb, e.unique_bg_rgb);
        println!("  Layered mask:   raw={} B  masked_zstd={} B  vs unmasked_2l_zstd={} B ({:+.2}%)",
            e.layered_mask_raw, e.layered_mask_zstd, e.unmasked_2l_zstd,
            (e.layered_mask_zstd as f64 - e.unmasked_2l_zstd as f64) * 100.0 / e.unmasked_2l_zstd.max(1) as f64);
        return Ok(());
    }

    let cd = run_track_cd(&loaded, zstd_level)?;
    let pct = |v: usize, b: usize| (v as f64 - b as f64) * 100.0 / b.max(1) as f64;

    println!("==================================================================");
    println!("TRACK C+D: {name}  (zstd{zstd_level})");
    println!("  [C Policies Indep]  min_raw={} | all_sparse={} ({:+.2}%) | all_bitmap={} ({:+.2}%, n={}) | density={} ({:+.2}%, n={})",
        cd.min_raw_zstd,
        cd.all_sparse_zstd, pct(cd.all_sparse_zstd, cd.min_raw_zstd),
        cd.all_bitmap_zstd, pct(cd.all_bitmap_zstd, cd.min_raw_zstd), cd.all_bitmap_count,
        cd.density_zstd, pct(cd.density_zstd, cd.min_raw_zstd), cd.density_bitmap_count);
    println!("  [C Policies Seeded] min_raw={} | all_sparse={} ({:+.2}%) | all_bitmap={} ({:+.2}%) | density={} ({:+.2}%)",
        cd.min_raw_seeded_zstd,
        cd.all_sparse_seeded_zstd, pct(cd.all_sparse_seeded_zstd, cd.min_raw_seeded_zstd),
        cd.all_bitmap_seeded_zstd, pct(cd.all_bitmap_seeded_zstd, cd.min_raw_seeded_zstd),
        cd.density_seeded_zstd, pct(cd.density_seeded_zstd, cd.min_raw_seeded_zstd));
    println!("  [C Encode CPU]      min_raw={:.1}ms | all_sparse={:.1}ms | all_bitmap={:.1}ms | density={:.1}ms",
        cd.min_raw_enc_ms, cd.all_sparse_enc_ms, cd.all_bitmap_enc_ms, cd.density_enc_ms);
    println!("  [D Async Finalize]  per_chunk_indep={} ({:+.2}%) | per_chunk_seeded={} ({:+.2}%) | picked(bm={}, sp={}) | finalize={:.1}ms",
        cd.async_per_chunk_zstd, pct(cd.async_per_chunk_zstd, cd.min_raw_zstd),
        cd.async_per_chunk_seeded_zstd, pct(cd.async_per_chunk_seeded_zstd, cd.min_raw_seeded_zstd),
        cd.async_chunks_picked_bitmap, cd.async_chunks_picked_sparse, cd.async_finalize_ms);
    Ok(())
}

fn main() -> Result<()> {
    let mut zstd_level = 19i32;
    let mut run_e = false;
    let mut paths = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--level" {
            if let Some(v) = it.next() {
                zstd_level = v.parse().unwrap_or(19);
            }
        } else if arg == "--track-e" {
            run_e = true;
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() {
        eprintln!("Usage: v6_cde_bench [--level N] [--track-e] <file...>");
        std::process::exit(1);
    }
    for p in &paths {
        if let Err(e) = run_one(p, zstd_level, run_e) {
            eprintln!("ERROR on {}: {:?}", p.display(), e);
        }
    }
    Ok(())
}
