//! Reproducible benchmark for Format 5 vertical motion compensation (Phase 2)
//! and spatially derived scrollback deduplication (Phase 3 / Primary Objective).
//!
//! Usage:
//!   cargo run --release -p libth --example motion_bench -- <recording.th5|export.html> [...]

use std::path::{Path, PathBuf};
use std::time::Instant;

use th::rec::chunk::{pack, LeadIn};
use th::rec::file::Recording;
use th::rec::playhead::Playhead;
use th::rec::recorder::Recorder;
use th::rec::replay::{extract_replay, frames_equivalent, replay_into, LoadedRecording};
use th::rec::scroll_index::{analyze_scrollback, capture_row, EvictedRow, ScrollIndex, ScrollRef};
use th::{Error, Result, BEAT_NS};

const DEFAULT_ZSTD_LEVEL: i32 = 19; // BACKMUX_MOVES_LEVEL

fn write_th5_file(path: &Path, origin_ns: u64, packed_chunks: &[Vec<u8>]) -> Result<usize> {
    let mut out = Vec::new();
    out.extend_from_slice(b"THREC005");
    out.extend_from_slice(&origin_ns.to_le_bytes());
    for c in packed_chunks {
        out.extend_from_slice(c);
    }
    std::fs::write(path, &out).map_err(|_| Error::Io)?;
    Ok(out.len())
}

struct RunResult {
    capture_ms: f64,
    pack_ms: f64,
    raw_bytes: usize,
    compressed_bytes: usize,
    file_bytes: usize,
    stats: th::rec::motion::MotionStats,
    motion_mem_bytes: usize,
}

fn run_recorder(loaded: &LoadedRecording, motion: bool, out_path: &Path, zstd_level: i32) -> Result<RunResult> {
    let t0 = Instant::now();
    let mut rec = Recorder::new(loaded.init_rows, loaded.init_cols, loaded.origin_ns);
    rec.set_motion_compensation(motion);
    replay_into(&mut rec, &loaded.events)?;
    let capture_ms = t0.elapsed().as_secs_f64() * 1e3;

    let stats = rec.motion_stats();
    let motion_mem_bytes = rec.motion_memory_bytes();
    let raw_chunks = rec.take_chunks();

    let t_pack = Instant::now();
    let mut packed_chunks = Vec::with_capacity(raw_chunks.len());
    let mut raw_bytes = 0usize;
    let mut compressed_bytes = 0usize;
    for rc in &raw_chunks {
        let lead = LeadIn::parse(rc)?;
        raw_bytes += lead.raw_len;
        let p = pack(rc, zstd_level)?;
        compressed_bytes += p.len();
        packed_chunks.push(p);
    }
    let pack_ms = t_pack.elapsed().as_secs_f64() * 1e3;
    let file_bytes = write_th5_file(out_path, loaded.origin_ns, &packed_chunks)?;

    Ok(RunResult {
        capture_ms,
        pack_ms,
        raw_bytes,
        compressed_bytes,
        file_bytes,
        stats,
        motion_mem_bytes,
    })
}

/// Verifies forward + reverse playback equivalence (whole-beat AND sub-beat spread)
/// and measures forward/reverse playback CPU time.
fn verify_and_bench_playback(
    base_path: &Path,
    exp_path: &Path,
    beats: &[u64],
) -> Result<(f64, f64, f64, f64, usize, usize)> {
    let mut rec_base = Recording::open(base_path)?;
    let mut rec_exp = Recording::open(exp_path)?;
    let mut ph_base = Playhead::default();
    let mut ph_exp = Playhead::default();

    // Sample up to 400 beats evenly across the recording, plus 4 sub-beat spread points each.
    let step = (beats.len() / 400).max(1);
    let sample_beats: Vec<u64> = beats.iter().copied().step_by(step).collect();
    let mut checked = 0usize;
    let mut mismatches = 0usize;

    // Build chunk glyph lookup maps for exact glyph-text equivalence.
    let mut check_at = |t: u64, spread: bool, rb: &mut Recording, pb: &mut Playhead, re: &mut Recording, pe: &mut Playhead| -> Result<()> {
        let fb = pb.seek(rb, t, spread)?.clone();
        let fe = pe.seek(re, t, spread)?.clone();
        let gb = rb.glyphs_at(t)?;
        let ge = re.glyphs_at(t)?;
        checked += 1;
        if !frames_equivalent(&fb, gb, &fe, ge) {
            mismatches += 1;
        }
        Ok(())
    };

    // Forward pass equivalence (whole beat + sub-beat spread 0.25, 0.50, 0.75).
    for &t in &sample_beats {
        check_at(t, false, &mut rec_base, &mut ph_base, &mut rec_exp, &mut ph_exp)?;
        check_at(t + BEAT_NS / 2, true, &mut rec_base, &mut ph_base, &mut rec_exp, &mut ph_exp)?;
    }
    // Reverse pass equivalence.
    for &t in sample_beats.iter().rev() {
        check_at(t, false, &mut rec_base, &mut ph_base, &mut rec_exp, &mut ph_exp)?;
        check_at(t + BEAT_NS / 2, true, &mut rec_base, &mut ph_base, &mut rec_exp, &mut ph_exp)?;
    }

    // Benchmark forward & reverse playback CPU time separately.
    let bench_dir = |rec: &mut Recording, times: &[u64], rev: bool| -> Result<f64> {
        let mut ph = Playhead::default();
        let t0 = Instant::now();
        if rev {
            for &t in times.iter().rev() {
                let _ = ph.seek(rec, t, false)?;
            }
        } else {
            for &t in times {
                let _ = ph.seek(rec, t, false)?;
            }
        }
        Ok(t0.elapsed().as_secs_f64() * 1e3)
    };

    let base_fwd_ms = bench_dir(&mut rec_base, &sample_beats, false)?;
    let base_rev_ms = bench_dir(&mut rec_base, &sample_beats, true)?;
    let exp_fwd_ms = bench_dir(&mut rec_exp, &sample_beats, false)?;
    let exp_rev_ms = bench_dir(&mut rec_exp, &sample_beats, true)?;

    Ok((base_fwd_ms, base_rev_ms, exp_fwd_ms, exp_rev_ms, checked, mismatches))
}

fn collect_scrolls_from_th5(
    exp_path: &Path,
    explicit_scrolls: &std::collections::HashSet<(u64, u16, u16, i32)>,
) -> Result<(ScrollIndex, Vec<EvictedRow>, usize, usize)> {
    let loaded = extract_replay(exp_path)?;
    let mut rec = Recorder::new(loaded.init_rows, loaded.init_cols, loaded.origin_ns);
    let mut index = ScrollIndex::default();
    let mut evicted = Vec::new();
    let mut buf = Vec::new();
    let mut cur_beat = 0u64;
    let mut move_in_beat = 0u32;
    let mut inside_one = false;

    for ev in &loaded.events {
        match ev {
            th::rec::replay::ReplayEvent::BeginChange => {
                inside_one = true;
                rec.begin_change();
            }
            th::rec::replay::ReplayEvent::EndChange => {
                inside_one = false;
                move_in_beat += 1;
                rec.end_change();
            }
            th::rec::replay::ReplayEvent::Scroll { now_ns, top, bottom, k } => {
                let b = now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
                if b != cur_beat {
                    cur_beat = b;
                    move_in_beat = 0;
                }
                let explicit = explicit_scrolls.contains(&(*now_ns, *top, *bottom, *k));
                let screen = rec.frame().active;
                // Capture ground-truth evicted rows right BEFORE applying scroll.
                if *k > 0 {
                    let count = (*k as u16).min(bottom - top + 1);
                    for i in 0..count {
                        let r = top + i;
                        if r < rec.frame().rows {
                            evicted.push(capture_row(rec.frame(), rec.glyphs(), r, *now_ns, *top, *bottom, explicit));
                        }
                    }
                }
                index.entries.push(ScrollRef {
                    time_ns: *now_ns,
                    move_index: move_in_beat,
                    screen,
                    top: *top,
                    bottom: *bottom,
                    k: *k,
                    explicit,
                    wrap_bits: 0,
                });
                rec.scroll(*now_ns, *top, *bottom, *k)?;
                if !inside_one {
                    move_in_beat += 1;
                }
            }
            th::rec::replay::ReplayEvent::Write { now_ns, row, col, cells } => {
                let b = now_ns.saturating_sub(loaded.origin_ns) / BEAT_NS;
                if b != cur_beat {
                    cur_beat = b;
                    move_in_beat = 0;
                }
                buf.clear();
                for c in cells {
                    buf.push(th::rec::recorder::CellIn {
                        text: &c.text,
                        fg: c.fg,
                        bg: c.bg,
                        attr: c.attr,
                        underline_color: c.underline_color,
                        link: c.link,
                    });
                }
                rec.write(*now_ns, *row, *col, &buf)?;
                if !inside_one {
                    move_in_beat += 1;
                }
            }
            th::rec::replay::ReplayEvent::Cursor { now_ns, row, col } => {
                rec.cursor(*now_ns, *row, *col)?;
            }
            th::rec::replay::ReplayEvent::CursorFlags { now_ns, flags } => {
                rec.cursor_flags(*now_ns, *flags)?;
            }
            th::rec::replay::ReplayEvent::Resize { now_ns, rows, cols } => {
                rec.resize(*now_ns, *rows, *cols)?;
            }
            th::rec::replay::ReplayEvent::Screen { now_ns, alternate } => {
                rec.screen(*now_ns, *alternate)?;
            }
            th::rec::replay::ReplayEvent::Extra { now_ns, bytes } => {
                rec.extra(*now_ns, bytes)?;
            }
            th::rec::replay::ReplayEvent::Bell { now_ns } => {
                rec.bell(*now_ns)?;
            }
        }
    }

    // Verify beat-boundary retrieval fidelity against ground-truth evicted rows.
    let mut recording = Recording::open(exp_path)?;
    let mut ph = Playhead::default();
    let mut ev_idx = 0usize;
    let mut exact_beat_rows = 0usize;
    let mut subbeat_needed_rows = 0usize;
    for e in &index.entries {
        if e.k > 0 {
            let seek_t = e.time_ns.saturating_sub(1);
            let frame = ph.seek(&mut recording, seek_t, false)?.clone();
            let glyphs = recording.glyphs_at(seek_t)?;
            let count = (e.k as u16).min(e.bottom - e.top + 1);
            for i in 0..count {
                if ev_idx >= evicted.len() {
                    break;
                }
                let gt = &evicted[ev_idx];
                ev_idx += 1;
                let row = e.top + i;
                if row < frame.rows {
                    let recon = capture_row(&frame, glyphs, row, e.time_ns, e.top, e.bottom, e.explicit);
                    if recon.cells.len() == gt.cells.len()
                        && recon.cells.iter().zip(&gt.cells).all(|((ta, ca), (tb, cb))| ta == tb && ca[1..] == cb[1..])
                    {
                        exact_beat_rows += 1;
                    } else {
                        subbeat_needed_rows += 1;
                    }
                } else {
                    subbeat_needed_rows += 1;
                }
            }
        }
    }

    Ok((index, evicted, exact_beat_rows, subbeat_needed_rows))
}

fn benchmark_one(path: &Path, zstd_level: i32) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
    let loaded = extract_replay(path)?;

    let mut explicit_set = std::collections::HashSet::new();
    for ev in &loaded.events {
        if let th::rec::replay::ReplayEvent::Scroll { now_ns, top, bottom, k } = ev {
            explicit_set.insert((*now_ns, *top, *bottom, *k));
        }
    }

    let tmp_dir = std::env::temp_dir().join("backmux_motion_bench");
    std::fs::create_dir_all(&tmp_dir).map_err(|_| Error::Io)?;
    let base_path = tmp_dir.join(format!("{name}.base.th5"));
    let exp_path = tmp_dir.join(format!("{name}.exp.th5"));

    let base = run_recorder(&loaded, false, &base_path, zstd_level).map_err(|e| { eprintln!("  stage=base_rec: {e:?}"); e })?;
    let exp = run_recorder(&loaded, true, &exp_path, zstd_level).map_err(|e| { eprintln!("  stage=exp_rec: {e:?}"); e })?;

    let (base_fwd_ms, base_rev_ms, exp_fwd_ms, exp_rev_ms, checked, mismatches) =
        verify_and_bench_playback(&base_path, &exp_path, &loaded.beat_timestamps).map_err(|e| { eprintln!("  stage=playback: {e:?}"); e })?;

    let (scroll_index, evicted, exact_beat_rows, subbeat_needed_rows) = collect_scrolls_from_th5(&exp_path, &explicit_set).map_err(|e| { eprintln!("  stage=collect_scrolls: {e:?}"); e })?;
    let mut rec_exp = Recording::open(&exp_path).map_err(|e| { eprintln!("  stage=open_exp: {e:?}"); e })?;
    let sb = analyze_scrollback(&scroll_index, &evicted, loaded.origin_ns, &mut rec_exp).map_err(|e| { eprintln!("  stage=analyze_sb: {e:?}"); e })?;

    // Check if a sibling .thst file exists on disk.
    let sibling_thst = path.with_extension("thst");
    let disk_thst_bytes = std::fs::metadata(&sibling_thst).map(|m| m.len() as usize).unwrap_or(0);

    let raw_delta_pct = (exp.raw_bytes as f64 - base.raw_bytes as f64) * 100.0 / base.raw_bytes.max(1) as f64;
    let zstd_delta_pct = (exp.compressed_bytes as f64 - base.compressed_bytes as f64) * 100.0 / base.compressed_bytes.max(1) as f64;
    let file_delta_pct = (exp.file_bytes as f64 - base.file_bytes as f64) * 100.0 / base.file_bytes.max(1) as f64;

    println!("==================================================================");
    println!("RECORDING: {name} ({}x{}, {} chunks, {} beats)", loaded.init_rows, loaded.init_cols, loaded.orig_chunks, loaded.beat_timestamps.len());
    println!("  Input structure: OP_ONE_changes={} explicit_scrolls={} resizes={} screen_switches={}",
        loaded.one_changes, loaded.explicit_scrolls, loaded.resizes, loaded.screen_switches);
    println!("  Original THK5:   raw={} B  compressed={} B", loaded.orig_raw_bytes, loaded.orig_compressed_bytes);
    println!("  --- Phase 2: Vertical Motion Compensation ---");
    println!("  Baseline (unmod): raw={} B  zstd{}={} B  file={} B  capture={:.2}ms  pack={:.1}ms",
        base.raw_bytes, zstd_level, base.compressed_bytes, base.file_bytes, base.capture_ms, base.pack_ms);
    println!("  Motion   (proto): raw={} B  zstd{}={} B  file={} B  capture={:.2}ms  pack={:.1}ms",
        exp.raw_bytes, zstd_level, exp.compressed_bytes, exp.file_bytes, exp.capture_ms, exp.pack_ms);
    println!("  Size delta:       raw={:+.2}%  zstd{}={:+.2}%  file={:+.2}%",
        raw_delta_pct, zstd_level, zstd_delta_pct, file_delta_pct);
    println!("  Motion stats:     changes_seen={} searched={} candidates={} emitted={} rejected_bytes={} displaced_rows={}",
        exp.stats.changes_seen, exp.stats.changes_searched, exp.stats.candidates_found,
        exp.stats.scrolls_emitted, exp.stats.scrolls_rejected_bytes, exp.stats.displaced_rows);
    println!("  Motion cost:      search={:.2}ms  verify={:.2}ms  hash_upd={:.2}ms  mem={} B",
        exp.stats.search_ns as f64 / 1e6, exp.stats.verify_ns as f64 / 1e6,
        exp.stats.hash_update_ns as f64 / 1e6, exp.motion_mem_bytes);
    println!("  Playback CPU:     base_fwd={:.2}ms base_rev={:.2}ms | exp_fwd={:.2}ms exp_rev={:.2}ms",
        base_fwd_ms, base_rev_ms, exp_fwd_ms, exp_rev_ms);
    println!("  Equivalence:      checked={} states (fwd+rev, beat+subbeat)  mismatches={}", checked, mismatches);
    println!("  --- Phase 3 / Primary: Spatially Derived Scrollback ---");
    println!("  Scroll events:    total={}  explicit(up={},down={})  inferred(up={},down={})",
        sb.total_events, sb.explicit_up_events, sb.explicit_down_events, sb.inferred_up_events, sb.inferred_down_events);
    println!("  Region profile:   primary_up={}  alt_up={}  fixed_header(top>0)={}  fixed_footer_rows={}",
        sb.primary_up_events, sb.alt_up_events, sb.fixed_header_events, sb.fixed_footer_events);
    println!("  Evicted rows:     total={}  explicit_row0_primary={}  unique={}  blank={}  adj_repeat={}  nav_revisit={}  progress_like={}",
        sb.evicted_rows_total, sb.evicted_rows_explicit_row0_primary, sb.evicted_rows_unique_history,
        sb.evicted_rows_blank, sb.evicted_rows_repeated_adjacent, sb.evicted_rows_nav_revisit, sb.progress_like_rows);
    println!("  Storage compare:  disk_thst={} B | sim_pushline_thst={} B | sim_all_up_thst={} B | index_raw={} B | index_zstd19={} B",
        disk_thst_bytes, sb.pushline_thst_bytes, sb.all_up_thst_bytes, sb.index_raw_bytes, sb.index_zstd_bytes);
    println!("  Retrieval bench:  samples={}  cold_avg={:.1}us  warm_rev_avg={:.1}us  index_mem={} B",
        sb.retrieval_samples, sb.cold_seek_avg_us, sb.warm_seek_avg_us, scroll_index.memory_bytes());
    println!("  Fidelity check:   exact_at_beat_start={}  needs_subbeat_move_index={}",
        exact_beat_rows, subbeat_needed_rows);
    let (sm_total, sm_exact, sm_us) = th::rec::scroll_index::verify_seek_move_fidelity(&exp_path)?;
    println!("  seek_move check:  total_evicted={}  exact_matches={} ({:.2}%)  avg_seek_move={:.1}us",
        sm_total, sm_exact, if sm_total > 0 { sm_exact as f64 * 100.0 / sm_total as f64 } else { 100.0 }, sm_us);

    let _ = std::fs::remove_file(&base_path);
    let _ = std::fs::remove_file(&exp_path);
    Ok(())
}

fn main() -> Result<()> {
    let mut zstd_level = DEFAULT_ZSTD_LEVEL;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--level" {
            if let Some(val) = it.next() {
                zstd_level = val.parse().unwrap_or(DEFAULT_ZSTD_LEVEL);
            }
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() {
        eprintln!("Usage: motion_bench [--level N] <recording.th5|export.html> [...]");
        std::process::exit(1);
    }
    for p in &paths {
        if let Err(e) = benchmark_one(p, zstd_level) {
            eprintln!("ERROR on {}: {:?}", p.display(), e);
        }
    }
    Ok(())
}
