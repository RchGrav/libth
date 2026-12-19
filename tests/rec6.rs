//! Recording format 6: terminal moves between layered keyframes, in chunks.

use std::fs;
use std::path::{Path, PathBuf};

use th::rec::chunk::{pack, Chunk};
use th::rec::recorder::{CellIn, Recorder};
use th::rec::file::Recording;
use th::rec::save::{recover, FileRecorder};
use th::rec::frame::Frame;
use th::rec::html::{Export, Theme};
use th::rec::play::{undo, Note};
use th::rec::{color_indexed, color_rgb, CHUNK_BEATS, SLICE_BEATS};
use th::BEAT_NS;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const TEXTS: [&str; 12] = ["a", "b", " ", "#", "é", "─", "⠋", "漢", "😀", "👨\u{200D}👩\u{200D}👧", "", "z"];

fn cell<'a>(r: &mut Rng) -> CellIn<'a> {
    CellIn {
        text: TEXTS[r.below(12) as usize].as_bytes(),
        fg: [0, color_indexed(1), color_indexed(200), color_rgb(10, 20, 30)][r.below(4) as usize],
        bg: [0, 0, 0, color_indexed(4)][r.below(4) as usize],
        attr: [0, 0, 1, 4 | 1 << 8][r.below(4) as usize],
        underline_color: 0,
        link: 0,
    }
}

/// Makes random changes to a recorder, one at a time.
struct Driver {
    r: Rng,
    rows: u16,
    cols: u16,
    beat: u64,
    origin: u64,
}

impl Driver {
    fn new(seed: u64) -> Driver {
        Driver { r: Rng(seed), rows: 24, cols: 80, beat: 0, origin: 1_000 }
    }

    fn step(&mut self, rec: &mut Recorder) {
        let r = &mut self.r;
        let (rows, cols) = (self.rows, self.cols);
        // Mostly busy, sometimes quiet for a while, once in a while for long.
        self.beat += match r.below(40) {
            0 => 16 * 60 * 5,
            1..=3 => 16 * 20,
            4..=20 => 1,
            _ => 0,
        };
        let now = self.origin + self.beat * BEAT_NS + r.below(BEAT_NS);
        match r.below(30) {
            0 => {
                let (top, bottom) = (r.below(4) as u16, rows - 1 - r.below(4) as u16);
                rec.scroll(now, top, bottom, if r.below(2) == 0 { 1 } else { -2 }).unwrap();
            }
            1 => rec.cursor(now, r.below(u64::from(rows)) as u16, r.below(u64::from(cols)) as u16).unwrap(),
            2 if r.below(6) == 0 => {
                (self.rows, self.cols) = (20 + r.below(10) as u16, 60 + r.below(40) as u16);
                rec.resize(now, self.rows, self.cols).unwrap();
            }
            3 if r.below(4) == 0 => rec.screen(now, r.below(2) == 0).unwrap(),
            4 => rec.cursor_flags(now, r.below(16) as u8).unwrap(),
            5 if r.below(4) == 0 => rec.extra(now, &r.next().to_le_bytes()).unwrap(),
            6 if r.below(4) == 0 => rec.bell(now).unwrap(),
            _ => {
                let n = 1 + r.below(30) as usize;
                let col = r.below(u64::from(cols) - n as u64 + 1) as u16;
                let run = cell(r);
                let cells: Vec<CellIn> = (0..n).map(|_| if r.below(3) == 0 { cell(r) } else { run }).collect();
                rec.write(now, r.below(u64::from(rows)) as u16, col, &cells).unwrap();
            }
        }
    }
}

fn shoot(shots: &mut Vec<(u64, Frame)>, beat: u64, f: &Frame) {
    if shots.last().is_some_and(|s| s.0 == beat) {
        shots.pop();
    }
    shots.push((beat, f.clone()));
}

/// Drives a recorder with random changes; gives the chunk records and the
/// screen after the last change of each beat that had one.
fn session(seed: u64, minutes: u64) -> (Vec<Vec<u8>>, Vec<(u64, Frame)>) {
    let mut d = Driver::new(seed);
    let mut rec = Recorder::new(24, 80, 1_000);
    let mut shots = Vec::new();
    while d.beat < minutes * 60 * 16 {
        d.step(&mut rec);
        shoot(&mut shots, d.beat, rec.frame());
    }
    rec.finish().unwrap();
    (rec.take_chunks(), shots)
}

fn parse_all(records: &[Vec<u8>]) -> Vec<Chunk> {
    records
        .iter()
        .map(|r| {
            let (c, used) = Chunk::parse(r).unwrap();
            assert_eq!(used, r.len());
            c
        })
        .collect()
}

/// The chunk a chunk leans on, if it leans on one.
fn base<'a>(chunks: &'a [Chunk], c: &Chunk) -> Option<&'a Chunk> {
    c.base().map(|(ns, _)| chunks.iter().find(|b| b.start_ns == ns).expect("the chunk leaned on is kept"))
}

#[test]
fn a_seek_to_any_recorded_beat_gives_the_screen_of_that_beat() {
    for seed in 1..=6 {
        let (records, shots) = session(seed, 30);
        let chunks = parse_all(&records);
        assert!(chunks.len() > 1);
        let mut checked = 0;
        for (beat, want) in &shots {
            let start = 1_000 + beat / CHUNK_BEATS * CHUNK_BEATS * BEAT_NS;
            // A step that changed nothing opens no chunk.
            let Some(c) = chunks.iter().find(|c| c.start_ns == start) else { continue };
            // The recorder numbers characters anew in each chunk, so the
            // snapshot holds this chunk's numbers only if it is the last
            // of the chunk or nothing renumbered since; compare the frame
            // the chunk gives with the snapshot taken in that chunk.
            let got = c.seek((beat % CHUNK_BEATS) as u32, base(&chunks, c), None).unwrap();
            if &got != want {
                let mut what = Vec::new();
                if (got.rows, got.cols) != (want.rows, want.cols) { what.push("size".to_string()); }
                if got.cursor != want.cursor { what.push(format!("cursor {:?} {:?}", got.cursor, want.cursor)); }
                if got.cursor_flags != want.cursor_flags { what.push("flags".into()); }
                if got.active != want.active { what.push("active".into()); }
                if got.extra != want.extra { what.push("extra".into()); }
                for s in 0..2 { for l in 0..6 { if got.screens[s].layers[l] != want.screens[s].layers[l] {
                    let i = (0..got.cells()).find(|&i| got.screens[s].layers[l].get(i) != want.screens[s].layers[l].get(i)).unwrap();
                    what.push(format!("screen {s} layer {l} at {i}: {} {}", got.screens[s].layers[l].get(i), want.screens[s].layers[l].get(i))); } } }
                panic!("seed {seed} beat {beat}: {what:?}");
            }
            checked += 1;
        }
        assert!(checked > 100);
    }
}

#[test]
fn notes_made_while_playing_undo_a_slice_exactly() {
    let (records, _) = session(9, 12);
    let chunks = parse_all(&records);
    for c in &chunks {
        for slice in 0..c.slices() {
            let mut notes: Vec<Note> = Vec::new();
            let mut f = c.seek(slice as u32 * SLICE_BEATS + SLICE_BEATS - 1, base(&chunks, c), Some(&mut notes)).unwrap();
            // Back to the middle of the slice first: the cursor too must
            // be where it was then.
            let mut early: Vec<Note> = Vec::new();
            let middle = c.seek(slice as u32 * SLICE_BEATS + 100, base(&chunks, c), Some(&mut early)).unwrap();
            undo(&mut f, &mut notes, early.len());
            assert_eq!(f, middle);
            undo(&mut f, &mut notes, 0);
            assert_eq!(f, c.slice_start(slice, base(&chunks, c)).unwrap());
        }
    }
}

#[test]
fn every_change_inside_one_beat_is_kept_in_order() {
    let mut rec = Recorder::new(4, 20, 0);
    let spin = ["\\", "-", "/"];
    for (i, s) in spin.iter().enumerate() {
        let c = CellIn { text: s.as_bytes(), ..CellIn::default() };
        assert!(rec.write(5 * BEAT_NS + i as u64 * 1_000_000, 1, 3, &[c]).unwrap());
    }
    rec.finish().unwrap();
    let (c, _) = Chunk::parse(&rec.take_chunks()[0]).unwrap();
    let mut notes = Vec::new();
    let mut f = c.seek(5, None, Some(&mut notes)).unwrap();
    for expected in spin.iter().rev() {
        let id = f.screens[0].cell(f.index(1,3))[0];
        assert_eq!(c.glyphs().text(id), Some(expected.as_bytes()));
        let keep = notes.iter().rposition(|note| matches!(note, Note::Cell { .. })).unwrap();
        undo(&mut f, &mut notes, keep);
    }
    assert!(!notes.iter().any(|n| matches!(n, Note::Cell { .. })));
    undo(&mut f, &mut notes, 0);
    assert_eq!(f, Frame::new(4,20));
    assert_eq!(c.seek(4, None, None).unwrap(), Frame::new(4, 20));
}

#[test]
fn nothing_is_written_while_nothing_changes() {
    let mut rec = Recorder::new(24, 80, 0);
    let hello: Vec<CellIn> = "hello".bytes().map(|_| CellIn { text: b"h", ..CellIn::default() }).collect();
    assert!(rec.write(0, 0, 0, &hello).unwrap());
    // A program draws the same thing again for a day.
    for second in 1..86_400u64 {
        assert!(!rec.write(second * 1_000_000_000, 0, 0, &hello).unwrap());
        rec.cursor(second * 1_000_000_000, 0, 5).unwrap();
    }
    rec.finish().unwrap();
    let records = rec.take_chunks();
    assert_eq!(records.len(), 1);
    let packed = pack(&records[0], 3).unwrap();
    assert!(packed.len() < 200, "{}", packed.len());
}

#[test]
fn a_terminal_that_changes_little_does_not_pay_for_a_screen_in_every_chunk() {
    let mut rec = Recorder::new(50, 195, 0);
    // A full screen of text, then a clock in the corner that ticks once a
    // minute for eight hours.
    let line: Vec<CellIn> = (0..195).map(|i| CellIn { text: &b"the quick brown fox "[i % 20..i % 20 + 1], fg: color_indexed((i % 7) as u8), ..CellIn::default() }).collect();
    for row in 0..50 {
        rec.write(0, row, 0, &line).unwrap();
    }
    let mut shots = Vec::new();
    for minute in 1..480u64 {
        let text = format!("{:02}:{:02}", minute / 60, minute % 60);
        let cells: Vec<CellIn> = text.as_bytes().chunks(1).map(|c| CellIn { text: c, ..CellIn::default() }).collect();
        rec.write(minute * 60_000_000_000, 49, 190, &cells).unwrap();
        shots.push((minute * 60 * 16, rec.frame().clone()));
    }
    rec.finish().unwrap();
    let records: Vec<Vec<u8>> = rec.take_chunks().iter().map(|r| pack(r, 19).unwrap()).collect();
    let chunks = parse_all(&records);
    assert_eq!(chunks.len(), 120);
    let full: usize = chunks.iter().map(|c| c.map().count_ones() as usize).sum();
    // The empty screen as the recording opens, and the screen of text at
    // the next checkpoint, four minutes in. Every later keyframe is a
    // difference from that one.
    assert_eq!(full, 2, "full keyframes in eight hours");
    assert_eq!(chunks[1].base(), None);
    assert!(chunks[2..].iter().all(|c| c.base() == Some((CHUNK_BEATS * BEAT_NS, 0))));
    assert!(chunks.iter().all(|c| c.slices() == 1));
    let total: usize = records.iter().map(Vec::len).sum();
    assert!(total < 40_000, "{total}");
    for (beat, want) in shots {
        let c = &chunks[(beat / CHUNK_BEATS) as usize];
        assert_eq!(c.seek((beat % CHUNK_BEATS) as u32, base(&chunks, c), None).unwrap(), want);
    }
    println!("eight hours, a clock ticking each minute: {} chunks, {} bytes in all, {} in the first", records.len(), total, records[0].len());
}

#[test]
fn damaged_records_are_refused_not_trusted() {
    let (records, _) = session(3, 6);
    let mut r = Rng(77);
    for rec in &records {
        for _ in 0..300 {
            let mut bad = rec.clone();
            let i = r.below(bad.len() as u64) as usize;
            bad[i] ^= 1 << r.below(8);
            if let Ok((c, _)) = Chunk::parse(&bad) {
                for s in 0..c.slices() {
                    let _ = c.seek(s as u32 * SLICE_BEATS + 100, None, None);
                }
            }
            bad.truncate(i);
            assert!(Chunk::parse(&bad).is_err());
        }
    }
}

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("th-rec6-{}-{name}", std::process::id()))
}

fn tail_of(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.tail", p.display()))
}

fn closing_of(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.closing", p.display()))
}

#[test]
fn a_file_plays_back_while_it_grows_after_it_ends_and_after_a_crash() {
    let path = temp("whole.th6");
    let mut fr = FileRecorder::create(&path, 24, 80, 1_000, 3).unwrap();
    let mut d = Driver::new(21);
    let mut shots = Vec::new();
    let mut crash: Option<(PathBuf, PathBuf, usize, u64, Frame)> = None;
    while d.beat < 25 * 60 * 16 {
        d.step(fr.recorder());
        fr.flush().unwrap();
        let frame = fr.recorder().frame().clone();
        shoot(&mut shots, d.beat, &frame);
        if crash.is_none() && d.beat > 9 * 60 * 16 && tail_of(&path).exists() {
            // A reader that opens the growing file sees up to this moment.
            let mut live = Recording::open(&path).unwrap();
            assert_eq!(live.seek(1_000 + d.beat * BEAT_NS, None).unwrap(), frame);
            // The files as a crash at this moment would leave them, twice.
            let (a, b) = (temp("crash.th6"), temp("torn.th6"));
            for p in [&a, &b] {
                fs::copy(&path, p).unwrap();
                fs::copy(tail_of(&path), tail_of(p)).unwrap();
                // The chunk before may still be with the compressor.
                let _ = fs::copy(closing_of(&path), closing_of(p));
            }
            // Later changes may land in this same beat: keep the screen as it is now.
            crash = Some((a, b, shots.len() - 1, d.beat, frame.clone()));
        }
    }
    let end = 1_000 + (d.beat + 40) * BEAT_NS;
    fr.finish(end).unwrap();
    assert!(!tail_of(&path).exists() && !closing_of(&path).exists());
    let mut rec = Recording::open(&path).unwrap();
    assert_eq!(rec.end_ns().unwrap(), end);
    assert!(rec.chunks().len() > 2);
    assert_eq!(rec.full_chunks().first(), rec.chunks().first().map(|e| &e.start_ns));
    for (beat, want) in &shots {
        assert_eq!(&rec.seek(1_000 + beat * BEAT_NS, None).unwrap(), want, "beat {beat}");
    }
    // Before the first change and long after the last.
    rec.seek(0, None).unwrap();
    assert_eq!(&rec.seek(u64::MAX / 2, None).unwrap(), &shots.last().unwrap().1);

    let (whole, torn, n, at, then) = crash.expect("the session passed nine minutes");
    assert!(recover(&whole, 3).unwrap());
    assert!(!recover(&whole, 3).unwrap());
    let mut rec = Recording::open(&whole).unwrap();
    for (beat, want) in &shots[..n] {
        assert_eq!(&rec.seek(1_000 + beat * BEAT_NS, None).unwrap(), want, "after a crash, beat {beat}");
    }
    assert_eq!(rec.seek(1_000 + at * BEAT_NS, None).unwrap(), then, "the moment of the crash");
    // The same crash with the last bytes of the tail never written.
    let bytes = fs::read(tail_of(&torn)).unwrap();
    fs::write(tail_of(&torn), &bytes[..bytes.len() - 3]).unwrap();
    assert!(recover(&torn, 3).unwrap());
    let mut rec = Recording::open(&torn).unwrap();
    for (beat, want) in &shots[..n] {
        assert_eq!(&rec.seek(1_000 + beat * BEAT_NS, None).unwrap(), want, "torn, beat {beat}");
    }
    // A crash while a closed chunk was still with the compressor: the
    // file holds the chunks before it, and the chunk lies beside the file.
    let bytes = fs::read(&path).unwrap();
    let entries = Recording::open(&path).unwrap().chunks().to_vec();
    let (cut, k) = (temp("closing.th6"), entries.len() - 2);
    fs::write(&cut, &bytes[..entries[k].offset as usize]).unwrap();
    let standalone = Recording::open(&path).unwrap().record(entries[k].start_ns).unwrap();
    let (c, _) = Chunk::parse(&standalone).unwrap();
    fs::write(closing_of(&cut), c.record().unwrap()).unwrap();
    assert!(recover(&cut, 3).unwrap());
    assert!(!closing_of(&cut).exists());
    let mut rec = Recording::open(&cut).unwrap();
    assert_eq!(rec.chunks().len(), k + 1);
    let stop = entries[k + 1].start_ns;
    for (beat, want) in shots.iter().filter(|s| 1_000 + s.0 * BEAT_NS < stop) {
        assert_eq!(&rec.seek(1_000 + beat * BEAT_NS, None).unwrap(), want, "closing, beat {beat}");
    }
    // The end is the last beat in which something changed.
    let last = shots.iter().rfind(|s| 1_000 + s.0 * BEAT_NS < stop).unwrap().0;
    let grid = |ns: u64| (ns - 1_000) / BEAT_NS;
    assert_eq!(grid(rec.end_ns().unwrap()), grid(1_000 + last * BEAT_NS) + 1);
    for p in [path, whole, torn, cut] {
        let _ = fs::remove_file(p);
    }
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
            layer.iter().for_each(&mut add);
        }
    }
    h
}

#[test]
fn the_page_reader_shows_what_the_rust_reader_shows() {
    if std::process::Command::new("node").arg("--version").output().is_err() {
        println!("skipped: this check needs node");
        return;
    }
    let path = temp("page.th6");
    let mut fr = FileRecorder::create(&path, 24, 80, 1_000, 19).unwrap();
    let mut d = Driver::new(33);
    let mut shots = Vec::new();
    while d.beat < 13 * 60 * 16 {
        d.step(fr.recorder());
        fr.flush().unwrap();
        let frame = fr.recorder().frame().clone();
        shoot(&mut shots, d.beat, &frame);
    }
    fr.finish(1_000 + (d.beat + 1) * BEAT_NS).unwrap();
    // The program runs again, 100 seconds later, off the first part's
    // grid, and records into the same file.
    let later = 1_000 + (d.beat + 1) * BEAT_NS + 100_000_000_123;
    let mut fr = FileRecorder::append(&path, 24, 80, later, 19).unwrap();
    let mut d = Driver::new(34);
    d.origin = later;
    let mut second: Vec<(u64, Frame)> = Vec::new();
    while d.beat < 6 * 60 * 16 {
        d.step(fr.recorder());
        fr.flush().unwrap();
        let frame = fr.recorder().frame().clone();
        shoot(&mut second, d.beat, &frame);
    }
    fr.finish(later + (d.beat + 1) * BEAT_NS).unwrap();
    let mut both = Recording::open(&path).unwrap();
    for (beat, want) in &second {
        assert_eq!(&both.seek(later + beat * BEAT_NS, None).unwrap(), want, "second part, beat {beat}");
    }
    // Between the parts the screen is the first part's last.
    assert_eq!(both.seek(later - 50_000_000_000, None).unwrap(), shots.last().unwrap().1);
    let mut page = Vec::new();
    let what = Export { title: "a <test>", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&what, &mut page).unwrap();
    let (html, want) = (temp("page.html"), temp("page.want"));
    fs::write(&html, &page).unwrap();
    // A time in the middle of each beat, the number of its screen, and 0:
    // the whole beat, as a paused player shows it.
    let mut lines: String = shots.iter().map(|(beat, f)| format!("{} {} 0\n", (*beat as f64 + 0.5) / 16.0, number_of(f))).collect();
    for (beat, f) in &second {
        lines += &format!("{} {} 0\n", ((later - 1_000) as f64 + (*beat as f64 + 0.5) * BEAT_NS as f64) / 1e9, number_of(f));
    }
    // 37% into some beats, and 1: the part of the beat's moves a playing
    // player shows, which the Rust reader gives as well.
    let mut rec = Recording::open(&path).unwrap();
    let starts = [(1_000, shots.iter().map(|s| s.0).collect::<Vec<_>>()), (later, second.iter().map(|s| s.0).collect())];
    for (origin, beats) in starts {
        for beat in beats.iter().step_by(5) {
            let at = origin + beat * BEAT_NS + 23_193_750;
            lines += &format!("{} {} 1\n", (at - 1_000) as f64 / 1e9, number_of(&rec.seek_spread(at, None).unwrap()));
        }
    }
    fs::write(&want, lines).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = std::process::Command::new("node").arg(root.join("web/check.js")).arg(&html).arg(&want).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    for p in [path, html, want] {
        let _ = fs::remove_file(p);
    }
}

#[test]
fn html_export_crt_checkbox_and_font_sizes() {
    let path = temp("crt.th6");
    let mut fr = FileRecorder::create(&path, 24, 80, 1_000, 1).unwrap();
    fr.recorder().write(1_000, 0, 0, &[CellIn { text: b"hi", ..Default::default() }]).unwrap();
    fr.finish(1_000 + BEAT_NS).unwrap();

    let mut off_page = Vec::new();
    let off = Export { title: "plain", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&off, &mut off_page).unwrap();
    let off_html = String::from_utf8(off_page).unwrap();
    assert!(off_html.contains("<input type=\"checkbox\" disabled> CRT"));
    assert!(!off_html.contains("<input type=\"checkbox\" checked disabled> CRT"));

    let mut on_page = Vec::new();
    let on = Export { title: "crt", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: true, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html(&on, &mut on_page).unwrap();
    let on_html = String::from_utf8(on_page).unwrap();
    assert!(on_html.contains("<input type=\"checkbox\" checked disabled> CRT"));

    for opt in [
        "<option value=\"fit\">Fit</option>",
        "<option value=\"14\" selected>14</option>",
        "<option value=\"32\">32</option>",
        "<option value=\"36\">36</option>",
        "<option value=\"40\">40</option>",
        "<option value=\"48\">48</option>",
        "<option value=\"56\">56</option>",
        "<option value=\"64\">64</option>",
        "<option value=\"72\">72</option>",
        "<option value=\"96\">96</option>",
    ] {
        assert!(on_html.contains(opt), "missing font size option: {opt}");
    }
    let _ = fs::remove_file(path);
}
