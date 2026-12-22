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
