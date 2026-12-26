//! Terminal byte sequences that must agree across capture and playback.
use th::pinot::{archive::PinotArchive, player::PinotPlayer, recorder::PinotRecorder, vt::PinotVt, Codec};

#[test]
fn stationary_repeated_lines_do_not_scroll_when_widget_repaints() {
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    vt.feed(&mut rec, b"same\r\nsame\r\nsame\r\ninput: a\r\nstatus\x1b[1A\r");
    rec.commit_beat(0).unwrap();
    let lines = rec.logical.lines.clone();
    assert_eq!(lines.iter().filter(|line| !line.truncated).count(), 3);
    vt.feed(&mut rec, b"\x1b[?2026hinput: ab\r\x1b[?2026l");
    rec.commit_beat(1).unwrap();
    assert_eq!(rec.logical.lines, lines);
    vt.feed(&mut rec, b"\x1b[?2026hinput: ab\r\x1b[?2026l");
    assert!(rec.commit_beat(2).is_none());
    assert_eq!(rec.logical.lines, lines);
    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut player = PinotPlayer::from_archive(archive);
    for (beat, glyph) in [(1, "b"), (0, " "), (1, "b")] {
        player.seek_beat(beat).unwrap();
        let view = player.compose(40, 8);
        assert_eq!(view.y_spatial, 3);
        let id = view.screen.get_cell(3, 8)[0];
        assert_eq!(if id == 0 { " " } else { player.glyphs.resolve(id) }, glyph);
    }
}

#[test]
fn explicit_scroll_graduates_each_displaced_row_only_once() {
    let mut rec = PinotRecorder::new(8, 40, Codec::Stored);
    let mut vt = PinotVt::new(8, 40);
    vt.feed(&mut rec, b"first\r\nsecond\r\nthird\r\ninput\r\nstatus\x1b[1A\r");
    rec.commit_beat(0).unwrap();
    let before = rec.logical.lines.len();
    vt.feed(&mut rec, b"\x1b[S");
    rec.commit_beat(1);
    assert_eq!(rec.logical.lines.len(), before + 1);
}

#[test]
fn repaint_that_moves_distinct_lines_still_detects_shift() {
    use th::pinot::{compose::detect_fnv_shift, layers::Screen};
    let mut screen = Screen::new(4, 12);
    for row in 0..4 {
        screen.set_cell(row, 0, [u32::from(row) + 1, 0, 0, 0, 0, 0]);
    }
    let before = screen.clone();
    screen.shift_rows(0, 3, 1);
    assert_eq!(detect_fnv_shift(&before, &screen, 3), Some(1));
}

#[test]
fn top_down_chat_preserves_rule_width_and_rewinds_both_planes() {
    let mut rec = PinotRecorder::new(14, 12, Codec::Stored);
    let mut vt = PinotVt::new(14, 12);
    vt.feed(&mut rec, b"\x1b[2J\x1b[Hfirst\r\nsecond\x1b[A\x1b[B");
    vt.on_beat_boundary(&mut rec);
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 2);
    vt.feed(&mut rec, "\r\n────────────\r\ninput      Z\x1b[A\r".as_bytes());
    rec.commit_beat(1).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 2);
    assert_eq!(rec.logical.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
    vt.feed(&mut rec, b"\x1b[Jshort");
    rec.commit_beat(2).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 2);
    vt.feed(&mut rec, b"\x1b[?1049h");
    rec.commit_beat(3).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 14);
    vt.feed(&mut rec, b"\x1b[?1049l");
    rec.commit_beat(4).unwrap();
    let bytes = rec.finish().encode().unwrap();
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&bytes).unwrap());
    p.seek_beat(3).unwrap();
    for (w, h) in [(5, 1), (30, 40)] {
        let full = p.compose(w, h);
        assert_eq!((full.screen.cols, full.screen.rows), (12, 14));
    }
    for (beat, height, y) in [(4, 2, 2), (2, 2, 2), (1, 2, 2), (0, 2, 0), (1, 2, 2)] {
        p.seek_beat(beat).unwrap();
        assert_eq!(p.spatial.h_spatial, height);
        let view = p.compose(5, 7);
        assert_eq!(view.y_spatial, y);
        assert_eq!(view.screen.cols, 12);
        if beat == 1 {
            for c in 0..12 { assert_eq!(p.glyphs.resolve(view.screen.get_cell(2, c)[0]), "─"); }
            assert_eq!(p.glyphs.resolve(view.screen.get_cell(3, 11)[0]), "Z");
            let single = p.compose(24, 1);
            assert_eq!((single.screen.cols, single.screen.rows), (12, 1));
            let short = p.compose(24, 2);
            assert_eq!(short.y_spatial, 0);
            assert_eq!(p.glyphs.resolve(short.screen.get_cell(1, 11)[0]), "Z");
            assert_eq!(p.logical_head, 2);
        }
    }
    if let Ok(mut child) = std::process::Command::new("node").arg("web/check_inline.js")
        .stdin(std::process::Stdio::piped()).spawn() {
        use std::io::Write;
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        assert!(child.wait().unwrap().success());
    }
}

#[test]
fn graduate_wrapped_text_before_row_zero_scrolls() {
    let mut rec = PinotRecorder::new(12, 8, Codec::Stored);
    let mut vt = PinotVt::new(12, 8);
    vt.feed(&mut rec, b"\x1b[2Gx\r\n123456789abc\r\ninput\r\nstatus\x1b[A\r");
    assert_eq!(rec.spatial_curr.h_spatial, 2);
    let text = |rec: &PinotRecorder| rec.logical.lines.iter().filter(|l| !l.truncated)
        .map(|l| l.text.clone()).collect::<Vec<_>>();
    assert_eq!(text(&rec), [" x", "123456789abc"]);
    rec.commit_beat(0).unwrap();
    vt.feed(&mut rec, b"\x1b[?2026h\x1b[Jresult\r\ninput\r\nstatus\x1b[A\r\x1b[?2026l");
    assert_eq!(text(&rec), [" x", "123456789abc", "result"]);
    assert_eq!(rec.spatial_curr.h_spatial, 2);
}

#[test]
fn later_short_jump_does_not_release_the_top_of_a_redraw() {
    let mut rec = PinotRecorder::new(30, 20, Codec::Stored);
    let mut vt = PinotVt::new(30, 20);
    for b in b"\x1b[?2026htext\r\nrule\r\ninput\r\nrule\r\nstatus\x1b[3A\rRULE\x1b[3B\x1b[1A\x1b[?2026l" {
        vt.feed(&mut rec, std::slice::from_ref(b));
    }
    assert_eq!(rec.spatial_curr.h_spatial, 4);
    let visible = || rec.logical.lines.iter().filter(|l| !l.truncated)
        .map(|l| l.text.as_str()).collect::<Vec<_>>();
    assert_eq!(visible(), ["text"]);
}

#[test]
fn same_relative_widget_after_short_or_scrolled_text_and_resize() {
    for lines in [0, 2, 40] {
        let mut rec = PinotRecorder::new(10, 12, Codec::Stored);
        let mut vt = PinotVt::new(10, 12);
        for _ in 0..lines { vt.feed(&mut rec, b"abcdefghij\r\n"); }
        vt.feed(&mut rec, b"rule\r\nedit\r\nhelp\x1b[2A\x1b[B\r");
        rec.commit_beat(0).unwrap();
        let text = rec.logical.lines.clone();
        assert_eq!(text.iter().filter(|l| !l.truncated).count(), lines);
        let grid = rec.spatial_curr.grid.clone();
        assert_eq!(grid.rows, 3);
        let cursor = rec.spatial_curr.cursor;
        for (beat, rows, cols) in [(1, 6, 12), (2, 18, 12), (3, 18, 6)] {
            vt.on_resize(&mut rec, rows, cols);
            rec.commit_beat(beat).unwrap();
            assert_eq!(rec.logical.lines, text);
            assert_eq!(rec.spatial_curr.cursor, cursor);
            if cols == 12 { assert_eq!(rec.spatial_curr.grid, grid); }
        }
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
        for beat in [3, 2, 0, 1, 3] {
            p.seek_beat(beat).unwrap();
            let v = p.compose(80, 15);
            let wrap = if beat == 3 { 2 } else { 1 };
            assert_eq!(v.screen.cols, 12 / wrap);
            assert_eq!(v.y_spatial, (lines as u16 * wrap).min(12));
            assert_eq!(p.glyphs.resolve(v.screen.get_cell(v.y_spatial + 1, 0)[0]), "e");
        }
    }
}

#[test]
fn scroll_regions_and_alt_screen_agree_across_arbitrary_read_splits() {
    let mut seq = Vec::new();
    for i in 1..=30 {
        seq.extend_from_slice(format!("{i}\r\n").as_bytes());
    }
    seq.extend_from_slice(b"\x1b[5;14r\x1b[14;1H");
    let mut markers = Vec::new();
    for i in 1..=15 {
        seq.extend_from_slice(format!("region {i}\r\n").as_bytes());
        if matches!(i, 6 | 10 | 14) {
            markers.push(seq.len());
        }
    }
    seq.extend_from_slice(b"\x1b[5;1H\x1bM\x1bM\x1bMreverse");
    seq.extend_from_slice(b"\x1b[8;1H\x1b[3Linserted\x1b[11;1H\x1b[2Mdeleted");
    seq.extend_from_slice(b"\x1b[r\x1b[?1049h\x1b[H");
    for i in 100..=140 {
        seq.extend_from_slice(format!("{i}\r\n").as_bytes());
    }
    seq.extend_from_slice(b"alternate");
    markers.push(seq.len());
    seq.extend_from_slice(b"\x1b[?1049l\x1b[1;6r\x1b[6;1H");
    for i in 1..=3 {
        seq.extend_from_slice(format!("top {i}\r\n").as_bytes());
    }
    seq.extend_from_slice(b"\x1b[r\x1b[20;1Hend");

    let run = |byte_split: bool| -> Vec<String> {
        let mut rec = PinotRecorder::new(20, 30, Codec::Stored);
        let mut vt = PinotVt::new(20, 30);
        let mut beat = 0u64;
        if byte_split {
            for (idx, b) in seq.iter().enumerate() {
                vt.feed(&mut rec, std::slice::from_ref(b));
                if markers.contains(&(idx + 1)) {
                    vt.on_beat_boundary(&mut rec);
                    let _ = rec.commit_beat(beat);
                    beat += 1;
                }
            }
        } else {
            vt.feed(&mut rec, &seq);
        }
        vt.finish(&mut rec);
        let _ = rec.commit_beat(beat);
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
        p.seek_beat(beat).unwrap();
        let view = p.compose(30, 20);
        th::pinot::search_pinot::dump_view_text(&view, &p.glyphs)
            .lines()
            .map(|l| l.trim_end().to_owned())
            .collect()
    };

    let bulk = run(false);
    let split = run(true);
    assert_eq!(split, bulk);
    assert_eq!(bulk[0], "15");
    assert_eq!(bulk[1], "reverse");
    assert_eq!(bulk[2], "top 1");
    assert_eq!(bulk[7], "inserted");
    assert_eq!(bulk[10], "deleted9");
    assert_eq!(bulk[19], "end");
}

#[test]
fn ed3_thalt_promotion_followed_by_prompt_resize_reflow_preserves_lines() {
    let mut rec = PinotRecorder::new(24, 49, Codec::Stored);
    let mut vt = PinotVt::new(24, 49);
    vt.feed(&mut rec, b"init\r\n\x1b[H\x1b[2J\x1b[3J");
    let mut want: Vec<String> = Vec::new();
    for i in 1..=19 {
        let line = format!("{i:02}-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
        want.push(line);
    }
    vt.feed(
        &mut rec,
        b"\x1b[32mdemo@laptop-work\x1b[m:\x1b[34m~/backmux-dir\x1b[m$ ",
    );
    assert!(vt.on_beat_boundary(&mut rec));
    let _ = rec.commit_beat(0);

    let prompt = b"\x1b[32mdemo@laptop-work\x1b[m:\x1b[34m~/backmux-dir\x1b[m$ ";
    let mut prev_cols = 49usize;
    for (idx, cols) in [18u16, 17, 15, 11, 9, 18, 34, 49].into_iter().enumerate() {
        vt.on_resize(&mut rec, 24, cols);
        let up = 32usize.div_ceil(prev_cols).saturating_sub(1);
        let mut redraw = Vec::from(b"\r\x1b[K");
        for _ in 0..up {
            redraw.extend_from_slice(b"\x1b[A\x1b[K");
        }
        redraw.push(b'\r');
        redraw.extend_from_slice(prompt);
        vt.feed(&mut rec, &redraw);
        vt.on_beat_boundary(&mut rec);
        let _ = rec.commit_beat(idx as u64 + 1);
        prev_cols = usize::from(cols);
    }
    vt.feed(&mut rec, b"\r\r\nexit\r\n");
    vt.finish(&mut rec);
    let _ = rec.commit_beat(10);

    let blanks = rec
        .logical
        .lines
        .iter()
        .filter(|l| !l.truncated && l.text.is_empty())
        .count();
    assert_eq!(blanks, 0, "unexpected blank lines: {:?}", rec.logical.lines);
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    p.seek_beat(10).unwrap();
    let view = p.compose(47, 24);
    let got: Vec<String> = th::pinot::search_pinot::dump_view_text(&view, &p.glyphs)
        .lines()
        .map(|l| l.trim_end().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    want.push("demo@laptop-work:~/backmux-dir$".to_owned());
    want.push("exit".to_owned());
    assert_eq!(got, want);
}
