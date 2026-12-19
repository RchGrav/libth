use std::{fs, process::Command};
use th::rec::{
    file::Recording, playhead::Playhead, recorder::CellIn, regions::History, save::FileRecorder,
};
use th::{state::State, BEAT_NS as B};

#[test]
fn fixed_screen_and_terminal_at_each_move() {
    let path = std::env::temp_dir().join(format!("th-regions-{}", std::process::id()));
    let mut file = FileRecorder::create(&path, 7, 4, B, 12).unwrap();
    let w = file.recorder();
    w.extra(B, b"\0BM6T\x02").unwrap();
    for y in 0..7 {
        let bytes = [b'A' + y as u8];
        w.write(
            B,
            y,
            0,
            &[CellIn {
                text: &bytes,
                ..Default::default()
            }; 4],
        )
        .unwrap();
    }
    for top in [1, 4, 1, 4] {
        w.scroll(2 * B, top, top + 1, 1).unwrap();
    }
    w.extra(3 * B, b"\0BM6T\x21").unwrap();
    w.begin_change();
    w.scroll(4 * B, 1, 2, -1).unwrap();
    w.scroll(4 * B, 4, 5, -1).unwrap();
    w.try_end_change().unwrap();
    w.extra(5 * B, b"\0BM6T\x00").unwrap();
    w.extra(6 * B, b"\0BM6T\x02").unwrap();
    for beat in 7..=11 {
        w.write(
            beat * B,
            3,
            1,
            &[CellIn {
                text: b"Z",
                ..Default::default()
            }],
        )
        .unwrap();
        w.write(
            beat * B,
            3,
            2,
            &[CellIn {
                text: b"Y",
                ..Default::default()
            }],
        )
        .unwrap();
    }
    w.extra(12 * B, b"\0BM6T\x21").unwrap();
    w.scroll(12 * B, 0, 6, 1).unwrap();
    w.write(
        12 * B,
        0,
        0,
        &[CellIn {
            text: b"A",
            ..Default::default()
        }; 4],
    )
    .unwrap();
    w.write(
        13 * B,
        0,
        0,
        &[CellIn {
            text: b"X",
            ..Default::default()
        }; 4],
    )
    .unwrap();
    w.scroll(14 * B, 1, 2, 1).unwrap();
    w.screen(15 * B, true).unwrap();
    w.screen(16 * B, false).unwrap();
    w.extra(16 * B, b"\0BM6A\x00\x00").unwrap();
    w.extra(16 * B, b"\0BM6T\x21").unwrap();
    for row in 0..7 {
        let ch = [b'A' + row as u8];
        w.write(
            17 * B,
            row,
            0,
            &[CellIn {
                text: &ch,
                ..Default::default()
            }; 4],
        )
        .unwrap();
    }
    // The cursor on the last line marks intentional trailing blanks.
    w.cursor(17 * B, 6, 0).unwrap();
    w.scroll(18 * B, 0, 6, 1).unwrap();
    w.scroll(19 * B, 0, 6, 1).unwrap();
    file.finish(20 * B).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut h = History::default();
    let blank = || State::new(4, 7).unwrap();
    let mut state;
    let cell = |s: &State, y, x| {
        s.cell(0, y, x)
            .unwrap()
            .text
            .first()
            .copied()
            .unwrap_or(b' ')
    };
    macro_rules! at {
        ($beat:expr,$n:expr) => {{
            ph.seek_move(&mut rec, $beat * B, $n).unwrap();
            h.select(&mut rec, &ph).unwrap();
        }};
    }
    macro_rules! wheel {
        ($y:expr,$x:expr,$d:expr) => {
            h.wheel(&mut rec, &ph, $y, $x, $d).unwrap()
        };
    }
    for n in [0, 1, 2, 4, 3] {
        at!(2, n);
        assert!(!wheel!(1, 0, 1));
        assert!(!wheel!(4, 0, 1));
        assert_eq!(h.scrollbar(), (0, 0));
        let f = ph.frame().unwrap();
        let cell = f.screens[0].cell(f.index(1, 0));
        assert_eq!(
            rec.text(cell[0]).unwrap(),
            [b"B".as_slice(), b"C", b"C", b"", b""][n]
        );
    }
    for (beat, n) in [(3, 1), (4, 0), (4, 1), (5, 1), (4, 0)] {
        at!(beat, n);
        assert_eq!(h.scrollbar(), (0, 0));
        assert!(!wheel!(6, 3, 3));
    }
    for beat in [7, 8, 9, 10, 11, 8] {
        ph.seek(&mut rec, beat * B, false).unwrap();
        for (y, x) in [(2, 1), (2, 2), (3, 1), (4, 1), (6, 3)] {
            assert!(!wheel!(y, x, 1));
            assert!(!wheel!(y, x, -1));
        }
        let f = ph.frame().unwrap();
        for (x, ch) in [(0, b"D"), (1, b"Z"), (2, b"Y"), (3, b"D")] {
            assert_eq!(rec.text(f.screens[0].cell(f.index(3, x))[0]).unwrap(), ch);
        }
    }
    ph.seek(&mut rec, 12 * B, false).unwrap();
    assert!(wheel!(6, 3, 1));
    for beat in [14, 13, 12, 14] {
        ph.seek(&mut rec, beat * B, false).unwrap();
        state = blank();
        h.overlay(&mut rec, &ph, &mut state).unwrap();
        assert_eq!(cell(&state, 1, 0), b'A');
        assert_eq!(h.scrollbar(), (1, 1));
    }
    assert!(wheel!(6, 3, -2));
    assert!(!h.active());
    // A wheel event can land inside a repeat, before the rest of the row.
    let frame = ph.seek(&mut rec, 13 * B + B * 3 / 4, true).unwrap();
    let prefix: Vec<_> = (0..4)
        .map(|i| rec.text(frame.screens[0].cell(i)[0]).unwrap()[0])
        .collect();
    assert!(prefix.contains(&b'X') && prefix.contains(&b'A'));
    assert!(wheel!(6, 3, 1));
    ph.seek(&mut rec, 14 * B, false).unwrap();
    state = blank();
    h.overlay(&mut rec, &ph, &mut state).unwrap();
    assert_eq!(
        (0..4).map(|x| cell(&state, 1, x)).collect::<Vec<_>>(),
        prefix
    );
    if Command::new("node").arg("--version").output().is_ok() {
        let chunk = rec.record(B).unwrap();
        let input = path.with_extension("chunk");
        fs::write(&input, chunk).unwrap();
        let status = Command::new("node")
            .arg("web/check_regions.js")
            .arg(&input)
            .status()
            .unwrap();
        fs::remove_file(input).unwrap();
        assert!(status.success());
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn anchored_terminal_across_chunks_resize_and_screen_switch() {
    let path = std::env::temp_dir().join(format!("th-terminal-{}", std::process::id()));
    let mut file = FileRecorder::create(&path, 4, 4, B, 12).unwrap();
    let w = file.recorder();
    w.extra(B, b"\0BM6T\x21").unwrap();
    let later = B * 4001;
    for (time, text) in [(B, "同"), (2 * B, "同"), (later, "三")] {
        let cell = CellIn {
            text: text.as_bytes(),
            fg: 0xff0102 + 257,
            attr: 2 << 12,
            ..Default::default()
        };
        w.write(time, 0, 0, &[cell]).unwrap();
        w.scroll_rows(time, 0, 3, 1, Some(1)).unwrap();
    }
    w.resize(later + B, 6, 4).unwrap();
    w.extra(later + 2 * B, b"\0BM6T\x02").unwrap();
    w.screen(later + 3 * B, true).unwrap();
    file.finish(later + 4 * B).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    assert!(rec.chunks().len() >= 2);
    let mut ph = Playhead::default();
    let mut h = History::default();
    ph.seek(&mut rec, 2 * B, false).unwrap();
    assert!(h.wheel(&mut rec, &ph, 3, 1, 1).unwrap());
    assert_eq!(h.scrollbar(), (2, 1));
    for (time, want) in [
        (later, (3, 2)),
        (later + 3 * B, (0, 0)),
        (B, (1, 0)),
        (later + B, (3, 2)),
    ] {
        let f = ph.seek(&mut rec, time, false).unwrap();
        let mut view = State::new(4, f.rows.into()).unwrap();
        view.set_active_buffer(f.active).unwrap();
        h.overlay(&mut rec, &ph, &mut view).unwrap();
        assert_eq!(h.scrollbar(), want);
        if want.1 > 0 {
            assert_eq!(view.cell(0, 0, 0).unwrap().text, "同".as_bytes());
            assert_eq!(view.cell(0, 0, 0).unwrap().width, 2);
            assert_eq!(
                view.cell(0, 0, 0).unwrap().style.fg,
                th::style::Color::indexed(196)
            );
            // At wheel time the row below the anchor was blank. The
            // next write cannot enter that viewport until it is resized.
            if time == later {
                assert!(view.cell(0, 1, 0).unwrap().text.is_empty());
            } else {
                assert_eq!(view.cell(0, 1, 0).unwrap().text, "三".as_bytes());
            }
            assert_eq!(view.row_meta(0, 0).unwrap().ending, th::cell::ROW_SOFT_WRAP);
        }
    }
    ph.seek(&mut rec, later + 2 * B, false).unwrap();
    assert!(!h.wheel(&mut rec, &ph, 5, 0, 3).unwrap());
    assert_eq!(h.scrollbar(), (0, 0));
    ph.seek(&mut rec, later + 3 * B, false).unwrap();
    assert!(!h.wheel(&mut rec, &ph, 2, 0, 1).unwrap());
    fs::remove_file(path).unwrap();
}

#[test]
fn shorter_playback_keeps_output_cursor_and_history() {
    use th::rec::viewport::Viewport;
    let path = std::env::temp_dir().join(format!("th-shorter-{}", std::process::id()));
    let mut file = FileRecorder::create(&path, 22, 96, B, 12).unwrap();
    let w = file.recorder();
    w.extra(B, b"\0BM6T\x20").unwrap();
    w.write(
        B,
        0,
        0,
        &[CellIn {
            text: b"A",
            ..Default::default()
        }],
    )
    .unwrap();
    w.cursor(B, 0, 1).unwrap();
    w.cursor_flags(B, 1).unwrap();
    w.scroll(2 * B, 0, 21, 1).unwrap();
    w.write(
        2 * B,
        0,
        0,
        &[CellIn {
            text: b"B",
            ..Default::default()
        }],
    )
    .unwrap();
    w.cursor(3 * B, 21, 0).unwrap();
    file.finish(4 * B).unwrap();
    let mut player = Viewport::new(Recording::open(&path).unwrap());
    let mut state = State::new(96, 21).unwrap();
    for (beat, text) in [(1, b"A"), (2, b"B")] {
        player.seek_view(B, beat * B, 21, 96, &mut state).unwrap();
        assert_eq!(state.cell(0, 0, 0).unwrap().text, text);
        let c = state.cursor(0).unwrap();
        assert!(c.visible);
        assert_eq!((c.row, c.column), (0, 1));
    }
    player.seek_view(B, 3 * B, 21, 96, &mut state).unwrap();
    assert_eq!(state.cursor(0).unwrap().row, 20);
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut hist = th::rec::scrollback::SpatialScrollback::default();
    hist.select(Some(2 * B));
    assert_eq!(hist.count_for_size(&mut rec, &mut ph, 21, 96).unwrap(), 1);
    hist.fill_viewport(&mut rec, &mut ph, 1, 21, 96, &mut state)
        .unwrap();
    assert_eq!(state.cell(0, 0, 0).unwrap().text, b"A");
    assert_eq!(state.cell(0, 1, 0).unwrap().text, b"B");
    fs::remove_file(path).unwrap();
}
