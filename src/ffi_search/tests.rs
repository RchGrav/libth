use super::*;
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
    Worker {
        socket,
        rx: channel().1,
        shared: Shared::default(),
        scope,
        records: Vec::new(),
        stages: vec![vec![]],
        previous: None,
        visible: BTreeSet::new(),
        query: String::new(),
        examples: Vec::new(),
        target: None,
        edge: 0,
        height: 7,
        info: Info::default(),
        steps: 0,
        restart: false,
    }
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
                w.edit(Request::Edit(q.to_owned(), 0, None, 7, i));
                let expected = oracle
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.contains(q))
                    .map(|(n, _)| n)
                    .collect::<Vec<_>>();
                assert_eq!(w.visible.iter().map(|r| r.1).collect::<Vec<_>>(), expected);
                assert_eq!(w.stages.iter().map(Vec::len).sum::<usize>(), oracle.len());
            }
        }
    }
    for (q, action, count) in [
        ("error", 0, 7500),
        ("error", 4, 5000),
        ("error", 4, 2500),
        ("", 0, 5000),
        ("", 5, 7500),
        ("", 6, 10000),
    ] {
        w.edit(Request::Edit(q.to_owned(), action, None, 7, 0));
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
        w.edit_line(at, line, 0, 0, &refs, theme, refs.len() as u64).unwrap();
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
        tx.send(Request::Edit("event".into(), 0, None, 7, 1)).unwrap();
        scan(&path, scope, &mut search).unwrap();
        assert_eq!(search.visible.len(), oracle.len());
        assert_eq!(search.shared.lock().unwrap().as_ref().unwrap().rows.len(), 7);
        search.edit(Request::Edit("event marker".into(), 0, None, 7, 2));
        let found = search
            .visible
            .iter()
            .map(|r| &search.records[r.1].text)
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            oracle.iter().filter(|t| t.contains("marker")).collect::<Vec<_>>()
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
        p.socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        for (i, q) in ["event", "absent", "ev", "event marker"].iter().enumerate() {
            th_search_edit(p, CString::new(*q).unwrap().as_ptr(), 0, std::ptr::null(), 7, i as u64);
        }
        loop {
            let mut signal = [0];
            p.socket.read_exact(&mut signal).unwrap();
            if let Some(page) = p.shared.lock().unwrap().take() {
                if page.info.done && page.info.generation == 3 {
                    assert!(!page.info.failed);
                    assert_eq!(page.info.count, 9);
                    break;
                }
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
            .map(|r| search.records[r.1].text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(found, ["header", "first", "other", "early", "later"]);
    }
    fs::remove_file(path).unwrap();
    fs::remove_file(screen).unwrap();
}
