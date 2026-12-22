//! A PTY can rebuild its visible screen, then replay its own transcript
//! under the new geometry. Only new output belongs in recorded history.
use th::pinot::{archive::PinotArchive, player::PinotPlayer, recorder::PinotRecorder, vt::PinotVt, Codec};

const CLEAR: &[u8] = b"\x1b[2J\x1b[3J\x1b[H";
const BEGIN: &[u8] = b"\x1b[?2026h";
const END: &[u8] = b"\x1b[?2026l";
const WIDGET: &[u8] = b"rule\r\ninput\r\nstatus\x1b[2A\r";

fn setup() -> (PinotVt, PinotRecorder) {
    let mut vt = PinotVt::new(10, 20);
    let mut rec = PinotRecorder::new(10, 20, Codec::Stored);
    for i in 0..100 { vt.feed(&mut rec, format!("line{i}\r\n").as_bytes()); }
    vt.feed(&mut rec, WIDGET);
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.logical.scoped_count(), 100);
    assert_eq!(rec.spatial_curr.h_spatial, 3);
    (vt, rec)
}

fn redraw(start: usize, end: usize, clear: bool) -> Vec<u8> {
    let mut buf = vec![];
    if clear { buf.extend(CLEAR); }
    buf.extend(BEGIN);
    if !clear { buf.extend(b"\x1b[5A\r\x1b[J"); }
    for i in start..end { buf.extend(format!("line{i}\r\n").as_bytes()); }
    buf.extend(WIDGET);
    buf.extend(END);
    buf
}

#[test]
fn resize_repaint_keeps_prior_lines_and_adds_the_new_tail_once() {
    for chunk in [1, 7, 65536] {
        let (mut vt, mut rec) = setup();
        let prior = rec.logical.lines.clone();
        vt.on_resize(&mut rec, 8, 12);
        for part in redraw(95, 100, true).chunks(chunk) { vt.feed(&mut rec, part); }
        let first = rec.commit_beat(1).unwrap();
        assert_eq!(rec.logical.lines, prior);
        assert_eq!(rec.spatial_curr.h_spatial, 3);
        for part in redraw(0, 100, false).chunks(chunk) { vt.feed(&mut rec, part); }
        assert_eq!(rec.logical.lines, prior);
        assert_eq!(rec.spatial_curr.h_spatial, 3);
        assert!(rec.commit_beat(2).is_none(), "replay emitted another picture after {first:?}");
        for part in redraw(0, 101, false).chunks(chunk) { vt.feed(&mut rec, part); }
        assert_eq!(rec.logical.scoped_count(), 101);
        assert_eq!(rec.logical.lines.last().unwrap().text, "line100");
        rec.commit_beat(3).unwrap();
        vt.feed(&mut rec, &redraw(0, 101, false));
        assert!(rec.commit_beat(4).is_none());
        let mut p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
        for (beat, expected) in [(3, "line100"), (1, "line99"), (0, "line99"), (3, "line100")] {
            p.seek_beat(beat).unwrap();
            let v = p.compose(60, 8);
            let text: String = (0..v.screen.cols).map(|c| p.glyphs.resolve(v.screen.get_cell(4, c)[0])).collect();
            assert_eq!(text.trim_end(), expected);
        }
    }
}

#[test]
fn unrelated_erase_and_regular_output_still_work() {
    let (mut vt, mut rec) = setup();
    vt.on_resize(&mut rec, 8, 12);
    vt.feed(&mut rec, b"\x1b[Jnew\r\nrule\r\ninput\r\nstatus\x1b[2A\r");
    assert_eq!(rec.logical.scoped_count(), 101);
    assert_eq!(rec.logical.lines.last().unwrap().text, "new");
    vt.feed(&mut rec, b"\x1b[3J");
    assert_eq!(rec.logical.scoped_count(), 0);
}

#[test]
fn application_rewraps_old_output_then_appends_one_new_soft_wrapped_line() {
    let mut vt = PinotVt::new(12, 20);
    let mut rec = PinotRecorder::new(12, 20, Codec::Stored);
    vt.feed(&mut rec, b"first\r\nabcdefghij\r\n");
    vt.feed(&mut rec, WIDGET);
    rec.commit_beat(0).unwrap();
    vt.on_resize(&mut rec, 12, 6);
    let redraw = [CLEAR, BEGIN, b"first\r\nabcdef\r\nghij\r\nnew-output\r\n", WIDGET, END].concat();
    vt.feed(&mut rec, &redraw);
    let lines: Vec<_> = rec.logical.lines.iter().filter(|l| !l.truncated).map(|l| l.text.as_str()).collect();
    assert_eq!(lines, ["first", "abcdefghij", "new-output"]);
    assert_eq!(rec.spatial_curr.h_spatial, 3);
}

#[test]
fn growing_the_pty_never_pulls_the_recording_back_into_the_live_screen() {
    let (mut vt, mut rec) = setup();
    let live = vt.active_screen().clone();
    let prior = rec.logical.lines.clone();
    vt.on_resize(&mut rec, 25, 20);
    let grown = vt.active_screen();
    for r in 0..10 {
        for c in 0..20 { assert_eq!(grown.get_cell(r, c), live.get_cell(r, c)); }
    }
    for r in 10..25 { assert!(grown.row_is_blank(r)); }
    assert_eq!(rec.logical.lines, prior);
    vt.feed(&mut rec, &redraw(78, 100, true));
    assert!(!vt.active_screen().row_is_blank(24));
    assert_eq!(rec.logical.lines, prior);
}

#[test]
fn nearest_three_rows_win_even_when_an_older_match_is_longer() {
    let (mut vt, mut rec) = setup();
    vt.on_resize(&mut rec, 24, 12);
    let text = b"line95\r\nline96\r\nline97\r\nline98\r\nline99\r\ngap\r\nline97\r\nline98\r\nline99\r\nnew\r\n";
    vt.feed(&mut rec, &[CLEAR, BEGIN, text, WIDGET, END].concat());
    assert_eq!(rec.logical.scoped_count(), 101);
    assert_eq!(rec.logical.lines.last().unwrap().text, "new");
}

#[test]
fn two_matching_rows_do_not_establish_the_boundary() {
    let (mut vt, mut rec) = setup();
    vt.on_resize(&mut rec, 24, 12);
    let prior = rec.logical.lines.clone();
    vt.feed(&mut rec, &[CLEAR, BEGIN, b"line98\r\nline99\r\nold\r\n", WIDGET, END].concat());
    assert_eq!(rec.logical.lines, prior);
}
