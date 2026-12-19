//! `th demo`: generates a showcase Format 6 multi-region recording featuring
//! a fixed header, side-by-side independently scrolling panes, reverse scroll
//! recovery, and an AI CLI harness fixed footer, outputting `.th6`, `.html`,
//! or a standalone runnable executable binary.

use std::path::PathBuf;

use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::rec::{color_indexed, color_rgb};
use th::BEAT_NS;

use crate::export;

const USAGE: &str = "usage: th demo [-o OUTPUT] [--profile CRT_PROFILE] [--aspect MODE] [--no-filter]

Generates a multi-region Format 6 showcase recording (.th6, .html, or standalone binary).
  -o, --output PATH   Destination (.th6, .html, or executable path; default: th-demo.th6)
  --profile NAME      CRT profile when exporting .html (default: ibm-3278)
  --aspect MODE       Aspect ratio when exporting .html: 4:3 (default) or fit-browser
  --no-filter         Omit embedded log filter when exporting .html or binary";

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut out = PathBuf::from("th-demo.th6");
    let mut profile = "classic".to_string();
    let mut aspect = "4:3".to_string();
    let mut filter = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(0); }
            "-o" | "--output" => { i += 1; out = PathBuf::from(args.get(i).ok_or(USAGE)?); }
            "--profile" => { i += 1; profile = args.get(i).ok_or(USAGE)?.clone(); }
            "--aspect" => { i += 1; aspect = args.get(i).ok_or(USAGE)?.clone(); }
            "--no-filter" => filter = false,
            "--filter" => filter = true,
            s if !s.starts_with('-') => out = PathBuf::from(s),
            s => return Err(format!("unknown flag '{s}'\n\n{USAGE}")),
        }
        i += 1;
    }

    let ext = out.extension().and_then(|s| s.to_str()).unwrap_or("");
    let th6_path = if ext.eq_ignore_ascii_case("th6") {
        out.clone()
    } else {
        std::env::temp_dir().join(format!("th_demo_{}.th6", std::process::id()))
    };

    generate_demo_th6(&th6_path)?;

    if ext.eq_ignore_ascii_case("th6") {
        println!("Generated Format 6 multi-region demo recording at {}", th6_path.display());
        return Ok(0);
    }

    let mut exp_args = vec![
        th6_path.to_string_lossy().into_owned(),
        "-o".into(),
        out.to_string_lossy().into_owned(),
        "--profile".into(),
        profile,
        "--aspect".into(),
        aspect,
    ];
    if !filter {
        exp_args.push("--no-filter".into());
    }
    let res = export::run(&exp_args);
    let _ = std::fs::remove_file(&th6_path);
    if res.is_ok() {
        println!("Exported Format 6 demo to {}", out.display());
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn put_str(fr: &mut FileRecorder, t: u64, row: u16, col: u16, width: usize, s: &str, fg: u32, bg: u32, bold: bool) {
    let mut chars: Vec<char> = s.chars().take(width).collect();
    while chars.len() < width {
        chars.push(' ');
    }
    let mut bufs = vec![[0u8; 4]; chars.len()];
    let mut lens = vec![0usize; chars.len()];
    for (idx, &ch) in chars.iter().enumerate() {
        lens[idx] = ch.encode_utf8(&mut bufs[idx]).len();
    }
    let cells: Vec<CellIn<'_>> = bufs
        .iter()
        .zip(&lens)
        .map(|(b, &l)| CellIn {
            text: &b[..l],
            fg,
            bg,
            attr: (1 << 12) | u32::from(bold),
            ..Default::default()
        })
        .collect();
    fr.recorder().write(t, row, col, &cells).unwrap();
}

pub fn generate_demo_th6(path: &std::path::Path) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    let origin = 1_000_000_000u64;
    let (rows, cols) = (20u16, 80u16);
    let mut fr = FileRecorder::create(path, rows, cols, origin, 6).map_err(|e| format!("{e:?}"))?;
    // Enable mouse-reporting metadata so left and right panes preserve independent spatial wheel histories!
    fr.recorder().extra(origin, b"\0BM6T\x02Format 6 Multi-Pane Demo").map_err(|e| format!("{e:?}"))?;

    let hdr_bg = color_rgb(28, 36, 52);
    let ftr_bg = color_rgb(24, 30, 38);
    let mut left_buf: Vec<String> = (0..16).map(|i| format!("build[{i:03}]: compiling module_{i:02}.rs")).collect();
    let mut right_buf: Vec<String> = (0..16).map(|i| format!("agent[{i:03}]: verifying invariant #{i:02}")).collect();
    let mut l_head = 0usize;
    let mut r_head = 0usize;

    for step in 0..48usize {
        let t = origin + (step as u64) * 2 * BEAT_NS;
        fr.recorder().begin_change();
        put_str(&mut fr, t, 0, 0, 80, " BACKMUX FORMAT 6  |  Left: Cargo Build  |  Right: Agent Harness ", color_indexed(231), hdr_bg, true);
        for r in 1..18u16 {
            let li = l_head + (r as usize - 1);
            let ri = r_head + (r as usize - 1);
            while li >= left_buf.len() {
                let n = left_buf.len();
                let tag = if n.is_multiple_of(7) { "warning: retry workercheck" } else { "ok" };
                left_buf.push(format!("build[{n:03}]: crate_{n:02} -> {tag}"));
            }
            while ri >= right_buf.len() {
                let n = right_buf.len();
                let tag = if n == 29 { "error #29: checksum mismatch" } else { "trace clean" };
                right_buf.push(format!("agent[{n:03}]: step {n:02} ({tag})"));
            }
            put_str(&mut fr, t, r, 0, 39, &left_buf[li], color_indexed(114), 0, false);
            put_str(&mut fr, t, r, 39, 2, "│ ", color_indexed(240), 0, false);
            put_str(&mut fr, t, r, 41, 39, &right_buf[ri], color_indexed(117), 0, false);
        }
        put_str(&mut fr, t, 18, 0, 80, "────────────────────────────────────────────────────────────────────────────────", color_indexed(240), ftr_bg, false);
        let prompt = format!(" > harness step {step:02}/48 — scroll wheel either pane or press f to filter");
        put_str(&mut fr, t, 19, 0, 80, &prompt, color_indexed(222), ftr_bg, true);
        fr.recorder().cursor(t, 19, (prompt.len().min(79)) as u16).unwrap();
        fr.recorder().end_change();

        // Scroll forward, reverse scroll backward mid-way, then resume forward!
        if (24..32).contains(&step) {
            l_head = l_head.saturating_sub(1);
            r_head = r_head.saturating_sub(2);
        } else {
            l_head += 1;
            if step.is_multiple_of(2) { r_head += 2; }
        }
    }
    fr.finish(origin + 98 * BEAT_NS).map_err(|e| format!("{e:?}"))?;
    Ok(())
}
