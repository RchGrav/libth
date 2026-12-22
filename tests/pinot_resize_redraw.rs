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
    assert_eq!(rec.logical.scoped_count(), 101);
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

#[test]
fn erasing_inside_the_widget_preserves_its_extent(){
    let (mut vt,mut r)=setup();
    vt.feed(&mut r,b"\x1b[1B\x1b[J");
    assert_eq!(r.spatial_curr.h_spatial,3);
    assert_eq!(r.logical.scoped_count(),100);
    vt.feed(&mut r,b"input\r\nstatus\x1b[2A\r");
    assert!(r.commit_beat(1).is_none());
}

#[test]
fn resize_repaint_matches_whole_lines_with_or_without_ed3_and_inflight_bytes(){
    for clear in [b"\x1b[2J\x1b[H".as_slice(),CLEAR] {
        for chunk in [1,512]{
            let mut vt=PinotVt::new(20,40);
            let mut rec=PinotRecorder::new(20,40,Codec::Stored);
            let text=b"first\r\nsecond\r\nthird\r\n";
            vt.feed(&mut rec,&[text.as_slice(),WIDGET].concat());
            rec.commit_beat(0).unwrap();
            vt.on_resize(&mut rec,21,10);
            vt.feed(&mut rec,b"*");
            let data=[clear,BEGIN,text.as_slice(),b"next\r\n",WIDGET,END].concat();
            for part in data.chunks(chunk){vt.feed(&mut rec,part);}
            let lines:Vec<_>=rec.logical.lines.iter().map(|l|(l.text.as_str(),l.truncated)).collect();
            assert_eq!(lines,[("first",false),("second",false),("third",false),("next",false)]);
        }
    }
}

#[test]
fn returned_prompt_after_resize_can_start_a_distinct_transcript() {
    let mut vt = PinotVt::new(24, 80);
    let mut r = PinotRecorder::new(24, 80, Codec::Stored);
    vt.feed(&mut r, b"welcome\r\nbash$ \r\x1b[K\rbash$ ");
    vt.on_resize(&mut r, 24, 49);
    vt.feed(&mut r, b"\r\x1b[K\rbash$ clear\r\n\x1b[H\x1b[2J\x1b[3J01\r\n02\r\n03\r\nprompt$ ");
    vt.finish(&mut r);
    let lines:Vec<_>=r.logical.lines.iter().filter(|l|!l.truncated).map(|l|l.text.as_str()).collect();
    assert_eq!(lines,["welcome","bash$ clear","01","02","03"]);
}

#[test]
fn scroll_after_alternate_preserves_first_untouched_line() {
    let mut vt = PinotVt::new(20, 30);
    let mut r = PinotRecorder::new(20, 30, Codec::Stored);
    for i in 1..=30 {vt.feed(&mut r,format!("{i}\r\n").as_bytes());}
    vt.feed(&mut r,b"\x1b[5;14r\x1b[14;1Hregion\r\n\x1b[5;1H\x1bMreverse\x1b[r\x1b[?1049halternate");
    r.commit_beat(0).unwrap();
    vt.feed(&mut r,b"\x1b[?1049l\x1b[1;6r\x1b[6;1Htop 1\r\ntop 2\r\ntop 3\r\n\x1b[r\x1b[20;1Hend");
    vt.finish(&mut r);
    let lines:Vec<_>=r.logical.lines.iter().filter(|l|!l.truncated).map(|l|l.text.as_str()).collect();
    assert_eq!(lines[14],"15","{lines:?}");
}

#[test]
fn first_repaint_of_an_empty_transcript_graduates_new_text() {
    let mut vt = PinotVt::new(12, 20);
    let mut rec = PinotRecorder::new(12, 20, Codec::Stored);
    vt.feed(&mut rec,WIDGET);
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.logical.scoped_count(),0);
    vt.on_resize(&mut rec,12,10);
    vt.feed(&mut rec,&[CLEAR,BEGIN,b"first-reply\r\n",WIDGET,END].concat());
    assert_eq!(rec.logical.scoped_count(),1);
    assert_eq!(rec.logical.lines.last().unwrap().text,"first-reply");
    assert_eq!(rec.spatial_curr.h_spatial,3);
}
