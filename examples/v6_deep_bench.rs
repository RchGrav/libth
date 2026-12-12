//! Deep optimization benchmark runner for Tracks A, B, C, D, and E.
//!
//! Usage:
//!   cargo run --release -p libth --example v6_deep_bench -- [--level N] <file...>

use std::path::{Path, PathBuf};

use th::rec::chunk::pack;
use th::rec::recorder::Recorder;
use th::rec::replay::{extract_replay, replay_into};
use th::rec::v6_hybrid::encode_hybrid;
use th::rec::v6_track_ab::{run_track_a, run_track_b_sparse};
use th::{Error, Result};

fn run_one(path: &Path, zstd_level: i32) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
    let loaded = extract_replay(path)?;

    let tmp_dir = std::env::temp_dir().join("backmux_deep_bench");
    std::fs::create_dir_all(&tmp_dir).map_err(|_| Error::Io)?;
    let base_path = tmp_dir.join(format!("{name}.base.th5"));

    let mut rec_base = Recorder::new(loaded.init_rows, loaded.init_cols, loaded.origin_ns);
    replay_into(&mut rec_base, &loaded.events)?;
    let base_chunks = rec_base.take_chunks();
    let mut base_out = Vec::new();
    base_out.extend_from_slice(b"THREC005");
    base_out.extend_from_slice(&loaded.origin_ns.to_le_bytes());
    for rc in &base_chunks {
        base_out.extend_from_slice(&pack(rc, zstd_level)?);
    }
    std::fs::write(&base_path, &base_out).map_err(|_| Error::Io)?;

    let arch = encode_hybrid(&loaded, zstd_level)?;
    let step = (loaded.beat_timestamps.len() / 200).max(1);
    let sample_beats: Vec<u64> = loaded.beat_timestamps.iter().copied().step_by(step).collect();

    let ta = run_track_a(&base_path, &arch, &sample_beats)?;
    let tb = run_track_b_sparse(&arch, zstd_level)?;

    let pct = |v: usize, base: usize| (v as f64 - base as f64) * 100.0 / base.max(1) as f64;
    let tot_b = tb.total_raw_bytes.max(1) as f64;

    println!("==================================================================");
    println!("DEEP TRACK A+B: {name}  (zstd{zstd_level})");
    println!("  [Track A Sub-beat] checked={} | raw_op_mm={} | observable_op_mm={} | cell_weighted_mm={}",
        ta.checked_subbeats, ta.raw_op_mismatches, ta.observable_op_mismatches, ta.cell_weighted_mismatches);
    println!("  [Track B Entropy]  raw={} B  zstd={} B | lit={:.1}% move={:.1}% set={:.1}% rep={:.1}% meta={:.1}%",
        tb.total_raw_bytes, tb.total_zstd_bytes,
        tb.bytes_literals as f64 * 100.0 / tot_b,
        tb.bytes_move as f64 * 100.0 / tot_b,
        tb.bytes_set as f64 * 100.0 / tot_b,
        tb.bytes_repeat as f64 * 100.0 / tot_b,
        tb.bytes_meta as f64 * 100.0 / tot_b);
    println!("  [Track B Patterns] moves={} (same_row_small={}, next_row_nz={}) | set_runs={} (multi_layer={})",
        tb.moves_total, tb.moves_same_row_small, tb.moves_next_row_nonzero,
        tb.set_runs_total, tb.set_runs_multi_layer);
    println!("  [Track B Opcodes]  base={} | op_style={} ({:+.2}%) | short_move={} ({:+.2}%) | both={} ({:+.2}%) | split_streams={} ({:+.2}%)",
        tb.total_zstd_bytes,
        tb.op_style_zstd, pct(tb.op_style_zstd, tb.total_zstd_bytes),
        tb.short_move_zstd, pct(tb.short_move_zstd, tb.total_zstd_bytes),
        tb.style_and_short_move_zstd, pct(tb.style_and_short_move_zstd, tb.total_zstd_bytes),
        tb.split_streams_zstd, pct(tb.split_streams_zstd, tb.total_zstd_bytes));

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
        eprintln!("Usage: v6_deep_bench [--level N] <file...>");
        std::process::exit(1);
    }
    for p in &paths {
        if let Err(e) = run_one(p, zstd_level) {
            eprintln!("ERROR on {}: {:?}", p.display(), e);
        }
    }
    Ok(())
}
