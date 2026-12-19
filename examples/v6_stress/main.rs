//! Format 6 (`THK6`) Engineering Stress & Conformance Harness.
//!
//! Exercises and verifies Format 6 across all common terminal layout patterns:
//! - Fixed footer (AI CLI harness, plus multiline footer growth)
//! - Fixed header (live ticking counter) + fixed footer
//! - Left and right sidebars + center scrolling column
//! - Fixed-screen applications redrawing side-by-side and stacked panels
//! - Bidirectional scroll reversal (reverse scroll back, pause, come forward, continue)
//! - Wide CJK glyphs, dense redraws, and mid-session `OP_RESIZE`
//!
//! Modes:
//!   cargo run --release --example v6_stress
//!   cargo run --release --example v6_stress -- --output /tmp/stress.th6 --html /tmp/stress.html
//!   cargo run --release --example v6_stress -- --emit-ansi --delay-ms 30

mod grid;
mod phases;
mod verify;

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;

use grid::DriveMode;
use phases::run_all_phases;
use th::rec::file::Recording;
use th::rec::html::{Export, HtmlOptions, Theme};
use th::rec::save::FileRecorder;
use verify::verify_recording;

const USAGE: &str = "usage: v6_stress [--output FILE.th6] [--html PAGE.html] [--emit-ansi] [--no-sync] [--delay-ms N] [--strict]

Exercises Format 6 recording, synchronized changes, explicit row moves,
forward and reverse playback, fixed screens, and terminal scrollback.";

fn main() {
    if let Err(msg) = run() {
        eprintln!("v6_stress: {msg}");
        std::process::exit(1);
    }
}

fn run() -> std::result::Result<(), String> {
    let mut out_th6: Option<PathBuf> = None;
    let mut out_html: Option<PathBuf> = None;
    let mut emit_ansi = false;
    let mut sync_bracket = true;
    let mut delay_ms = 0u64;
    let mut strict = false;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--output" | "-o" => out_th6 = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--html" => out_html = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--emit-ansi" => emit_ansi = true,
            "--no-sync" => sync_bracket = false,
            "--delay-ms" => delay_ms = args.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?,
            "--strict" => strict = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument `{a}`\n{USAGE}")),
        }
    }

    if emit_ansi {
        let mut stdout = std::io::stdout().lock();
        run_all_phases(
            DriveMode::AtomicRedraw,
            None,
            Some((&mut stdout, delay_ms, sync_bracket)),
        )
        .map_err(|e| format!("emit-ansi failed: {e:?}"))?;
        return Ok(());
    }

    let tmp_dir = std::env::temp_dir();
    let pid = std::process::id();
    let explicit_path = tmp_dir.join(format!("v6_stress_explicit_{pid}.th6"));
    let atomic_path = out_th6
        .clone()
        .unwrap_or_else(|| tmp_dir.join(format!("v6_stress_atomic_{pid}.th6")));

    let mut any_failed = false;

    for (name, mode, path) in [
        (
            "ExplicitMoves (OP_SCROLL)",
            DriveMode::ExplicitMoves,
            &explicit_path,
        ),
        ("AtomicRedraw", DriveMode::AtomicRedraw, &atomic_path),
    ] {
        let mut fr = FileRecorder::create(path, 24, 80, 1_000_000_000, 12)
            .map_err(|e| format!("create {}: {e:?}", path.display()))?;
        let workload = run_all_phases(mode, Some(fr.recorder()), None)
            .map_err(|e| format!("run phases ({name}): {e:?}"))?;
        fr.finish(workload.end_ns)
            .map_err(|e| format!("finish {}: {e:?}", path.display()))?;

        let rep = verify_recording(path, &workload.expectations)
            .map_err(|e| format!("verify {}: {e:?}", path.display()))?;

        println!("========================================================================");
        println!("MODE: {name}");
        println!(
            "  File: {} bytes | Chunks: {} | Beats: {} | ScrollIndex refs: {}",
            rep.file_bytes,
            rep.chunks_count,
            rep.total_beats,
            rep.displacements.len()
        );
        println!(
            "  Frame Fidelity: forward_mismatches={} reverse_mismatches={} spread_tears={}",
            rep.forward_mismatches, rep.reverse_mismatches, rep.spread_tears
        );
        println!(
            "  Wheel history: checks={} mismatches={} isolation_mismatches={}",
            rep.wheel_checks,
            rep.wheel_mismatches.len(),
            rep.overlay_mismatches
        );
        for m in &rep.wheel_mismatches {
            println!("    [MISMATCH] {m}");
        }
        if !rep.all_clean()
            || rep.displacements != workload.displacements
            || workload.movements < 90
        {
            any_failed = true;
        }
    }

    if let Some(ref html_path) = out_html {
        let mut rec = Recording::open(&atomic_path)
            .map_err(|e| format!("open {}: {e:?}", atomic_path.display()))?;
        let what = Export {
            title: "libth Format 6 Layout & Scroll Stress Test",
            theme: &Theme::default(),
            range_ns: None,
            level: None,
            page: true,
            crt: false,
            cols: Some(80),
            progress: None,
        };
        let opts = HtmlOptions {
            agent_harness: true,
            mouse_reporting: true,
            ..HtmlOptions::default()
        };
        let mut f = BufWriter::new(
            File::create(html_path).map_err(|e| format!("create {}: {e}", html_path.display()))?,
        );
        rec.export_html_with_options(&what, &opts, &mut f)
            .map_err(|e| format!("export html: {e:?}"))?;
        println!("Exported standalone HTML player to {}", html_path.display());
    }

    let _ = std::fs::remove_file(&explicit_path);
    if out_th6.is_none() {
        let _ = std::fs::remove_file(&atomic_path);
    }

    if strict && any_failed {
        return Err("one or more Format 6 stress checks failed".into());
    }
    Ok(())
}
