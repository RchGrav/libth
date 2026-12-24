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

#[test]
fn responsive_banner_narrow_resize_across_40_beats_does_not_duplicate_scrollback() {
    let mut vt = PinotVt::new(68, 252);
    let mut rec = PinotRecorder::new(68, 252, Codec::Stored);
    let wide_banner = [
        "      ▄▄▀▀▄▄        Antigravity CLI 1.6.3 (wide desktop banner line 1)",
        "    ▄▀      ▀▄      Workspace: /home/rich/backmux",
        "   █  ▄▄▄▄▄▄  █     Model: Orchestrator · Gemini Carbon · high",
        "   █  ▀▀▀▀▀▀  █     Session: scarlet_saber",
        "    ▀▄      ▄▀      Mode: Interactive PTY",
        "      ▀▀▄▄▀▀        Ready.",
    ];
    let narrow_banner = [
        " ▄▀▀▄ ",
        " █  █ ",
        " ▀▄▄▀ ",
        " AGY 1.6.3",
        " narrow",
        " header",
        " line 7",
        " line 8",
        " line 9",
        " Ready.",
    ];
    let mut body = Vec::new();
    for i in 0..200 {
        body.push(format!(
            "  Message {i:03}: event-driven DEC mode 2026 holds synchronized updates across resize dumps without duplicating scrollback history."
        ));
    }
    for l in wide_banner { vt.feed(&mut rec, format!("{l}\r\n").as_bytes()); }
    for l in &body { vt.feed(&mut rec, format!("{l}\r\n").as_bytes()); }
    vt.feed(&mut rec, WIDGET);
    rec.commit_beat(0).unwrap();
    let initial_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();

    // Narrow 252 -> 43 with completely reformatted 10-line header, streamed across 40 beats inside ?2026h..l.
    vt.on_resize(&mut rec, 28, 43);
    vt.feed(&mut rec, b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hstatus\x1b[?2026l");
    let mut narrow_stream = Vec::from(BEGIN);
    for l in narrow_banner { narrow_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    for l in &body { narrow_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    narrow_stream.extend_from_slice(WIDGET);
    let chunk_size = narrow_stream.len().div_ceil(40);
    for (idx, chunk) in narrow_stream.chunks(chunk_size).enumerate() {
        vt.feed(&mut rec, chunk);
        assert!(!vt.on_beat_boundary(&mut rec), "chunk {idx} inside open ?2026h must not leak beat");
        assert!(vt.sync_held());
    }
    vt.feed(&mut rec, END);
    assert!(!vt.sync_held());
    assert!(vt.on_beat_boundary(&mut rec));
    rec.commit_beat(41).unwrap();
    let narrow_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
    assert!(narrow_count <= initial_count + 8, "narrow resize duplicated scrollback: {initial_count} -> {narrow_count}");

    // Widen 43 -> 252 back to the wide banner.
    vt.on_resize(&mut rec, 68, 252);
    let mut wide_stream = Vec::from(CLEAR);
    wide_stream.extend_from_slice(BEGIN);
    for l in wide_banner { wide_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    for l in &body { wide_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    wide_stream.extend_from_slice(WIDGET);
    wide_stream.extend_from_slice(END);
    vt.feed(&mut rec, &wide_stream);
    rec.commit_beat(42).unwrap();
    let final_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
    assert_eq!(final_count, initial_count, "252 -> 43 -> 252 changed line count: {initial_count} -> {final_count}");

    let encoded = rec.finish().encode().unwrap();
    assert!(encoded.len() < 30_000, "archive bloated across banner resize: {} bytes", encoded.len());
    let mut p = PinotPlayer::from_archive(PinotArchive::decode(&encoded).unwrap());
    let has_line = |pl: &PinotPlayer, needle: &str| {
        (0..pl.logical_head as usize).any(|id| {
            pl.line_overlay
                .get(&id)
                .or_else(|| pl.archive.logical.lines.get(id))
                .is_some_and(|l| !l.truncated && l.text.contains(needle))
        })
    };
    p.seek_beat(42).unwrap();
    assert!(has_line(&p, "Message 199"));
    p.seek_beat(0).unwrap();
    assert!(has_line(&p, "Message 000"));
}

#[test]
fn full_viewport_cuu_repaint_from_idle_never_locks_full_screen_spatial() {
    let mut vt = PinotVt::new(25, 80);
    let mut rec = PinotRecorder::new(25, 80, Codec::Stored);
    let rule = "─".repeat(80);
    for i in 0..50 {
        vt.feed(&mut rec, format!("transcript line {i:02}\r\n").as_bytes());
    }
    // 5-row framed chatbox: spinner/status, top rule, prompt, bottom rule, footer.
    let box_frame = format!(
        "⠋ Thinking...\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C"
    );
    vt.feed(&mut rec, box_frame.as_bytes());
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 5);
    assert_eq!(rec.logical.scoped_count(), 50);

    // Spinner write puts repaint machine back in Idle (via Repaint::printed()).
    vt.feed(&mut rec, b"\x1b[?2026h\r\x1b[2A\xe2\xa3\xaf Working...\n\n\x1b[2C\x1b[?2026l");
    rec.commit_beat(1).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 5);

    // Full-viewport synchronized update jumping to row 0 (CUP/CUU) repainting transcript + 1 new line + chatbox.
    let mut full = Vec::from(BEGIN);
    full.extend_from_slice(b"\r\x1b[22A");
    for i in 31..51 {
        full.extend_from_slice(format!("transcript line {i:02}\x1b[K\r\n").as_bytes());
    }
    full.extend_from_slice(format!("⠙ Working...\x1b[K\r\n{rule}\r\n> \x1b[K\r\n{rule}\r\nesc to cancel\x1b[K\x1b[2A\r\x1b[2C").as_bytes());
    full.extend_from_slice(END);
    vt.feed(&mut rec, &full);
    rec.commit_beat(2).unwrap();
    assert!(
        rec.spatial_curr.h_spatial <= 7 && rec.spatial_curr.h_spatial >= 5,
        "full-viewport CUU poisoned h_spatial to {}",
        rec.spatial_curr.h_spatial
    );
    assert_eq!(rec.logical.scoped_count(), 51, "expected 1 new transcript line appended once");
    assert_eq!(rec.logical.lines.last().unwrap().text, "transcript line 50");

    // Subsequent normal spinner tick keeps chatline height tight.
    vt.feed(&mut rec, b"\x1b[?2026h\r\x1b[2A\xe2\xa3\xbe Done\n\n\x1b[2C\x1b[?2026l");
    rec.commit_beat(3).unwrap();
    assert_eq!(rec.spatial_curr.h_spatial, 5);
}

#[test]
fn wrapped_bottom_chatline_grows_dynamically_and_never_emits_to_scrollback() {
    let mut vt = PinotVt::new(20, 40);
    let mut rec = PinotRecorder::new(20, 40, Codec::Stored);
    let rule = "─".repeat(40);
    for i in 0..30 {
        vt.feed(&mut rec, format!("history {i:02}\r\n").as_bytes());
    }
    vt.feed(
        &mut rec,
        format!("⠋ Ready\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C").as_bytes(),
    );
    rec.commit_beat(0).unwrap();
    let base_count = rec.logical.scoped_count();
    assert_eq!(base_count, 30);
    assert_eq!(rec.spatial_curr.h_spatial, 5);

    // Grow wrapped prompt from 1 -> 2 -> 3 -> 4 lines (chatbox 5 -> 6 -> 7 -> 8 rows).
    let mut beat = 1u64;
    for extra in 1..=3usize {
        let up = if extra == 1 { 2 } else { extra };
        let mut frame = Vec::from(BEGIN);
        frame.extend_from_slice(format!("\r\x1b[{up}A\x1b[J{rule}\r\n> first wrapped line").as_bytes());
        for w in 1..=extra {
            frame.extend_from_slice(format!("\r\n  wrapped continuation {w}").as_bytes());
        }
        frame.extend_from_slice(format!("\r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[4C").as_bytes());
        frame.extend_from_slice(END);
        vt.feed(&mut rec, &frame);
        rec.commit_beat(beat).unwrap();
        beat += 1;
        assert_eq!(
            rec.logical.scoped_count(),
            base_count,
            "wrapped prompt leaked into scrollback at extra={extra}"
        );
        assert_eq!(rec.spatial_curr.h_spatial, (4 + extra as u16).max(5));
    }

    // In-place clear at row 13 keeps rows 13..=19 spatial (h_spatial = 7) so row 13..14 never leak.
    let clear_box = format!(
        "\x1b[?2026h\r\x1b[4A\x1b[J{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C\x1b[?2026l"
    );
    vt.feed(&mut rec, clear_box.as_bytes());
    rec.commit_beat(beat).unwrap();
    beat += 1;
    assert_eq!(rec.logical.scoped_count(), base_count);
    assert_eq!(rec.spatial_curr.h_spatial, 7);

    // Submitting 2 transcript lines pushes the 5-row chatbox back to rows 15..=19;
    // the next widget tick graduates the 2 transcript lines and shrinks h_spatial to 5.
    let submit = format!(
        "\x1b[?2026h\r\x1b[1A\x1b[J> submitted\r\nreply\r\n⠋ Working...\r\n{rule}\r\n> \r\n{rule}\r\nesc to cancel\x1b[2A\r\x1b[2C\x1b[?2026l"
    );
    vt.feed(&mut rec, submit.as_bytes());
    rec.commit_beat(beat).unwrap();
    beat += 1;
    vt.feed(
        &mut rec,
        b"\x1b[?2026h\r\x1b[2A\xe2\xa0\x99 Working...\n\n\x1b[2C\x1b[?2026l",
    );
    rec.commit_beat(beat).unwrap();
    assert_eq!(rec.logical.scoped_count(), base_count + 2);
    assert_eq!(rec.spatial_curr.h_spatial, 5);
}

#[test]
fn pre_shell_prefix_above_responsive_banner_anchors_without_duplicating_scrollback() {
    let mut vt = PinotVt::new(68, 252);
    let mut rec = PinotRecorder::new(68, 252, Codec::Stored);
    for i in 0..60 {
        vt.feed(&mut rec, format!("shell-prefix-{i:02}: launching session picker\r\n").as_bytes());
    }
    let wide_banner = [
        "      ▄▄▀▀▄▄        Antigravity CLI 1.6.3 (wide desktop banner line 1)",
        "    ▄▀      ▀▄      Workspace: /home/rich/backmux",
        "   █  ▄▄▄▄▄▄  █     Model: Orchestrator · Gemini Carbon · high",
        "   █  ▀▀▀▀▀▀  █     Session: scarlet_saber",
        "    ▀▄      ▄▀      Mode: Interactive PTY",
        "      ▀▀▄▄▀▀        Ready.",
    ];
    let narrow_banner = [
        " ▄▀▀▄ ",
        " █  █ ",
        " ▀▄▄▀ ",
        " AGY 1.6.3",
        " narrow",
        " header",
        " line 7",
        " line 8",
        " line 9",
        " Ready.",
    ];
    let mut body = Vec::new();
    for i in 0..200 {
        body.push(format!(
            "  Message {i:03}: pre-shell prefix above responsive banner anchors without duplicating scrollback."
        ));
    }
    for l in wide_banner { vt.feed(&mut rec, format!("{l}\r\n").as_bytes()); }
    for l in &body { vt.feed(&mut rec, format!("{l}\r\n").as_bytes()); }
    vt.feed(&mut rec, WIDGET);
    rec.commit_beat(0).unwrap();
    let initial_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();

    vt.on_resize(&mut rec, 28, 43);
    let mut narrow_stream = Vec::from(CLEAR);
    narrow_stream.extend_from_slice(BEGIN);
    for l in narrow_banner { narrow_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    for l in &body { narrow_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    narrow_stream.extend_from_slice(WIDGET);
    narrow_stream.extend_from_slice(END);
    vt.feed(&mut rec, &narrow_stream);
    rec.commit_beat(1).unwrap();
    let narrow_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
    assert!(
        narrow_count <= initial_count + 8,
        "narrow resize with 60-line shell prefix duplicated scrollback: {initial_count} -> {narrow_count}"
    );
    assert!(rec.logical.lines.iter().any(|l| !l.truncated && l.text.contains("shell-prefix-00")));
    assert!(rec.logical.lines.iter().any(|l| !l.truncated && l.text.contains("shell-prefix-59")));

    vt.on_resize(&mut rec, 68, 252);
    let mut wide_stream = Vec::from(CLEAR);
    wide_stream.extend_from_slice(BEGIN);
    for l in wide_banner { wide_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    for l in &body { wide_stream.extend_from_slice(format!("{l}\r\n").as_bytes()); }
    wide_stream.extend_from_slice(WIDGET);
    wide_stream.extend_from_slice(END);
    vt.feed(&mut rec, &wide_stream);
    rec.commit_beat(2).unwrap();
    let final_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
    assert!(
        final_count <= initial_count + 8,
        "wide resize with 60-line shell prefix duplicated scrollback: {initial_count} -> {final_count}"
    );
}
