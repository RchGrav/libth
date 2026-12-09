//! Runs the Agent Mode web player unit tests (`web/check_agent.js`) under Node,
//! including an end-to-end test against a real exported `.th5` HTML page with
//! full-screen scrolls across multiple slices and multiple scrolls inside one beat.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use th::rec::file::Recording;
use th::rec::html::{Export, Theme};
use th::rec::recorder::{CellIn, Recorder};
use th::rec::save::FileRecorder;
use th::BEAT_NS;

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("libth-agent-{}-{name}", std::process::id()))
}

fn write_row(rec: &mut Recorder, now: u64, row: u16, cols: u16, text: &str) {
    let mut cells = Vec::with_capacity(usize::from(cols));
    let chars: Vec<&str> = text.split("").filter(|s| !s.is_empty()).collect();
    for c in 0..usize::from(cols) {
        let s = if c < chars.len() { chars[c] } else { " " };
        cells.push(CellIn {
            text: s.as_bytes(),
            fg: 0,
            bg: 0,
            attr: 0,
            underline_color: 0,
            link: 0,
        });
    }
    rec.write(now, row, 0, &cells).unwrap();
}

fn draw_footer(rec: &mut Recorder, now: u64, cols: u16) {
    let rule = "─".repeat(usize::from(cols));
    write_row(rec, now, 16, cols, &rule);
    write_row(rec, now, 17, cols, "> ");
    write_row(rec, now, 18, cols, &rule);
    write_row(rec, now, 19, cols, "status");
}

#[test]
fn agent_player_js_checks_pass() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("agent_player_js_checks_pass: skipped (node not found)");
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("node")
        .arg(root.join("web/check_agent.js"))
        .output()
        .expect("run node web/check_agent.js");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Build a real 20x60 .th5 recording spanning 2 slices (>15 s) with
    // full-screen scrolls (top=0, bottom=19, k=1) and a 4-scroll single beat.
    let (rows, cols) = (20u16, 60u16);
    let origin = 1_000u64;
    let th5_path = temp("real.th5");
    let html_path = temp("real.html");
    let _ = fs::remove_file(&th5_path);
    let _ = fs::remove_file(&html_path);

    let mut fr = FileRecorder::create(&th5_path, rows, cols, origin, 19).unwrap();
    let mut next_row = 0usize;
    for r in 0..16u16 {
        write_row(fr.recorder(), origin, r, cols, &format!("row-{next_row}"));
        next_row += 1;
    }
    draw_footer(fr.recorder(), origin, cols);
    fr.flush().unwrap();

    let mut total_scrolls = 0usize;
    let mut do_scroll = |fr: &mut FileRecorder, beat: u64| {
        let now = origin + beat * BEAT_NS;
        fr.recorder().scroll(now, 0, rows - 1, 1).unwrap();
        write_row(fr.recorder(), now, 15, cols, &format!("row-{next_row}"));
        next_row += 1;
        draw_footer(fr.recorder(), now, cols);
        fr.flush().unwrap();
        total_scrolls += 1;
    };

    // 10 scrolls in slice 0 (beats 2..92).
    for i in 0..10u64 {
        do_scroll(&mut fr, 2 + i * 10);
    }
    // 4 scrolls inside a single beat (beat 120 = 7.5 s).
    let multi_beat = 120u64;
    for _ in 0..4 {
        do_scroll(&mut fr, multi_beat);
    }
    // 10 scrolls spanning the slice 0 -> slice 1 boundary (beat 240 = 15.0 s).
    for i in 0..10u64 {
        do_scroll(&mut fr, 234 + i * 2);
    }
    fr.finish(origin + 260 * BEAT_NS).unwrap();

    let mut page = Vec::new();
    let what = Export {
        title: "agent-real-test",
        theme: &Theme::default(),
        range_ns: None,
        level: None,
        page: true,
        progress: None,
    };
    Recording::open(&th5_path).unwrap().export_html(&what, &mut page).unwrap();
    fs::write(&html_path, &page).unwrap();

    let multi_sec = (multi_beat as f64) / 16.0;
    let out2 = Command::new("node")
        .arg(root.join("web/check_agent.js"))
        .arg("--real-test")
        .arg(&html_path)
        .arg(total_scrolls.to_string())
        .arg(format!("{multi_sec}"))
        .output()
        .expect("run node web/check_agent.js --real-test");
    let _ = fs::remove_file(&th5_path);
    let _ = fs::remove_file(&html_path);
    assert!(
        out2.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
}
