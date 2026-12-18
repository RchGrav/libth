//! The beat schedule a player plays lines on (src/played.rs, SPEC.md A19):
//! beats count from the start of the run, a beat's line versions are shown
//! across the beat in the order they were written, and a beat a switch
//! divides plays each side's changes across that side's part.

use th::gop::TRANSPORT_PTY;
use th::io::MemStorage;
use th::reader::Reader;
use th::state::State;
use th::style::Style;
use th::text::{Glyph, GlyphRef};
use th::writer::{Writer, WriterConfig};
use th::BEAT_NS;

const MS: u64 = 1_000_000;
/// The first run's start: off the beats that count from 0.
const ORIGIN: u64 = 1_000 * MS + 123;
const STEPS: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

fn beat(n: u64) -> u64 {
    ORIGIN + n * BEAT_NS
}

fn glyphs(text: &str) -> Vec<GlyphRef<'static>> {
    let owned: Vec<Glyph> = text.chars().map(|c| Glyph { text: c.to_string().into_bytes(), width: 1, style: Style::default() }).collect();
    let leaked: &'static [Glyph] = Box::leak(owned.into_boxed_slice());
    leaked.iter().map(Glyph::as_ref).collect()
}

/// The screen's rows that are not empty, top first.
fn rows(s: &State) -> Vec<String> {
    let (cols, rows) = s.dims();
    (0..rows)
        .map(|row| (0..cols).map(|col| String::from_utf8(s.cell(0, row, col).unwrap().text).unwrap()).collect::<String>().trim_end().to_string())
        .filter(|row| !row.is_empty())
        .collect()
}

/// Begins a line at `at` and writes `text`, in one read.
fn line(w: &mut Writer<MemStorage>, at: u64, text: &str, theme: u32) -> u64 {
    let id = w.begin_line(at, 1).unwrap();
    w.edit_line(at, id, 0, 0, &glyphs(text), theme, th::text::NO_CURSOR).unwrap();
    w.end_line(at, id, 1).unwrap();
    id
}

struct Archive {
    r: Reader<MemStorage>,
    spinner: u64,
    divided: u64,
    second_run: u64,
}

/// Run one from ORIGIN: a line in beat 0, a spinner's eight steps written
/// in one read in beat 1, two lines written in one read in beat 2, two
/// lines in beat 10, which a screen divides 20 ms in, until beat 20. Run
/// two starts 777 ns after a beat of run one, with a line.
fn archive() -> Archive {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(ORIGIN, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(ORIGIN).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    line(&mut w, beat(0) + 10 * MS, "ready", theme);

    let at = beat(1) + 5 * MS;
    let spinner = w.begin_line(at, 1).unwrap();
    for (i, step) in STEPS.iter().enumerate() {
        if i > 0 {
            w.keep_line(spinner).unwrap();
        }
        w.edit_line(at, spinner, 0, u64::from(i > 0), &glyphs(step), theme, th::text::NO_CURSOR).unwrap();
    }
    w.end_line(at, spinner, 1).unwrap();

    line(&mut w, beat(2) + 30 * MS, "one", theme);
    line(&mut w, beat(2) + 30 * MS, "two", theme);

    line(&mut w, beat(10) + 5 * MS, "early", theme);
    line(&mut w, beat(10) + 15 * MS, "late", theme);
    let divided = beat(10) + 20 * MS;
    w.end_span(divided).unwrap();
    w.begin_spatial_span(divided, State::new(80, 24).unwrap()).unwrap();
    w.advance_time(beat(20)).unwrap();
    w.end_span(beat(20)).unwrap();
    w.end_run(beat(20), 1, 0).unwrap();

    let second_run = beat(30) + 777;
    w.begin_run(second_run, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(second_run).unwrap();
    line(&mut w, second_run + 3 * BEAT_NS + MS, "again", theme);
    w.advance_time(second_run + 10 * BEAT_NS).unwrap();
    w.commit().unwrap();
    Archive { r: Reader::open(w.storage().clone()).unwrap(), spinner, divided, second_run }
}

#[test]
fn beats_count_from_the_start_of_the_run() {
    let a = archive();
    assert_eq!(a.r.beat_start(beat(1) + 5 * MS).unwrap(), beat(1));
    assert_eq!(a.r.beat_start(beat(1)).unwrap(), beat(1));
    assert_eq!(a.r.beat_start(beat(1) - 1).unwrap(), beat(0));
    // Between the runs, the first run's beats go on.
    assert_eq!(a.r.beat_start(a.second_run - 1).unwrap(), beat(30));
    assert_eq!(a.r.beat_start(a.second_run + 2 * BEAT_NS + 1).unwrap(), a.second_run + 2 * BEAT_NS);
    assert_eq!(a.r.beat_start(5).unwrap(), 0, "before the first run, from 0");
}

#[test]
fn a_beats_versions_are_shown_across_the_beat_in_order() {
    let mut a = archive();
    let mut versions = Vec::new();
    while let Ok(v) = a.r.line_version_number(a.spinner, versions.len() as u64) {
        versions.push(a.r.line_glyphs(&v, 0, usize::MAX).unwrap().iter().map(|g| String::from_utf8(g.text.clone()).unwrap()).collect::<String>());
    }
    assert_eq!(versions.last().map(String::as_str), Some("⠧"));
    let n = versions.len() as u64;
    assert!(n >= 8, "every step is a version: {versions:?}");
    for k in 0..n {
        // The middle of the k-th n-th of the beat: k versions are shown.
        let at = beat(1) + (2 * k + 1) * BEAT_NS / (2 * n);
        let shown = rows(&a.r.layout_played(20, 4, at, true).unwrap());
        let want: Vec<String> = if k == 0 { vec!["ready".into()] } else { vec!["ready".into(), versions[k as usize - 1].clone()] };
        assert_eq!(shown, want, "{k} of {n} versions");
    }
    // Paused: the whole beat.
    assert_eq!(rows(&a.r.layout_played(20, 4, beat(1) + MS, false).unwrap()), ["ready", "⠧"]);
    // As of the moment, the versions written at it are one.
    assert_eq!(rows(&a.r.layout_viewport(0, 0, 20, 4, Some(beat(1) + 5 * MS)).unwrap()), ["ready", "⠧"]);
    // The whole beat is the beat's last moment.
    for at in [beat(2) + MS, beat(10) + MS, beat(30) + 1] {
        let end = a.r.beat_start(at).unwrap() + BEAT_NS - 1;
        assert_eq!(a.r.layout_played(20, 4, at, false).unwrap(), a.r.layout_viewport(0, 0, 20, 4, Some(end)).unwrap());
    }
}

#[test]
fn lines_begun_in_one_read_are_shown_one_after_the_other() {
    let mut a = archive();
    let mut seen: Vec<Vec<String>> = Vec::new();
    for i in 0..64 {
        let shown = rows(&a.r.layout_played(20, 6, beat(2) + i * BEAT_NS / 64, true).unwrap());
        if seen.last() != Some(&shown) {
            seen.push(shown);
        }
    }
    let tail = |s: &Vec<String>| s.iter().skip(2).cloned().collect::<Vec<_>>().join("/");
    assert_eq!(seen.iter().map(tail).collect::<Vec<_>>(), ["", "o", "on", "one", "one/t", "one/tw"], "{seen:?}");
    assert_eq!(rows(&a.r.layout_played(20, 6, beat(3), true).unwrap()).last().unwrap(), "two");
}

#[test]
fn a_divided_beat_plays_each_side_across_its_own_part() {
    let mut a = archive();
    let quarter = BEAT_NS / 4;
    // The lines' part: 20 ms of the beat.
    assert_eq!(a.r.beat_time(beat(10) + 10 * MS).unwrap(), beat(10) + BEAT_NS / 2);
    assert_eq!(a.r.beat_time(beat(10) + 5 * MS).unwrap(), beat(10) + quarter);
    // The screen's part: the beat's other 42.5 ms.
    assert_eq!(a.r.beat_time(a.divided + 42_500_000 / 2).unwrap(), beat(10) + BEAT_NS / 2);
    // A beat in one span, and a beat at a run's start, are as they are.
    assert_eq!(a.r.beat_time(beat(5) + 7 * MS).unwrap(), beat(5) + 7 * MS);
    assert_eq!(a.r.beat_time(a.second_run + MS).unwrap(), a.second_run + MS);
    // The beat's two versions are shown while the lines are, the first
    // half-way through their part.
    let shown = |a: &mut Archive, playhead: u64| {
        let at = a.r.beat_time(playhead).unwrap();
        rows(&a.r.layout_played(20, 8, at, true).unwrap()).last().cloned().unwrap()
    };
    assert_eq!(shown(&mut a, beat(10) + MS), "two");
    assert_eq!(shown(&mut a, beat(10) + 9 * MS), "earl");
    assert_eq!(shown(&mut a, beat(10) + 11 * MS), "early");
    assert_eq!(shown(&mut a, beat(10) + 16 * MS), "la");
    assert_eq!(shown(&mut a, beat(11)), "late");
}

#[test]
fn partial_edits_reflow_and_reverse_without_changing_stored_versions() {
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(ORIGIN, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(ORIGIN).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    let id = w.begin_line(ORIGIN, 1).unwrap();
    for (i, (start, removed, text)) in [(0, 0, "abc"), (3, 0, "def"), (0, 3, "XYZ")].into_iter().enumerate() {
        w.edit_line(beat(i as u64), id, start, removed, &glyphs(text), theme, start + 3).unwrap();
    }
    w.advance_time(beat(3)).unwrap();
    w.commit().unwrap();
    let mut r = Reader::open(w.into_storage()).unwrap();
    assert_eq!(r.line_version_number(id, 2).unwrap().version, 2);
    assert!(r.line_version_number(id, 3).is_err());
    for (b, want) in [
        (0, ["", "a", "ab", "abc"]),
        (1, ["abc", "abcd", "abcde", "abcdef"]),
        (2, ["abcdef", "Xbcdef", "XYcdef", "XYZdef"]),
    ] {
        for i in [0, 1, 2, 3, 2, 1] {
            let at = beat(b) + (i * BEAT_NS).div_ceil(3);
            let state = r.layout_played(2, 4, at, true).unwrap();
            assert_eq!(rows(&state).concat(), want[i as usize], "beat {b}, step {i}");
            if i == 1 || i == 2 {
                let c = state.cursor(0).unwrap();
                assert!(c.visible);
                let expected = match b {
                    0 => (0, 1),
                    1 if i == 1 => (1, 1),
                    1 => (2, 1),
                    _ if i == 1 => (0, 1),
                    _ => (1, 0),
                };
                assert_eq!((c.row, c.column), expected);
                let cut = r.played_cut(at, true).unwrap();
                assert_eq!(rows(&r.layout_by(0, 0, 20, 4, cut).unwrap()).concat(), want[0]);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn native_file_and_bundle_play_a_short_logical_span() {
    use std::fs;
    use th::rec::bundle::BundlePayload;
    use th::rec::native_player::{NativePlayer, PlayerConfig, PlayerKey};
    use th::rec::save::FileRecorder;

    let path = std::env::temp_dir().join(format!("th-lines-{}.th5", std::process::id()));
    let end = ORIGIN + 12 * MS;
    FileRecorder::create(&path, 6, 32, ORIGIN, 3).unwrap().finish(end).unwrap();
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(ORIGIN, TRANSPORT_PTY, b"").unwrap();
    w.begin_logical_span(ORIGIN).unwrap();
    let theme = w.register_theme(&[7u8; 777]).unwrap();
    line(&mut w, ORIGIN + MS, "abc", theme);
    w.end_span(end).unwrap();
    w.end_run(end, 1, 0).unwrap();
    w.commit().unwrap();
    let bytes = w.into_storage().bytes;
    fs::write(path.with_extension("thst"), &bytes).unwrap();
    let cfg = PlayerConfig { initial_speed: 0.001, ..Default::default() };
    let file = NativePlayer::open_files(&path, None, cfg.clone()).unwrap();
    let payload = BundlePayload {
        th5: fs::read(&path).unwrap(), thst: Some(bytes),
        options: Default::default(), raw_appended: false,
    };
    let bundle = NativePlayer::from_bundle(payload, Some(cfg)).unwrap();
    fs::remove_file(&path).unwrap();
    fs::remove_file(path.with_extension("thst")).unwrap();
    for mut p in [file, bundle] {
        p.tick(5_000 * MS).unwrap();
        assert_eq!(rows(p.state()), ["a"]);
        p.tick(4_000 * MS).unwrap();
        assert_eq!(rows(p.state()), ["ab"]);
        p.handle_key(PlayerKey::Char(' ')).unwrap();
        assert!(!p.tick(10_000 * MS).unwrap());
        assert_eq!(rows(p.state()), ["ab"]);
        p.handle_key(PlayerKey::End).unwrap();
        assert_eq!(rows(p.state()), ["abc"]);
        p.handle_key(PlayerKey::Char('r')).unwrap();
        p.handle_key(PlayerKey::Char(' ')).unwrap();
        p.tick(7_000 * MS).unwrap();
        assert_eq!(rows(p.state()), ["a"]);
    }
}
