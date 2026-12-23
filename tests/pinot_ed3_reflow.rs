//! Regression tests for non-destructive `ED 3` scrollback reflow, bare `clear`,
//! raw-PTY (`ONLCR = 0`) bare `\n + CUB` indentation preservation, and single-packet
//! `SUBBEAT_RUN_FLAG` (`0x80`) progressive overstrikes.
use th::pinot::{
    archive::PinotArchive,
    block::BeatOp,
    player::PinotPlayer,
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec, Speed, Tick,
};

const SUBBEAT_RUN_FLAG: u8 = 0x80;

fn active_lines(p: &PinotPlayer) -> Vec<String> {
    (0..p.logical_head as usize)
        .filter_map(|id| p.get_line(id))
        .filter(|l| !l.truncated)
        .map(|l| l.text.clone())
        .collect()
}

#[test]
fn ed3_full_session_resize_reflow_reverses_byte_for_byte() {
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let div_80 = "─".repeat(80);
    let div_160 = "─".repeat(160);

    let mut initial = Vec::new();
    initial.push(div_80.clone());
    for i in 0..20 {
        initial.push(format!("  prefix line {i:02} stays unchanged across resize"));
    }
    initial.push("  word wrap paragraph part one that was split at column eighty".to_owned());
    initial.push("  continuation words moved up when terminal widened".to_owned());
    initial.push(div_80.clone());
    for line in &initial {
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();

    let mut widened = Vec::new();
    widened.push(div_160.clone());
    for i in 0..20 {
        widened.push(format!("  prefix line {i:02} stays unchanged across resize"));
    }
    widened.push(
        "  word wrap paragraph part one that was split at column eighty continuation words moved up when terminal widened"
            .to_owned(),
    );
    widened.push(div_160.clone());
    widened.push("  new trailing reply after widen".to_owned());

    vt.on_resize(&mut rec, 24, 160);
    let mut repaint = Vec::new();
    repaint.extend_from_slice(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h");
    for line in &widened {
        repaint.extend_from_slice(format!("{line}\r\n").as_bytes());
    }
    repaint.extend_from_slice(b"\x1b[?2026l");
    vt.feed(&mut rec, &repaint);
    let b1 = rec.commit_beat(1).expect("reflow must commit beat 1");

    assert!(
        !b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalTruncate { .. })),
        "ED 3 reflow must never emit LogicalTruncate"
    );
    assert!(
        b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { .. })),
        "expected BeatOp::LogicalReflow in {:?}",
        b1.ops
    );
    // Unchanged interior prefix lines (`prefix line 00..19`) must not be encoded.
    let mut enc = Vec::new();
    b1.encode(&mut enc);
    assert!(
        !String::from_utf8_lossy(&enc).contains("stays unchanged across resize"),
        "unchanged prefix lines must cost 0 B in LogicalReflow"
    );

    let encoded = rec.finish().encode().unwrap();
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        std::process::Command::new("node")
            .args(["web/check_timeline.js", "reflow", &hex])
            .status()
            .unwrap()
            .success(),
        "JS reflow parity failed"
    );
    let archive = PinotArchive::decode(&encoded).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(1).unwrap();
    assert_eq!(active_lines(&p), widened);
    p.step_to(Tick::from_beat(0)).unwrap();
    assert_eq!(active_lines(&p), initial);
    p.seek_beat(0).unwrap();
    assert_eq!(active_lines(&p), initial);
    p.seek_beat(1).unwrap();
    assert_eq!(active_lines(&p), widened);
}

#[test]
fn bare_clear_preserves_history_and_resumes_tail_append() {
    let mut vt = PinotVt::new(10, 40);
    let mut rec = PinotRecorder::new(10, 40, Codec::Stored);
    vt.feed(&mut rec, b"alpha\r\nbeta\r\ngamma\r\n");
    rec.commit_beat(0).unwrap();

    vt.feed(&mut rec, b"\x1b[H\x1b[2J\x1b[3J");
    vt.release_clear_hold(&mut rec);
    let _ = rec.commit_beat(1);

    vt.feed(&mut rec, b"delta\r\n");
    rec.commit_beat(2).unwrap();

    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(2).unwrap();
    assert_eq!(active_lines(&p), ["alpha", "beta", "gamma", "delta"]);
}

#[test]
fn raw_pty_bare_lf_with_cub_preserves_leading_indentation() {
    let mut vt = PinotVt::new(10, 60);
    let mut rec = PinotRecorder::new(10, 60, Codec::Stored);
    vt.feed(
        &mut rec,
        "     Antigravity CLI 1.6.1             \n\x1b[34D▀▄▀▄\r\n".as_bytes(),
    );
    rec.commit_beat(0).unwrap();
    let archive = PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.seek_beat(0).unwrap();
    let lines = active_lines(&p);
    assert_eq!(lines[0], "     Antigravity CLI 1.6.1             ");
    assert_eq!(lines[1], "     ▀▄▀▄");
}

#[test]
fn subbeat_run_flag_encodes_40_char_initial_run_in_one_packet() {
    let mut vt = PinotVt::new(6, 60);
    let mut rec = PinotRecorder::new(6, 60, Codec::Stored);
    let line = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    vt.feed(&mut rec, format!("{line}\rXYZ\r\n").as_bytes());
    let b0 = rec.commit_beat(0).unwrap();

    let run_entries: Vec<_> = b0
        .ops
        .iter()
        .filter_map(|op| match op {
            BeatOp::SubBeat(g) => Some(g),
            _ => None,
        })
        .flatten()
        .filter(|e| (e.subtick & SUBBEAT_RUN_FLAG) != 0)
        .collect();
    assert_eq!(
        run_entries.len(),
        1,
        "expected exactly 1 SUBBEAT_RUN_FLAG packet for the 39-char tail run, got {run_entries:?}"
    );

    let encoded = rec.finish().encode().unwrap();
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        std::process::Command::new("node")
            .args(["web/check_timeline.js", "subbeat_run", &hex])
            .status()
            .unwrap()
            .success(),
        "JS subbeat_run parity failed"
    );
    let archive = PinotArchive::decode(&encoded).unwrap();
    let mut p = PinotPlayer::from_archive(archive);
    p.speed = Speed::from_shift(-7).unwrap();
    let mut seen_widths = Vec::new();
    for t in 0..64 {
        p.step_to(Tick::new(0, t)).unwrap();
        let v = p.compose_native();
        let text: String = (0..40)
            .map(|c| p.glyphs.resolve(v.screen.get_cell(0, c)[0]))
            .collect();
        if text.starts_with('a') && seen_widths.last() != Some(&text.len()) {
            seen_widths.push(text.len());
        }
    }
    assert!(
        seen_widths.len() >= 10,
        "progressive peeling should expose intermediate prefixes, got {seen_widths:?}"
    );
    assert_eq!(seen_widths.first(), Some(&1));
    assert_eq!(seen_widths.last(), Some(&40));
}

#[test]
fn live_seek_unwinds_length_changing_reflow_with_trailing_lines() {
    use th::pinot::{block::BeatRecord, live_seek::seek_recorder_tick};
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let initial = vec![
        "word wrap paragraph part one that was split at column eighty".to_owned(),
        "continuation words moved up when terminal widened".to_owned(),
        "TAIL_AFTER".to_owned(),
    ];
    for line in &initial {
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
    }
    rec.commit_beat(0).unwrap();

    vt.on_resize(&mut rec, 24, 160);
    vt.feed(
        &mut rec,
        b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hword wrap paragraph part one that was split at column eighty continuation words moved up when terminal widened\r\nTAIL_AFTER\r\nPOST_RESIZE\r\n\x1b[?2026l",
    );
    let b1 = rec.commit_beat(1).unwrap();
    assert!(b1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { .. })));

    let sf = seek_recorder_tick(&rec, Tick::from_beat(0)).unwrap();
    let (kf, _) = BeatRecord::decode(&sf.frame_bytes, 0).unwrap();
    let mut live_p = PinotPlayer::from_archive(PinotArchive::new(24, 80, Codec::Stored));
    live_p.apply_forward(&kf).unwrap();

    let mut arch_p = PinotPlayer::from_archive(PinotArchive::decode(&rec.finish().encode().unwrap()).unwrap());
    arch_p.seek_beat(0).unwrap();
    assert_eq!(active_lines(&live_p), initial);
    assert_eq!(active_lines(&live_p), active_lines(&arch_p));
}

#[test]
fn debounced_ed3_two_stage_agy_resize_deduplicates_full_transcript() {
    let mut vt = PinotVt::new(24, 120);
    let mut rec = PinotRecorder::new(24, 120, Codec::Stored);
    let div_120 = "─".repeat(120);
    let div_80 = "─".repeat(80);
    let mut lines = vec![div_120.clone()];
    for i in 0..498 {
        lines.push(format!("  transcript row {i:03} unchanged across resize"));
    }
    lines.push(div_120.clone());
    for l in &lines {
        vt.feed(&mut rec, format!("{l}\r\n").as_bytes());
    }
    vt.feed(&mut rec, b"rule\r\ninput\r\nstatus\x1b[2A\r");
    rec.commit_beat(0).unwrap();
    assert_eq!(rec.logical.scoped_count(), 500);

    // Stage 1: resize + fast tail repaint (leaves repaint Idle).
    vt.on_resize(&mut rec, 24, 80);
    vt.feed(
        &mut rec,
        b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h  transcript row 495 unchanged across resize\r\n  transcript row 496 unchanged across resize\r\n  transcript row 497 unchanged across resize\r\n\x1b[?2026l",
    );
    rec.commit_beat(1).unwrap();
    for b in 2..6 {
        vt.on_beat_boundary(&mut rec);
        let _ = rec.commit_beat(b);
    }

    // Stage 2: 5 beats later, NO new on_resize: ED 3 + 1-line status prelude + full 500-line dump.
    vt.feed(&mut rec, b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h? for shortcuts auto\x1b[?2026l");
    rec.commit_beat(6).unwrap();
    let mut full = Vec::from(b"\x1b[?2026h".as_slice());
    full.extend_from_slice(format!("{div_80}\r\n").as_bytes());
    for i in 0..498 {
        full.extend_from_slice(format!("  transcript row {i:03} unchanged across resize\r\n").as_bytes());
    }
    full.extend_from_slice(format!("{div_80}\r\nrule\r\ninput\r\nstatus\x1b[2A\r\x1b[?2026l").as_bytes());
    vt.feed(&mut rec, &full);
    vt.finish(&mut rec);
    let _ = rec.commit_beat(7);

    let active: Vec<_> = rec
        .logical
        .lines
        .iter()
        .filter(|l| !l.truncated)
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(active.len(), 500, "debounced two-stage ED 3 duplicated transcript rows");
    assert_eq!(active[1], "  transcript row 000 unchanged across resize");
    assert_eq!(active[498], "  transcript row 497 unchanged across resize");
}

#[test]
fn compose_preserves_bottom_tail_when_viewport_shorter_than_spatial_band() {
    use th::pinot::{compose::compose_viewport, glyphs::GlyphTable, layers::{CursorState, Screen, SpatialState}, logical::{LineRecord, LogicalArena}};
    let mut logical = LogicalArena::default();
    logical.append(LineRecord::plain("LOG_A", true));
    logical.append(LineRecord::plain("LOG_B", true));
    let mut glyphs = GlyphTable::new();
    let mut spatial = SpatialState::new(20, 12);
    spatial.h_spatial = 20;
    spatial.grid = Screen::new(20, 12);
    for r in 0..20u16 {
        let label = format!("ROW_{r:02}");
        for (c, ch) in label.chars().enumerate() {
            let gid = glyphs.intern(&ch.to_string());
            spatial.grid.set_cell(r, c as u16, [gid, 0, 0, 0, 0, 0]);
        }
    }
    spatial.cursor = CursorState::Spatial { row: 19, col: 2, flags: 1 };
    let row_text = |v: &th::pinot::compose::ComposedView, g: &GlyphTable, y: u16| -> String {
        (0..v.screen.cols).map(|c| g.resolve(v.screen.get_cell(y, c)[0])).collect::<String>().trim_end().to_owned()
    };

    // At scroll_up=0, bottom 8 spatial rows (ROW_12..ROW_19) must be visible with cursor on screen row 7.
    let v0 = compose_viewport(&logical, 2, 5, &spatial, &mut glyphs, 12, 8, 0, 0);
    assert_eq!(row_text(&v0, &glyphs, 0), "ROW_12");
    assert_eq!(row_text(&v0, &glyphs, 7), "ROW_19");
    assert_eq!((v0.cursor_row, v0.cursor_col, v0.cursor_flags), (7, 2, 1));

    // Scrolling up 12 shows ROW_00..ROW_07; scrolling up 14 brings LOG_A, LOG_B above ROW_00..ROW_05.
    let v12 = compose_viewport(&logical, 2, 5, &spatial, &mut glyphs, 12, 8, 12, 0);
    assert_eq!(row_text(&v12, &glyphs, 0), "ROW_00");
    assert_eq!(v12.cursor_flags, 0);
    let v14 = compose_viewport(&logical, 2, 5, &spatial, &mut glyphs, 12, 8, 14, 0);
    assert_eq!(row_text(&v14, &glyphs, 0), "LOG_A");
    assert_eq!(row_text(&v14, &glyphs, 1), "LOG_B");
    assert_eq!(row_text(&v14, &glyphs, 2), "ROW_00");
}

#[test]
fn pre_shell_history_multi_prelude_multi_resize_preserves_styles_and_uses_f1() {
    let mut vt = PinotVt::new(24, 60);
    let mut rec = PinotRecorder::new(24, 60, Codec::Stored);

    // 1. Pre-application shell history (must survive untouched across all ED 3 replays!).
    vt.feed(
        &mut rec,
        b"\x1b[1;36mBACKMUX SHELL BANNER\x1b[0m\r\nuser@host:~/proj$ my-tui --chat\r\n",
    );
    // 2. Application banner + 10 unchanged lines (> 128 B so 0xF1 Extended Skip triggers)
    //    + styled wrapped paragraph + styled horizontal rule + 3-row inline widget.
    let mut app_60 = Vec::new();
    app_60.push("\x1b[1;35m=== Generic Chat TUI v1.0 ===\x1b[0m".to_owned());
    for i in 0..10 {
        app_60.push(format!("  unchanged code block line {i:02} with steady ASCII payload"));
    }
    app_60.push("  \x1b[32malpha\x1b[0m \x1b[1;33mbravo\x1b[0m charlie delta echo foxtrot".to_owned());
    app_60.push("  \x1b[34mgolf\x1b[0m hotel \x1b[4;31mindia\x1b[0m.".to_owned());
    app_60.push(format!("\x1b[90m{}\x1b[0m", "─".repeat(60)));
    for l in &app_60 {
        vt.feed(&mut rec, format!("{l}\r\n").as_bytes());
    }
    vt.feed(&mut rec, b"rule\r\n> \r\nstatus\x1b[2A\r");
    rec.commit_beat(0).unwrap();
    let beat0_lines = rec.logical.lines.clone();
    assert_eq!(beat0_lines.len(), 2 + app_60.len());

    // 3. Resize #1 (60 -> 120 cols) with TWO visible-only ?2026h preludes before full ED 3 dump
    //    (exercising both CSI H and relative CUU-to-row-0 inside ?2026h, matching real TUIs).
    vt.on_resize(&mut rec, 24, 120);
    vt.feed(&mut rec, b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026hresizing status...\x1b[?2026l");
    vt.feed(
        &mut rec,
        b"\x1b[?2026h\x1b[H\x1b[2Jpreview row A\r\npreview row B\r\npreview row C\r\nrule\r\n> \r\nstatus\x1b[2A\r\x1b[?2026l",
    );
    let mut app_120 = Vec::new();
    app_120.push("\x1b[1;35m=== Generic Chat TUI v1.0 ===\x1b[0m".to_owned());
    for i in 0..10 {
        app_120.push(format!("  unchanged code block line {i:02} with steady ASCII payload"));
    }
    app_120.push(
        "  \x1b[32malpha\x1b[0m \x1b[1;33mbravo\x1b[0m charlie delta echo foxtrot \x1b[34mgolf\x1b[0m hotel \x1b[4;31mindia\x1b[0m."
            .to_owned(),
    );
    app_120.push(format!("\x1b[90m{}\x1b[0m", "─".repeat(120)));
    app_120.push("  \x1b[36mnew reply added at width 120\x1b[0m".to_owned());
    let mut dump1 = Vec::from(b"\x1b[?2026h\r\x1b[3A\x1b[J".as_slice());
    for l in &app_120 {
        dump1.extend_from_slice(format!("{l}\r\n").as_bytes());
    }
    dump1.extend_from_slice(b"rule\r\n> \r\nstatus\x1b[2A\r\x1b[?2026l");
    vt.feed(&mut rec, &dump1);
    let b1 = rec.commit_beat(1).unwrap();
    let beat1_lines = rec.logical.lines.clone();
    assert_eq!(beat1_lines.len(), 2 + app_120.len(), "no duplicate lines in PNLG");

    // Verify 0xF1 Extended Skip is used in the reflow stream and 0 duplicate text.
    let mut b1_bytes = Vec::new();
    b1.encode(&mut b1_bytes);
    assert!(
        !String::from_utf8_lossy(&b1_bytes).contains("steady ASCII payload"),
        "unchanged lines must be skipped via 0xF1, not re-encoded"
    );

    // 4. Same-width height resize (rows 24 -> 30, cols stays 120) + ED 3 replay -> 0 LogicalReflow ops!
    vt.on_resize(&mut rec, 30, 120);
    let mut same_w = Vec::from(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h".as_slice());
    for l in &app_120 {
        same_w.extend_from_slice(format!("{l}\r\n").as_bytes());
    }
    same_w.extend_from_slice(b"rule\r\n> \r\nstatus\x1b[2A\r\x1b[?2026l");
    vt.feed(&mut rec, &same_w);
    let b2 = rec.commit_beat(2).unwrap();
    assert!(
        !b2.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { .. })),
        "same-width ED 3 replay must emit 0 LogicalReflow ops: {:?}",
        b2.ops
    );

    // 5. Resize #2 back to 60 cols + another new line.
    vt.on_resize(&mut rec, 30, 60);
    let mut dump2 = Vec::from(b"\x1b[2J\x1b[3J\x1b[H\x1b[?2026h".as_slice());
    for l in &app_60 {
        dump2.extend_from_slice(format!("{l}\r\n").as_bytes());
    }
    dump2.extend_from_slice(
        b"  \x1b[36mnew reply added at width 120\x1b[0m\r\n  final narrow tail\r\nrule\r\n> \r\nstatus\x1b[2A\r\x1b[?2026l",
    );
    vt.feed(&mut rec, &dump2);
    rec.commit_beat(3).unwrap();
    let beat3_lines = rec.logical.lines.clone();
    assert_eq!(beat3_lines.len(), 2 + app_60.len() + 2);

    // 6. Verify fresh & warm seeks across all beats restore exact text AND exact StyleSpans!
    let encoded = rec.finish().encode().unwrap();
    let snap = |p: &PinotPlayer| -> Vec<(String, Vec<_>)> {
        (0..p.logical_head as usize)
            .filter_map(|id| p.get_line(id))
            .filter(|l| !l.truncated)
            .map(|l| (l.text.clone(), l.spans.clone()))
            .collect()
    };
    let want0: Vec<_> = beat0_lines.iter().map(|l| (l.text.clone(), l.spans.clone())).collect();
    let want1: Vec<_> = beat1_lines.iter().map(|l| (l.text.clone(), l.spans.clone())).collect();
    let want3: Vec<_> = beat3_lines.iter().map(|l| (l.text.clone(), l.spans.clone())).collect();

    for &(beat, want) in &[(1u64, &want1), (0, &want0), (3, &want3), (2, &want1), (0, &want0), (1, &want1)] {
        let mut fresh = PinotPlayer::from_archive(PinotArchive::decode(&encoded).unwrap());
        fresh.seek_beat(beat).unwrap();
        assert_eq!(&snap(&fresh), want, "fresh seek mismatch at beat {beat}");
    }
    let mut warm = PinotPlayer::from_archive(PinotArchive::decode(&encoded).unwrap());
    for &(beat, want) in &[(3u64, &want3), (1, &want1), (0, &want0), (2, &want1), (3, &want3)] {
        warm.seek_beat(beat).unwrap();
        assert_eq!(&snap(&warm), want, "warm seek mismatch at beat {beat}");
    }
    let hex: String = encoded.iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        std::process::Command::new("node")
            .args(["web/check_timeline.js", "multi_reflow", &hex])
            .status()
            .unwrap()
            .success(),
        "JS multi_reflow parity failed"
    );
}
