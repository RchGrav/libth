//! The lines a page plays (src/rec/page_lines.rs, web/lines.js): the page
//! lays an archive's lines out as the archive reader does, at each terminal
//! size it offers, and shows them only while the archive holds lines. It
//! plays them on the archive reader's beat schedule (src/played.rs).

use std::fs;

use th::cell::Cell;
use th::gop::TRANSPORT_PTY;
use th::io::MemStorage;
use th::reader::Reader;
use th::rec::file::Recording;
use th::rec::html::{Export, Theme};
use th::rec::save::FileRecorder;
use th::state::State;
use th::style::{Color, Style, COLOR_INDEXED, COLOR_RGB, FLAG_BOLD, FLAG_REVERSE};
use th::text::Glyph;
use th::writer::{Writer, WriterConfig};
use th::BEAT_NS;

const MS: u64 = 1_000_000;
const ORIGIN: u64 = 5 * MS;
const SIZES: [(u32, u32); 4] = [(80, 25), (100, 30), (120, 30), (132, 43)];

fn glyphs(text: &str, style: Style) -> Vec<Glyph> {
    let width = |c: char| match c {
        '世' | '界' => 2,
        '\u{301}' => 0,
        _ => 1,
    };
    text.chars().map(|c| Glyph { text: c.to_string().into_bytes(), width: width(c), style }).collect()
}

/// Replaces `removed` glyphs at `start` of `line` with `text`, the cursor
/// after it.
fn write(w: &mut Writer<MemStorage>, at: u64, (line, start, removed): (u64, u64, u64), text: &str, style: Style, theme: u32) {
    let g = glyphs(text, style);
    let refs: Vec<_> = g.iter().map(Glyph::as_ref).collect();
    let cursor = start + refs.len() as u64;
    w.edit_line(at, line, start, removed, &refs, theme, cursor).unwrap();
}

fn page_color(c: Color) -> u32 {
    match c.kind {
        COLOR_INDEXED => 1 + c.value,
        COLOR_RGB => 257 + c.value,
        _ => 0,
    }
}

/// The number web/check_lines.js makes of the page's screen, made here of
/// the archive reader's.
fn number_of(s: &State) -> u32 {
    let mut h = 0x811c_9dc5u32;
    let mut add = |w: u32| h = (h ^ w).wrapping_mul(0x0100_0193);
    let (cols, rows) = s.dims();
    let cursor = s.cursor(0).unwrap();
    let shown = u32::from(cursor.visible);
    for w in [rows, cols, shown, shown * cursor.row, shown * cursor.column] {
        add(w);
    }
    for row in 0..rows {
        for col in 0..cols {
            let c: Cell = s.cell(0, row, col).unwrap();
            let st = c.style;
            let attr = (st.flags & 255) | u32::from(st.underline) << 8;
            let (text, attr) = match c.role {
                1 => (c.text, attr | u32::from(c.width) << 12),
                2 => (Vec::new(), attr),
                _ => (Vec::new(), 0),
            };
            text.iter().for_each(|&b| add(b.into()));
            for w in [0xffff_ffff, page_color(st.fg), page_color(st.bg), attr, page_color(st.underline_color)] {
                add(w);
            }
        }
    }
    h
}

#[test]
fn the_page_lays_out_lines_as_the_archive_reader_does() {
    if std::process::Command::new("node").arg("--version").output().is_err() {
        println!("skipped: this check needs node");
        return;
    }
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(ORIGIN, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(ORIGIN).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    let red = Style { fg: Color::indexed(1), ..Style::default() };
    let marked = Style { flags: FLAG_BOLD | FLAG_REVERSE, bg: Color::rgb(10, 20, 30), underline: 1, ..Style::default() };
    let mut at = ORIGIN + 10 * MS;

    // Lines of many lengths, seven milliseconds apart: some wrap at 80
    // columns and not at 132, some at every size.
    for n in 0..70u64 {
        let line = w.begin_line(at, 1).unwrap();
        let text = format!("line {n}: {}", "abcdefghij".repeat((n % 17) as usize));
        write(&mut w, at, (line, 0, 0), &text, if n % 3 == 0 { red } else { Style::default() }, theme);
        if n % 5 == 0 {
            write(&mut w, at + MS, (line, 4, 0), " (marked)", marked, theme);
        }
        w.end_line(at + 2 * MS, line, 1).unwrap();
        at += 7 * MS;
    }
    // A wide character where it no longer fits on the row, and a
    // combining accent.
    let line = w.begin_line(at, 1).unwrap();
    write(&mut w, at, (line, 0, 0), &format!("{}世界 e\u{301}", "a".repeat(79)), Style::default(), theme);
    w.end_line(at, line, 1).unwrap();
    at += 40 * MS;
    // A progress line rewritten in place, several times a beat.
    let line = w.begin_line(at, 1).unwrap();
    for i in 0..=40u64 {
        let removed = if i == 0 { 0 } else { 9 };
        write(&mut w, at, (line, 0, removed), &format!("{:>3}% done", i * 100 / 40), Style::default(), theme);
        at += 3 * MS;
    }
    w.end_line(at, line, 1).unwrap();
    // A prompt left open, its cursor after it.
    let prompt = w.begin_line(at, 1).unwrap();
    write(&mut w, at, (prompt, 0, 0), "$ ", Style::default(), theme);

    // A full-screen program, from 20 ms into a beat to 40 ms into another:
    // the beats it starts and ends in are divided between the two.
    let screen_from = ORIGIN + (at - ORIGIN).div_ceil(BEAT_NS) * BEAT_NS + 20 * MS;
    let screen_to = screen_from + 20 * BEAT_NS + 20 * MS;
    w.end_span(screen_from).unwrap();
    w.begin_spatial_span(screen_from, State::new(100, 30).unwrap()).unwrap();
    w.advance_time(screen_to).unwrap();
    w.end_span(screen_to).unwrap();

    // Lines again: the prompt ended before the screen, and more lines.
    w.begin_logical_span(screen_to).unwrap();
    at = screen_to + 30 * MS;
    for n in 0..12u64 {
        let line = w.begin_line(at, 1).unwrap();
        write(&mut w, at, (line, 0, 0), &format!("after {n} {}", "xyz".repeat(n as usize * 5)), Style::default(), theme);
        w.end_line(at, line, 1).unwrap();
        at += 25 * MS;
    }
    let first_end = at + MS;
    w.end_span(first_end).unwrap();
    w.end_run(first_end, 1, 0).unwrap();

    // The program runs again, off the first run's beats: a spinner's steps
    // written in one read, each kept, and more lines.
    let second = first_end + 3 * BEAT_NS + 777;
    w.begin_run(second, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(second).unwrap();
    at = second + 10 * MS;
    let spinner = w.begin_line(at, 1).unwrap();
    for (i, step) in ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"].iter().enumerate() {
        if i > 0 {
            w.keep_line(spinner).unwrap();
        }
        write(&mut w, at, (spinner, 0, u64::from(i > 0)), step, red, theme);
    }
    w.end_line(at, spinner, 1).unwrap();
    for n in 0..5u64 {
        at += 40 * MS;
        let line = w.begin_line(at, 1).unwrap();
        write(&mut w, at, (line, 0, 0), &format!("again {n}"), Style::default(), theme);
        w.end_line(at, line, 1).unwrap();
    }
    let end = at + 100 * MS;
    w.end_span(end).unwrap();
    w.end_run(end, 1, 0).unwrap();
    w.commit().unwrap();

    // The screens, in format 5: none was recorded.
    let path = std::env::temp_dir().join(format!("th-page-lines-{}.th5", std::process::id()));
    let _ = fs::remove_file(&path);
    FileRecorder::create(&path, 30, 100, ORIGIN, 19).unwrap().finish(end).unwrap();

    let mut archive = Reader::open(w.storage().clone()).unwrap();
    let mut page = Vec::new();
    let what = Export { title: "lines", theme: &Theme::default(), range_ns: None, level: None, page: true, crt: false, cols: None, progress: None };
    Recording::open(&path).unwrap().export_html_with_lines(&what, &mut archive, &mut page).unwrap();
    let page_path = path.with_extension("html");
    fs::write(&page_path, &page).unwrap();

    // Each beat of each run, at each size, laid out by the archive reader:
    // at the beat's middle with the whole beat played, as the archive held
    // it at the beat's end; and 37% into the beat, with the part of the
    // beat played that a playing player shows. A run's beats count from
    // its start.
    let mut want = String::new();
    for (start, until) in [(ORIGIN, first_end), (second, end)] {
        let mut beat = start;
        while beat < until {
            let lines = |at: u64| u32::from(!(screen_from..screen_to).contains(&at));
            let seconds = |at: u64| (at - ORIGIN) as f64 / 1e9;
            let (middle, part) = (beat + BEAT_NS / 2, beat + 23_193_750);
            for (cols, rows) in SIZES {
                let s = archive.layout_viewport(0, 0, cols, rows, Some(beat + BEAT_NS - 1)).unwrap();
                want += &format!("{} {cols} {rows} {} 0 {}\n", seconds(middle), lines(middle), number_of(&s));
                let at = archive.beat_time(part).unwrap();
                let s = archive.layout_played(cols, rows, at, true).unwrap();
                want += &format!("{} {cols} {rows} {} 1 {}\n", seconds(part), lines(part), number_of(&s));
            }
            beat += BEAT_NS;
        }
    }
    let want_path = path.with_extension("want");
    fs::write(&want_path, want).unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = std::process::Command::new("node").arg(root.join("web/check_lines.js")).arg(&page_path).arg(&want_path).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    print!("{}", String::from_utf8_lossy(&out.stdout));
    for p in [path, page_path, want_path] {
        let _ = fs::remove_file(p);
    }
}
