use super::*;
use crate::ffi_search::*;
use crate::rec::regions::search::scan_source as scan;
use crate::{
    gop::TRANSPORT_PTY,
    io::MemStorage,
    style::Style,
    text::Glyph,
    writer::{Writer, WriterConfig},
    BEAT_NS as B,
};
use std::{fs, time::Duration};

fn archive(label: &str) -> (std::path::PathBuf, Writer<MemStorage>) {
    let path = std::env::temp_dir().join(format!("th-{label}-{}.thst", std::process::id()));
    let mut w = Writer::open(MemStorage::default(), WriterConfig::default()).unwrap();
    w.begin_run(B, TRANSPORT_PTY, b"").unwrap();
    (path, w)
}

fn finish(w: &mut Writer<MemStorage>, path: &std::path::Path, end: u64) {
    w.end_span(end).unwrap();
    w.end_run(end, 1, 0).unwrap();
    w.commit().unwrap();
    fs::write(path, &w.storage().bytes).unwrap();
}

fn worker(scope: Scope) -> Worker {
    let (socket, _reader) = UnixStream::pair().unwrap();
    Worker::new(scope, channel().1, socket, Shared::default())
}

#[test]
fn prefix_candidates_survive_retraction_and_interleaved_input() {
    let mut w = worker(Scope::default());
    let mut oracle = Vec::new();
    for i in 0..10000 {
        let line = match i % 4 {
            0 => "error queue retry 11",
            1 => "error auth token 22",
            2 => "error 東",
            _ => "else 京",
        };
        w.add(
            Hit {
                line: i,
                ..Hit::default()
            },
            line.to_owned(),
        );
        oracle.push(line);
        if i % 537 == 0 {
            for q in [
                "e",
                "er",
                "err",
                "error",
                "error 東",
                "error 京",
                "error",
                "",
                "else",
                "none",
            ] {
                w.edit(Request::Edit(q.to_owned(), Action::Update, 7, i));
                let expected = oracle
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.contains(q))
                    .map(|(n, _)| n)
                    .collect::<Vec<_>>();
                assert_eq!(
                    w.visible
                        .iter()
                        .map(|r| r.0.line as usize)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(w.candidates.retained(), oracle.len());
            }
        }
    }
    for (q, action, count) in [
        ("error", Action::Update, 7500),
        ("error", Action::Exclude(None), 5000),
        ("error", Action::Exclude(None), 2500),
        ("", Action::Update, 5000),
        ("", Action::Undo, 7500),
        ("", Action::Clear, 10000),
    ] {
        w.edit(Request::Edit(q.to_owned(), action, 7, 0));
        assert_eq!(w.visible.len(), count);
    }
    assert_eq!(
        profile("FOO:foo 1 x ! abc"),
        profile("abc Foo").into_iter().rev().collect::<Vec<_>>()
    );
    assert_eq!(
        profile(&(0..100).map(|i| format!("word{i} ")).collect::<String>()).len(),
        64
    );
}

#[test]
fn full_pages_do_not_stop_either_direction() {
    let (path, mut w) = archive("coverage");
    w.begin_logical_span(B).unwrap();
    let theme = w.register_theme(&[7; 777]).unwrap();
    let mut oracle = Vec::new();
    for n in 0..1025 {
        let at = B + (n / 8) * B;
        let line = w.begin_line(at, 1).unwrap();
        let text = if [0, 1, 111, 511, 512, 513, 1000, 1023, 1024].contains(&n) {
            format!("event marker {n}")
        } else {
            "event identical".into()
        };
        let glyphs = text
            .bytes()
            .map(|b| Glyph {
                text: vec![b],
                width: 1,
                style: Style::default(),
            })
            .collect::<Vec<_>>();
        let refs = glyphs.iter().map(Glyph::as_ref).collect::<Vec<_>>();
        w.edit_line(at, line, 0, 0, &refs, theme, refs.len() as u64)
            .unwrap();
        w.end_line(at, line, 1).unwrap();
        oracle.push(text);
    }
    finish(&mut w, &path, 130 * B);
    for center in [B, 65 * B, 130 * B] {
        let scope = Scope {
            center,
            start: B,
            end: 130 * B,
            row: -1,
            col: -1,
        };
        let mut search = worker(scope);
        let (tx, rx) = channel();
        search.rx = rx;
        tx.send(Request::Edit("event".into(), Action::Update, 7, 1))
            .unwrap();
        scan(&path, scope, &mut search).unwrap();
        assert_eq!(search.visible.len(), oracle.len());
        assert_eq!(search.shared.take().unwrap().rows.len(), 7);
        search.edit(Request::Edit("event marker".into(), Action::Update, 7, 2));
        let found = search
            .visible
            .iter()
            .map(|r| &search.candidates.matches()[r.1].text)
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            oracle
                .iter()
                .filter(|t| t.contains("marker"))
                .collect::<Vec<_>>()
        );
    }
    // Exercise the real command channel and completion signal.
    let file = CString::new(path.to_str().unwrap()).unwrap();
    unsafe {
        let ptr = th_search_open(
            file.as_ptr(),
            Scope {
                center: 65 * B,
                start: B,
                end: 130 * B,
                row: -1,
                col: -1,
            },
        );
        let p = &mut *ptr;
        p.socket.set_nonblocking(false).unwrap();
        p.socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        for (i, q) in ["event", "absent", "ev", "event marker"].iter().enumerate() {
            th_search_edit(
                p,
                CString::new(*q).unwrap().as_ptr(),
                0,
                std::ptr::null(),
                7,
                i as u64,
            );
        }
        loop {
            let page = p.page();
            if page.info.done && page.info.generation == 3 {
                assert!(!page.info.failed);
                assert_eq!(page.info.count, 9);
                break;
            }
        }
        th_search_close(ptr);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn search_across_screen_chunks_and_subbeat_overwrites() {
    use crate::rec::{recorder::CellIn, save::FileRecorder};
    let (path, mut w) = archive("screen-search");
    w.begin_spatial_span(B, crate::state::State::new(20, 4).unwrap())
        .unwrap();
    let end = 3850 * B;
    w.advance_time(end).unwrap();
    finish(&mut w, &path, end);
    let screen = path.with_extension("th5");
    let mut f = FileRecorder::create(&screen, 4, 20, B, 12).unwrap();
    for (beat, y, s) in [
        (1, 0, "header"),
        (2, 1, "first"),
        (2, 1, "other"),
        (3839, 2, "early"),
        (3842, 2, "later"),
    ] {
        let cells = s
            .as_bytes()
            .chunks(1)
            .map(|text| CellIn {
                text,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        f.recorder().write(beat * B, y, 0, &cells).unwrap();
    }
    f.finish(end).unwrap();
    for center in [B, 3840 * B, end] {
        let scope = Scope {
            center,
            start: B,
            end,
            row: -1,
            col: -1,
        };
        let mut search = worker(scope);
        let (_tx, rx) = channel();
        search.rx = rx;
        scan(&path, scope, &mut search).unwrap();
        let found = search
            .visible
            .iter()
            .map(|r| search.candidates.matches()[r.1].text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(found, ["header", "first", "other", "early", "later"]);
        for ((hit, _), expected) in search.visible.iter().zip(found) {
            assert_frame(&path, *hit, expected, 20, 4);
        }
    }
    fs::remove_file(path).unwrap();
    fs::remove_file(screen).unwrap();
}

fn wait<'a>(search: &'a mut Search, query: &str, action: Action, generation: u64) -> &'a Page {
    search.edit(query.into(), action, 7, generation).unwrap();
    let watch = search.watch();
    let mut cursor = 0;
    loop {
        let (seq, page) = watch.wait(cursor, Duration::from_secs(5)).unwrap().unwrap();
        cursor = seq;
        if page.info.done && page.info.generation == generation {
            assert!(!page.info.failed);
            return search.page();
        }
    }
}

#[test]
fn discarded_stages_rescan_with_exclusions_selection_and_latest_request() {
    let (path, mut w) = archive("rescan");
    w.begin_logical_span(B).unwrap();
    let theme = w.register_theme(&[7; 777]).unwrap();
    for i in 0..1000 {
        let at = B * (1 + i / 10);
        let id = w.begin_line(at, 1).unwrap();
        let text = match i % 10 {
            0 => "error network failure",
            1 => "error password denied",
            _ => "job complete",
        };
        let glyphs = text
            .bytes()
            .map(|b| Glyph {
                text: vec![b],
                width: 1,
                style: Style::default(),
            })
            .collect::<Vec<_>>();
        let refs = glyphs.iter().map(Glyph::as_ref).collect::<Vec<_>>();
        w.edit_line(at, id, 0, 0, &refs, theme, refs.len() as u64)
            .unwrap();
        w.end_line(at, id, 1).unwrap();
    }
    finish(&mut w, &path, 101 * B);
    let scope = Scope {
        start: B,
        end: 101 * B,
        center: 51 * B,
        row: -1,
        col: -1,
    };
    let mut search = Search::open(&path, scope).unwrap();
    search.socket.set_nonblocking(false).unwrap();
    search
        .socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let all = wait(&mut search, "", Action::Update, 1);
    assert_eq!(all.info.count, 1000);
    let first = wait(&mut search, "err", Action::First, 2);
    assert_eq!(
        (first.info.count, first.retained, first.scans),
        (200, 200, 1)
    );
    let hit = first.rows[first.info.selected].0;
    let excluded = wait(&mut search, "err", Action::Exclude(Some(hit)), 3);
    assert_eq!(
        (
            excluded.info.count,
            excluded.info.examples,
            excluded.retained
        ),
        (100, 1, 200)
    );
    let chosen = excluded.rows[excluded.info.selected].0;
    let narrow = wait(&mut search, "error p", Action::Update, 4);
    assert_eq!(narrow.scans, 1);
    let back = wait(&mut search, "err", Action::Update, 5);
    assert_eq!(back.rows[back.info.selected].0, chosen);
    assert_eq!(back.scans, 1);
    let broad = wait(&mut search, "", Action::Update, 6);
    assert_eq!(
        (broad.info.count, broad.info.examples, broad.scans),
        (900, 1, 2)
    );
    assert_eq!(broad.rows[broad.info.selected].0, chosen);
    let restored = wait(&mut search, "", Action::Undo, 7);
    assert_eq!(restored.info.count, 1000);
    wait(&mut search, "err", Action::Update, 8);
    search.edit("".into(), Action::Update, 7, 9).unwrap();
    let edited = wait(&mut search, "job", Action::Last, 10);
    assert_eq!(
        (edited.info.count, edited.retained, edited.scans),
        (800, 800, 3)
    );
    assert_eq!(edited.rows[edited.info.selected].0.line, 1000);
    drop(search);
    fs::remove_file(path).unwrap();
}

fn assert_frame(path: &std::path::Path, hit: Hit, expected: &str, cols: u32, rows: u32) {
    let landing = hit.reconstruct(path, 53, 7).unwrap();
    let state = landing.state;
    assert_eq!(state.dims(), (cols, rows));
    let mut text = vec![];
    for y in 0..rows {
        for x in 0..cols {
            if let Ok(c) = state.cell(state.active_buffer(), y, x) {
                text.extend(c.text);
            }
        }
    }
    assert!(
        String::from_utf8(text).unwrap().contains(expected),
        "{hit:?} should show {expected}"
    );
}

#[test]
fn exact_logical_cuts_restore_each_overwrite_at_a_shared_time() {
    let (path, mut w) = archive("logical-cuts");
    w.begin_logical_span(B).unwrap();
    let theme = w.register_theme(&[7; 777]).unwrap();
    let id = w.begin_line(B, 1).unwrap();
    let mut removed = 0;
    for text in ["first", "second", "third"] {
        let glyphs = text
            .bytes()
            .map(|b| Glyph {
                text: vec![b],
                width: 1,
                style: Style::default(),
            })
            .collect::<Vec<_>>();
        let refs = glyphs.iter().map(Glyph::as_ref).collect::<Vec<_>>();
        w.edit_line(B, id, 0, removed, &refs, theme, refs.len() as u64)
            .unwrap();
        removed = refs.len() as u64;
        w.keep_line(id).unwrap();
    }
    w.end_line(B, id, 1).unwrap();
    finish(&mut w, &path, 2 * B);
    let scope = Scope {
        start: B,
        end: 2 * B,
        center: B,
        row: -1,
        col: -1,
    };
    let mut search = worker(scope);
    let (_tx, rx) = channel();
    search.rx = rx;
    scan(&path, scope, &mut search).unwrap();
    assert_eq!(search.visible.len(), 3);
    for ((hit, _), expected) in search.visible.iter().zip(["first", "second", "third"]) {
        assert_eq!(hit.time, B);
        assert_frame(&path, *hit, expected, 53, 7);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn explicit_selection_waits_for_traversal_and_reports_a_missing_occurrence() {
    let mut w = worker(Scope::default());
    let requested = Hit {
        line: 7,
        ..Hit::default()
    };
    w.add(Hit::default(), "first row".into());
    w.edit(Request::Edit(String::new(), Action::Line(7), 5, 1));
    w.publish();
    assert_eq!(w.shared.take().unwrap().issue, None);
    w.add(requested, "selected row".into());
    w.info.done = true;
    w.publish();
    let selected = w.shared.take().unwrap();
    assert_eq!(selected.position, Position::At(requested));
    w.edit(Request::Edit(
        String::new(),
        Action::Select(Hit {
            line: 8,
            ..requested
        }),
        5,
        2,
    ));
    w.publish();
    let missing = w.shared.take().unwrap();
    assert_eq!(missing.issue, Some(EditIssue::Missing));
    assert_eq!(missing.position, selected.position);
}

#[test]
fn examples_keep_their_references_and_reject_empty_and_excess_profiles() {
    let mut w = worker(Scope::default());
    w.add(Hit::default(), "A 1".into());
    w.edit(Request::Edit(String::new(), Action::Exclude(None), 5, 1));
    assert_eq!(w.issue, Some(EditIssue::NoTerms));
    for line in 1..=9 {
        let hit = Hit {
            line,
            ..Hit::default()
        };
        w.add(hit, format!("word{line}"));
        w.edit(Request::Edit(
            String::new(),
            Action::Exclude(Some(hit)),
            5,
            line + 1,
        ));
    }
    assert_eq!(w.issue, Some(EditIssue::ExampleLimit));
    assert_eq!(w.examples.len(), 8);
    assert_eq!(w.examples[7].hit.line, 8);
    w.edit(Request::Edit(String::new(), Action::Undo, 5, 11));
    assert_eq!(w.issue, None);
    assert_eq!(w.visible.len(), 3);
}
