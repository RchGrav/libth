use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use th::rec::file::Recording;
use th::rec::html::{Export, Theme};
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::BEAT_NS;

fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!("th-rec5-exp-{}-{}-{name}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

#[test]
fn html_export_widths_across_resize_and_clip() {
    let path = temp("resize.th5");
    let origin = 1_000_000u64;
    let resize_at = origin + 32 * BEAT_NS; // 2.0 s
    let later = origin + 5 * 60 * 1_000_000_000; // 5 min (second chunk)
    let mut fr = FileRecorder::create(&path, 24, 80, origin, 1).unwrap();
    fr.recorder().write(origin, 0, 0, &[CellIn { text: b"a", ..Default::default() }]).unwrap();
    fr.recorder().resize(resize_at, 30, 120).unwrap();
    fr.recorder().write(resize_at, 0, 0, &[CellIn { text: b"b", ..Default::default() }]).unwrap();
    fr.recorder().resize(later, 40, 100).unwrap();
    fr.recorder().write(later, 0, 0, &[CellIn { text: b"c", ..Default::default() }]).unwrap();
    fr.finish(later + BEAT_NS).unwrap();

    // Full export carries all three widths.
    let mut full = Vec::new();
    let what = Export { title: "resize", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&what, &mut full).unwrap();
    let full_html = String::from_utf8(full).unwrap();
    assert!(full_html.contains("\"widths\":[[0,80],[2,120],[300,100]]"), "unexpected head in full export");

    // Clip taken after the first resize starts at 120, not 80.
    let clip_from = origin + 48 * BEAT_NS; // 3.0 s
    let clip_to = origin + 80 * BEAT_NS; // 5.0 s
    let mut clip = Vec::new();
    let clip_what = Export {
        title: "clip",
        theme: &Theme::default(),
        range_ns: Some((clip_from, clip_to)),
        level: None,
        page: true,
        crt: false,
        cols: None,
        progress: None,
    };
    Recording::open(&path).unwrap().export_html(&clip_what, &mut clip).unwrap();
    let clip_html = String::from_utf8(clip).unwrap();
    assert!(clip_html.contains("\"widths\":[[3,120]]"), "post-resize clip should start at 120");

    // web/reader.js Recording.width(seconds) returns width across resizes and chunks without seeking.
    let html_path = temp("resize.html");
    fs::write(&html_path, &full_html).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
const fs = require('fs');
const path = require('path');
const fzstd = require(path.join(process.argv[1], 'web/fzstd.js'));
const thRecording = require(path.join(process.argv[1], 'web/reader.js'));
const html = fs.readFileSync(process.argv[2], 'utf8');
const blocks = new Map();
for (const m of html.matchAll(/data-th-chunk="(\d+)">([^<]+)</g)) {
    blocks.set(Number(m[1]), Buffer.from(m[2], 'base64'));
}
const Rec = thRecording(fzstd.decompress);
const rec = new Rec([...blocks.keys()].sort((a, b) => a - b), s => blocks.get(s));
const w0 = rec.width(0.5), w1 = rec.width(2.5), w2 = rec.width(300.5), w3 = rec.width(0.5);
if (w0 !== 80 || w1 !== 120 || w2 !== 100 || w3 !== 80) {
    console.error('bad widths:', w0, w1, w2, w3);
    process.exit(1);
}
if (rec.index !== -1 || rec.slice !== -1 || rec.f !== undefined) {
    console.error('width() mutated playback state');
    process.exit(1);
}
"#;
    let out = std::process::Command::new("node").arg("-e").arg(script).arg(root).arg(&html_path).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));

    let _ = fs::remove_file(path);
    let _ = fs::remove_file(html_path);
}

#[test]
fn html_export_chunkless_fallback_cols() {
    let path = temp("empty.th5");
    let origin = 10_000u64;
    let fr = FileRecorder::create(&path, 24, 90, origin, 1).unwrap();
    fr.finish(origin + 16 * BEAT_NS).unwrap();

    let mut with_cols = Vec::new();
    let what = Export { title: "shell", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: Some(90), progress: None };
    Recording::open(&path).unwrap().export_html(&what, &mut with_cols).unwrap();
    let html = String::from_utf8(with_cols).unwrap();
    assert!(html.contains("\"widths\":[[0,90]]"), "chunkless export should emit fallback cols");

    let mut no_cols = Vec::new();
    let what_none = Export { title: "shell", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&what_none, &mut no_cols).unwrap();
    let html_none = String::from_utf8(no_cols).unwrap();
    assert!(!html_none.contains("\"widths\""), "chunkless export without cols should omit widths");

    let _ = fs::remove_file(path);
}

#[test]
fn web_jog_control_math_and_sync() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = std::process::Command::new("node").arg(root.join("web/check_jog.js")).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
