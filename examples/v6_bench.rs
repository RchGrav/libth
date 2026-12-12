//! Format 6 (THK6 / VTC) comprehensive experiment runner.
//!
//! Benchmarks Tracks B, C, FX, and D across real `.th5` and `.html` recordings,
//! operating on the motion-compensated `.th5` stream (so all interactions with
//! vertical motion compensation are measured directly!).
//!
//! Usage:
//!   cargo run --release -p libth --example v6_bench -- [--level N] [--fx-max N] <file...>

use std::path::{Path, PathBuf};

use th::rec::chunk::pack;
use th::rec::recorder::Recorder;
use th::rec::replay::{extract_replay, replay_into};
use th::rec::v6_dict::run_track_b;
use th::rec::v6_fx::run_track_fx;
use th::rec::v6_residuals::run_track_c;
use th::rec::v6_system::run_track_d;
use th::{Error, Result};

fn build_motion_th5(src: &Path, dst: &Path, zstd_level: i32) -> Result<usize> {
    let loaded = extract_replay(src)?;
    let mut rec = Recorder::new(loaded.init_rows, loaded.init_cols, loaded.origin_ns);
    rec.set_motion_compensation(true);
    replay_into(&mut rec, &loaded.events)?;
    let raw_chunks = rec.take_chunks();
    let mut out = Vec::new();
    out.extend_from_slice(b"THREC005");
    out.extend_from_slice(&loaded.origin_ns.to_le_bytes());
    for rc in &raw_chunks {
        let p = pack(rc, zstd_level)?;
        out.extend_from_slice(&p);
    }
    std::fs::write(dst, &out).map_err(|_| Error::Io)?;
    Ok(out.len())
}

fn run_one(path: &Path, zstd_level: i32, fx_max: usize) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
    let tmp_dir = std::env::temp_dir().join("backmux_v6_bench");
    std::fs::create_dir_all(&tmp_dir).map_err(|_| Error::Io)?;
    let mot_path = tmp_dir.join(format!("{name}.mot.th5"));
    let mot_file_bytes = build_motion_th5(path, &mot_path, zstd_level)?;

    println!("==================================================================");
    println!("V6 EXPERIMENTS: {name}  (F5+Motion zstd{zstd_level}={mot_file_bytes} B)");

    // Track B: Space-preserving pen + 3 dictionaries + saturation + adaptive bit width + nibble freq
    let b = run_track_b(&mot_path, zstd_level)?;
    let sp_raw_pct = (b.space_pen_raw as f64 - b.f5_moves_raw as f64) * 100.0 / b.f5_moves_raw.max(1) as f64;
    let sp_zstd_pct = (b.space_pen_zstd as f64 - b.f5_moves_zstd as f64) * 100.0 / b.f5_moves_zstd.max(1) as f64;
    println!("  [B1 Space Pen]    f5_raw={} sp_raw={} ({:+.2}%) | f5_zstd={} sp_zstd={} ({:+.2}%) | flips_saved={} verified={}",
        b.f5_moves_raw, b.space_pen_raw, sp_raw_pct, b.f5_moves_zstd, b.space_pen_zstd, sp_zstd_pct,
        b.space_pen_flips_saved, b.space_pen_verified);
    println!("  [B2 Dict Card]    writes={} unique_G={} unique_S={} unique_C={} (G*S={}) | top15={:.1}% top63={:.1}% top255={:.1}%",
        b.total_cell_writes, b.unique_glyphs, b.unique_styles, b.unique_cells,
        b.unique_glyphs.saturating_mul(b.unique_styles),
        b.top15_cell_coverage_pct, b.top63_cell_coverage_pct, b.top255_cell_coverage_pct);
    println!("  [B2 Saturation]   10%={:?} 25%={:?} 50%={:?} 75%={:?} 100%={:?}",
        b.saturation[0], b.saturation[1], b.saturation[2], b.saturation[3], b.saturation[4]);
    println!("  [B2 Encodings]    sep_GS: raw={} zstd={} | cid_var: raw={} zstd={} | cid_u16: raw={} zstd={} | cid_{}b: raw={} zstd={} | nibble_freq: raw={} zstd={} ok={}",
        b.sep_glyph_style_raw, b.sep_glyph_style_zstd,
        b.cell_id_varint_raw, b.cell_id_varint_zstd,
        b.cell_id_u16_raw, b.cell_id_u16_zstd,
        b.cell_adaptive_bits, b.cell_adaptive_raw, b.cell_adaptive_zstd,
        b.cell_nibble_freq_raw, b.cell_nibble_freq_zstd, b.dict_roundtrip_ok);

    // Track C: Double-buffer residuals (Direct vs XOR vs Arith), 6L vs 2L vs 1C, coords skip vs bitmap, 2D blit
    let c = run_track_c(&mot_path, zstd_level)?;
    println!("  [C Coords]        deltas={} changed_cells={} | skip: raw={} zstd={} | bitmap: raw={} zstd={}",
        c.total_deltas, c.total_changed_cells,
        c.coords_skip_raw, c.coords_skip_zstd, c.coords_bitmap_raw, c.coords_bitmap_zstd);
    println!("  [C Layer/Resid]   6L_dir={} | 2L_dir={} 2L_xor={} 2L_ari={} | 1C_dir={} 1C_xor={} 1C_ari={} (zstd{}) ok={}",
        c.six_layer_direct_zstd,
        c.two_layer_direct_zstd, c.two_layer_xor_zstd, c.two_layer_arith_zstd,
        c.one_cell_direct_zstd, c.one_cell_xor_zstd, c.one_cell_arith_zstd,
        zstd_level, c.residuals_roundtrip_ok);
    println!("  [C Combos]        bitmap+2L_dir={} bitmap+2L_xor={} bitmap+1C_dir={} | enc={:.1}ms dec_xor={:.2}ms | blit2d_cands={} extra_cells={}",
        c.combo_bitmap_2l_direct_zstd, c.combo_bitmap_2l_xor_zstd, c.combo_bitmap_1c_direct_zstd,
        c.enc_2l_direct_ms, c.dec_2l_xor_ms, c.blit2d_candidates, c.blit2d_extra_cells);

    // Track D: Seeded Zstd dictionary + byte-budgeted slices + shuttle latency
    let d = run_track_d(&mot_path, zstd_level)?;
    println!("  [D1 Seeded Dict]  chunks={} indep_zstd={} seeded_zstd={} ({:+.2}%) ok={}",
        d.chunks, d.independent_zstd_bytes, d.seeded_dict_zstd_bytes, d.seeded_dict_delta_pct, d.seeded_dict_roundtrip_ok);
    println!("  [D2 Byte Slices]  time_only({}): p50={:.0}us p95={:.0}us max={:.0}us | cap256k({}): p50={:.0}us p95={:.0}us max={:.0}us +kf={}B | cap128k({}): p50={:.0}us p95={:.0}us max={:.0}us +kf={}B | shuttle_kf={:.1}us",
        d.time_only_slices, d.time_only_p50_us, d.time_only_p95_us, d.time_only_max_us,
        d.cap256k_slices, d.cap256k_p50_us, d.cap256k_p95_us, d.cap256k_max_us, d.cap256k_extra_kf_zstd,
        d.cap128k_slices, d.cap128k_p50_us, d.cap128k_p95_us, d.cap128k_max_us, d.cap128k_extra_kf_zstd,
        d.shuttle_kf_avg_us);

    // Track FX: Run when recording has Braille/truecolor FX (or explicitly requested via fx_max > 0)
    if fx_max > 0 {
        let fx = run_track_fx(&mot_path, zstd_level, fx_max)?;
        if fx.braille_cells > 0 || fx.truecolor_fg_cells > 10_000 {
            println!("  [FX Overview]     frames={} beats={} ({:.2} f/b) braille_cells={} truecolor_fg={}",
                fx.total_frames, fx.total_beats, fx.frames_per_beat, fx.braille_cells, fx.truecolor_fg_cells);
            println!("  [FX1 Braille]     raw={} direct_zstd={} temporal_xor_zstd={} spatial_xor_zstd={} ok={}",
                fx.braille_raw_bytes, fx.braille_direct_zstd, fx.braille_temporal_xor_zstd,
                fx.braille_spatial_xor_zstd, fx.braille_roundtrip_ok);
            println!("  [FX2 Truecolor]   raw={} inter={} planar={} spat_d={} temp_d={} mixed={} ycg_t={} ycg_s={} rgb565_lossy={} ok={}",
                fx.rgb_raw_bytes, fx.rgb_interleaved_zstd, fx.rgb_planar_zstd,
                fx.rgb_spatial_delta_zstd, fx.rgb_temporal_delta_zstd, fx.rgb_mixed_pred_zstd,
                fx.ycgcor_temporal_zstd, fx.ycgcor_spatial_zstd, fx.rgb565_lossy_zstd, fx.ycgcor_roundtrip_ok);
            println!("  [FX3 Coalesce]    all_subbeat_zstd={} coalesced_16hz_zstd={} ({:+.2}%)",
                fx.all_subbeat_frames_zstd, fx.coalesced_16hz_zstd,
                (fx.coalesced_16hz_zstd as f64 - fx.all_subbeat_frames_zstd as f64) * 100.0
                    / fx.all_subbeat_frames_zstd.max(1) as f64);
        }
    }

    let _ = std::fs::remove_file(&mot_path);
    Ok(())
}

fn main() -> Result<()> {
    let mut zstd_level = 19i32;
    let mut fx_max = 0usize;
    let mut paths = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--level" {
            if let Some(v) = it.next() {
                zstd_level = v.parse().unwrap_or(19);
            }
        } else if arg == "--fx-max" {
            if let Some(v) = it.next() {
                fx_max = v.parse().unwrap_or(0);
            }
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() {
        eprintln!("Usage: v6_bench [--level N] [--fx-max N] <file...>");
        std::process::exit(1);
    }
    for p in &paths {
        if let Err(e) = run_one(p, zstd_level, fx_max) {
            eprintln!("ERROR on {}: {:?}", p.display(), e);
        }
    }
    Ok(())
}
