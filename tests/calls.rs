//! A writer's calls, logged on one machine and replayed on another (A22):
//! the archive is the one the calls make on a writer directly.

mod common;

use th::calls::{CallLog, Calls, Replay};
use th::gop::TRANSPORT_PTY;
use th::io::MemStorage;
use th::reader::Reader;
use th::style::{Color, Style};
use th::text::{Glyph, GlyphRef, ENDING_LAYOUT_BREAK, ENDING_RUN_EOF, NO_CURSOR, SOURCE_PTY};
use th::writer::{Writer, WriterConfig};
use th::Error;

const MS: u64 = 1_000_000;

fn glyphs(text: &str, style: Style) -> Vec<GlyphRef<'static>> {
    let owned: Vec<Glyph> = text.chars().map(|c| Glyph { text: c.to_string().into_bytes(), width: if c == '世' { 2 } else { 1 }, style }).collect();
    Box::leak(owned.into_boxed_slice()).iter().map(Glyph::as_ref).collect()
}

/// A run with lines in two styles and a link, a screen between them, and
/// every call a recorder makes. Gives the lines' ids.
fn session<C: Calls>(w: &mut C, t0: u64) -> Vec<u64> {
    w.begin_run(t0, TRANSPORT_PTY, b"xterm-256color").unwrap();
    w.begin_logical_span(t0).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    let link = w.register_hyperlink(b"id=1", b"https://example.org/").unwrap();
    let red = Style { fg: Color { kind: 2, value: 1 }, ..Style::default() };
    let linked = Style { hyperlink_id: link, ..Style::default() };
    let a = w.begin_line(t0 + MS, SOURCE_PTY).unwrap();
    w.edit_line(t0 + 2 * MS, a, 0, 0, &glyphs("hello ", Style::default()), theme, NO_CURSOR).unwrap();
    w.keep_line(a).unwrap();
    w.edit_line(t0 + 2 * MS, a, 6, 0, &glyphs("wor", red), theme, NO_CURSOR).unwrap();
    w.edit_line(t0 + 3 * MS, a, 9, 0, &glyphs("ld 世", linked), theme, 11).unwrap();
    let b = w.begin_line(t0 + 3 * MS, SOURCE_PTY).unwrap();
    w.edit_line(t0 + 4 * MS, b, 0, 0, &glyphs("12345", Style::default()), theme, NO_CURSOR).unwrap();
    w.edit_line(t0 + 5 * MS, b, 1, 3, &glyphs("x", red), theme, NO_CURSOR).unwrap();
    w.end_line(t0 + 6 * MS, a, ENDING_LAYOUT_BREAK).unwrap();
    w.commit().unwrap();
    w.end_span(t0 + 7 * MS).unwrap();
    let mut screen = common::spatial(20, 4);
    screen.set_cell(0, 1, 2, &common::glyph("Q")).unwrap();
    w.begin_spatial_span(t0 + 7 * MS, screen).unwrap();
    w.advance_time(t0 + 900 * MS).unwrap();
    w.publish_idle_time(t0 + 950 * MS).unwrap();
    w.commit().unwrap();
    w.end_span(t0 + 1_000 * MS).unwrap();
    w.begin_logical_span(t0 + 1_000 * MS).unwrap();
    let c = w.begin_line(t0 + 1_001 * MS, SOURCE_PTY).unwrap();
    w.edit_line(t0 + 1_002 * MS, c, 0, 0, &glyphs("bye", Style::default()), theme, NO_CURSOR).unwrap();
    w.end_line(t0 + 1_003 * MS, b, ENDING_RUN_EOF).unwrap();
    w.end_line(t0 + 1_003 * MS, c, ENDING_RUN_EOF).unwrap();
    w.end_span(t0 + 1_003 * MS).unwrap();
    w.end_run(t0 + 1_004 * MS, 1, 3).unwrap();
    w.commit().unwrap();
    vec![a, b, c]
}

fn logged(t0: u64) -> Vec<u8> {
    let mut log = CallLog::new(MemStorage::default());
    session(&mut log, t0);
    log.into_storage().bytes
}

fn text_of(r: &mut Reader<MemStorage>, line: u64) -> String {
    let v = r.line_version(line, None).unwrap();
    r.line_glyphs(&v, 0, usize::MAX).unwrap().iter().map(|g| String::from_utf8(g.text.clone()).unwrap()).collect()
}

#[test]
fn replayed_calls_make_the_archive_the_calls_make_directly() {
    let mut direct = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    let ids = session(&mut direct, 0);
    let mut replayed = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    let log = logged(0);
    assert_eq!(Replay::new().apply(&mut replayed, &log).unwrap(), log.len());
    assert_eq!(direct.storage().bytes, replayed.storage().bytes);
    let mut r = Reader::open(replayed.storage().clone()).unwrap();
    assert_eq!(text_of(&mut r, ids[0]), "hello world 世");
    assert_eq!(text_of(&mut r, ids[1]), "1x5");
    // Plain text costs about two bytes a glyph in the log.
    let plain: Vec<u8> = {
        let mut l = CallLog::new(MemStorage::default());
        let line = l.begin_line(0, SOURCE_PTY).unwrap();
        l.edit_line(0, line, 0, 0, &glyphs(&"a".repeat(1000), Style::default()), 1, NO_CURSOR).unwrap();
        l.into_storage().bytes
    };
    assert!(plain.len() < 2_100, "{} bytes for 1,000 glyphs", plain.len());
}

#[test]
fn a_replay_goes_on_in_an_archive_with_earlier_runs() {
    // The earlier run was recorded here; the next one there.
    let mut direct = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    session(&mut direct, 0);
    let earlier = direct.storage().clone();
    let ids = session(&mut direct, 5_000 * MS);
    let mut here = Writer::open(earlier, WriterConfig::default()).unwrap();
    let log = logged(5_000 * MS);
    // The log arrives in pieces cut anywhere: a frame cut short waits.
    let (mut replay, mut held, mut at) = (Replay::new(), Vec::new(), 0);
    for size in [1, 3, 4, 5, 17, 100, 2, 7_000].iter().cycle() {
        if at == log.len() {
            break;
        }
        let end = (at + size).min(log.len());
        held.extend_from_slice(&log[at..end]);
        at = end;
        let used = replay.apply(&mut here, &held).unwrap();
        held.drain(..used);
    }
    assert!(held.is_empty());
    assert_eq!(direct.storage().bytes, here.storage().bytes, "the log's ids map to the archive's");
    let mut r = Reader::open(here.storage().clone()).unwrap();
    assert_eq!(text_of(&mut r, ids[2]), "bye");
}

#[test]
fn a_damaged_log_is_refused() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    // An unknown call, and a line the log never began.
    let unknown = [1, 0, 0, 0, 99];
    assert_eq!(Replay::new().apply(&mut w, &unknown), Err(Error::Corrupt));
    let mut log = CallLog::new(MemStorage::default());
    log.begin_run(0, TRANSPORT_PTY, b"").unwrap();
    log.begin_logical_span(0).unwrap();
    log.keep_line(42).unwrap();
    assert_eq!(Replay::new().apply(&mut w, &log.into_storage().bytes), Err(Error::Corrupt));
}
