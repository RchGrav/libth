//! One change (A20): moves a host reports between `begin_change` and
//! `end_change` are shown at once by every player, where the other moves
//! of a beat are shown one after another across the beat.

use std::fs;

use th::rec::chunk::Chunk;
use th::rec::file::Recording;
use th::rec::frame::Frame;
use th::rec::html::{Export, Theme};
use th::rec::recorder::{CellIn, Recorder};
use th::rec::save::FileRecorder;
use th::BEAT_NS;

const MS: u64 = 1_000_000;
/// The recording's first moment, as web/check.js counts seconds from it.
const ORIGIN: u64 = 1_000;

fn text(s: &'static str) -> Vec<CellIn<'static>> {
    s.as_bytes().chunks(1).map(|c| CellIn { text: c, ..CellIn::default() }).collect()
}

/// Row `row` of the screen, its blank cells as spaces.
fn row(f: &Frame, c: &Chunk, row: u16) -> String {
    (0..f.cols).map(|col| c.glyphs().text(f.screens[0].cell(f.index(row, col))[0]).map_or(' ', |t| t.first().map_or(' ', |&b| b as char))).collect()
}

/// In beat 5: "a" on row 0, then rows 1 to 3 as one change, then "b".
/// In beats 7 and 8: one change that goes on from one beat to the next.
fn record(rec: &mut Recorder) {
    let at = |beat: u64, ms: u64| ORIGIN + beat * BEAT_NS + ms * MS;
    rec.write(at(5, 1), 0, 0, &text("a")).unwrap();
    rec.begin_change();
    for r in 1..4 {
        rec.write(at(5, 2), r, 0, &text("frame two")).unwrap();
    }
    rec.end_change();
    rec.write(at(5, 3), 0, 1, &text("b")).unwrap();
    rec.begin_change();
    rec.write(at(7, 1), 1, 0, &text("frame six")).unwrap();
    rec.write(at(8, 1), 2, 0, &text("frame six")).unwrap();
    rec.end_change();
}

#[test]
fn a_change_is_shown_at_once_between_the_moves_around_it() {
    let mut rec = Recorder::new(4, 20, ORIGIN);
    record(&mut rec);
    rec.finish().unwrap();
    let (c, _) = Chunk::parse(&rec.take_chunks()[0]).unwrap();
    let mut seen = Vec::new();
    for i in 0..=1000 {
        let f = c.seek_part(5, f64::from(i) / 1000.0, None, None).unwrap();
        let rows: Vec<String> = (0..4).map(|r| row(&f, &c, r).trim_end().to_string()).collect();
        assert!(rows[1..].iter().all(|r| r == &rows[1]), "part {i}: the change is shown in part: {rows:?}");
        if seen.last() != Some(&rows) {
            seen.push(rows);
        }
    }
    let firsts: Vec<(&str, &str)> = seen.iter().map(|r| (r[0].as_str(), r[1].as_str())).collect();
    assert_eq!(firsts, [("", ""), ("a", ""), ("a", "frame two"), ("ab", "frame two")], "three moves in order");
    // A change that goes on into the next beat: the beat's part of it is
    // one change of that beat, the rest one change of the next. The only
    // change of a beat is shown as the beat ends.
    let rows = |beat: u32, part: f64| {
        let f = c.seek_part(beat, part, None, None).unwrap();
        (row(&f, &c, 1).trim_end().to_string(), row(&f, &c, 2).trim_end().to_string())
    };
    let two = || "frame two".to_string();
    let six = || "frame six".to_string();
    assert_eq!(rows(7, 0.99), (two(), two()));
    assert_eq!(rows(8, 0.01), (six(), two()));
    assert_eq!(rows(8, 1.0), (six(), six()));
}

#[test]
fn a_change_with_no_moves_writes_nothing() {
    let mut rec = Recorder::new(4, 20, ORIGIN);
    rec.begin_change();
    rec.write(ORIGIN + MS, 0, 0, &[CellIn::default()]).unwrap(); // the cell is empty already
    rec.end_change();
    rec.finish().unwrap();
    assert!(rec.take_chunks().is_empty());
}

/// The same number web/check.js makes from the screen its reader shows.
fn number_of(f: &Frame) -> u32 {
    let mut h = 0x811c_9dc5u32;
    let mut add = |w: u32| h = (h ^ w).wrapping_mul(0x0100_0193);
    for w in [f.rows.into(), f.cols.into(), f.active.into(), f.cursor.0.into(), f.cursor.1.into(), f.cursor_flags.into()] {
        add(w);
    }
    for s in &f.screens {
        for layer in &s.layers {
            layer.iter().for_each(|&w| add(w));
        }
    }
    h
}

#[test]
fn the_page_shows_a_change_at_once_as_the_rust_reader_does() {
    if std::process::Command::new("node").arg("--version").output().is_err() {
        println!("skipped: this check needs node");
        return;
    }
    let dir = std::env::temp_dir().join(format!("th-rec5-change-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (path, html, want) = (dir.join("change.th5"), dir.join("change.html"), dir.join("change.want"));
    let mut fr = FileRecorder::create(&path, 4, 20, ORIGIN, 19).unwrap();
    record(fr.recorder());
    fr.finish(ORIGIN + 10 * BEAT_NS).unwrap();
    let mut page = Vec::new();
    let what = Export { title: "one change", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&what, &mut page).unwrap();
    fs::write(&html, &page).unwrap();
    // Every 1/200 of beats 5, 7 and 8, as a playing player shows it.
    let mut rec = Recording::open(&path).unwrap();
    let mut lines = String::new();
    for beat in [5, 7, 8] {
        for i in 0..200 {
            let at = ORIGIN + beat * BEAT_NS + i * BEAT_NS / 200;
            lines += &format!("{} {} 1\n", (at - ORIGIN) as f64 / 1e9, number_of(&rec.seek_spread(at, None).unwrap()));
        }
    }
    fs::write(&want, lines).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = std::process::Command::new("node").arg(root.join("web/check.js")).arg(&html).arg(&want).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let _ = fs::remove_dir_all(dir);
}
