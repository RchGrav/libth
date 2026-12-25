use std::ffi::CString;
use th::pinot::{
    chunks,
    layers::spatial_flags,
    mouse::{MouseButton, MouseEvent, MouseKind},
    mouse_spline::{project_y, PinotMouseTimeline},
    recorder::PinotRecorder,
    vt::PinotVt,
    Codec, BEAT_NS,
};

fn send_ed3_frame(vt: &mut PinotVt, rec: &mut PinotRecorder, cols: usize, lines: &[String]) {
    let rule = "─".repeat(cols);
    let mut out = String::from("\x1b[?2026h\x1b[3J\x1b[H\x1b[2J");
    for l in lines {
        out.push_str(l);
        out.push_str("\r\n");
    }
    out.push_str(&format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nesc\x1b[2A\r\x1b[2C\x1b[?2026l"));
    vt.feed(rec, out.as_bytes());
}

#[test]
fn live_chunks_preserve_thalt_slots_0_1_and_2() {
    let tmp = std::env::temp_dir().join(format!("pinot-thalt-chunks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let origin = 1_000_000_000u64;
    let session_dir = tmp.join(format!("{origin:016x}"));
    std::fs::create_dir_all(&session_dir).unwrap();

    let mut vt = PinotVt::new(16, 60);
    let mut rec = PinotRecorder::new(16, 60, Codec::Stored);
    let mut w = chunks::ChunkWriter::new(&session_dir, origin).unwrap();

    let base: Vec<String> = (0..18).map(|i| format!("slot0 line {i:02}")).collect();
    let mut slot1: Vec<String> = Vec::new();
    for i in 0..18 {
        slot1.push(format!("slot0 line {i:02}"));
        slot1.push(format!("  SLOT1_DETAIL_{i:02}"));
    }
    let mut slot2: Vec<String> = Vec::new();
    for i in 0..18 {
        slot2.push(format!("slot0 line {i:02}"));
        slot2.push(format!("  SLOT2_EXTRA_{i:02}"));
        slot2.push(format!("  SLOT2_SUB_{i:02}"));
    }

    for (beat, lines) in [(0u64, &base), (1, &slot1), (2, &slot2), (3, &slot1)] {
        send_ed3_frame(&mut vt, &mut rec, 60, lines);
        let frame = rec.commit_beat(beat).unwrap();
        w.append(&rec, &frame).unwrap();
    }
    w.seal().unwrap();

    let cpath = CString::new(tmp.to_str().unwrap()).unwrap();
    unsafe {
        let mut play = std::ptr::null_mut();
        assert_eq!(th::ffi_rec::th_play_open(cpath.as_ptr(), &mut play), 0);
        let mut st = std::ptr::null_mut();
        assert_eq!(th::ffi::th_state_create(&mut st, 1, 1), 0);
        for (beat, needle) in [
            (0u64, "slot0 line 17"),
            (1u64, "SLOT1_DETAIL_17"),
            (2u64, "SLOT2_SUB_17"),
            (3u64, "SLOT1_DETAIL_17"),
        ] {
            assert_eq!(th::ffi_rec::th_play_seek(play, origin + beat * BEAT_NS, false), 0);
            assert_eq!(th::ffi_rec::th_play_fill_view(play, st, 16, 60), 0);
            let mut text = String::new();
            for r in 0..16u32 {
                for c in 0..60u32 {
                    let mut cell: th::ffi::th_cell = std::mem::zeroed();
                    if th::ffi::th_state_get_cell(st, 0, r, c, &mut cell) == 0
                        && !cell.utf8.is_null()
                        && cell.utf8_len > 0
                    {
                        let bytes =
                            std::slice::from_raw_parts(cell.utf8.cast::<u8>(), cell.utf8_len as usize);
                        text.push_str(&String::from_utf8_lossy(bytes));
                    } else {
                        text.push(' ');
                    }
                }
                text.push('\n');
            }
            assert!(text.contains(needle), "beat {beat} missing {needle}:\n{text}");
        }
        let mut changed = false;
        assert_eq!(th::ffi_rec::th_play_wheel(play, 0, 0, 20, &mut changed), 0);
        assert!(changed);
        assert_eq!(th::ffi_rec::th_play_fill_view(play, st, 16, 60), 0);
        th::ffi::th_state_destroy(st);
        th::ffi_rec::th_play_close(play);
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn mouse_spline_interpolates_scales_idle_glide_and_hides_after_exit() {
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mv = |col, row| MouseEvent {
        kind: MouseKind::Move,
        button: MouseButton::None,
        mods: 0,
        subcell_q4: 0,
        col,
        row,
    };
    // Beat 0: ?1006h-only (no ?1000..1003) scrollback activity must be ignored.
    vt.feed(&mut rec, b"\x1b[?1006h");
    rec.push_mouse(mv(79, 1));
    rec.commit_beat(0).unwrap();
    // Enable alt-screen + ?1003h mouse tracking starting at beat 1.
    vt.feed(&mut rec, b"\x1b[?1049h\x1b[?1003hhello");
    // Smooth horizontal-then-vertical L-turn over beats 1..=3.
    rec.push_mouse(mv(2, 4));
    rec.commit_beat(1).unwrap();
    rec.push_mouse(mv(10, 4));
    rec.commit_beat(2).unwrap();
    rec.push_mouse(mv(10, 12));
    rec.commit_beat(3).unwrap();
    // Silent gap of 10 beats (> 2 beats), then jump 10 cells to (20, 12) (125 ms glide).
    rec.push_mouse(mv(20, 12));
    rec.commit_beat(13).unwrap();
    // Silent gap of 20 beats, then jump 40 cells to (60, 12) (distance-scaled 500 ms glide).
    rec.push_mouse(mv(60, 12));
    rec.commit_beat(33).unwrap();
    // Exit alt-screen and disable mouse tracking at beat 41.
    vt.feed(&mut rec, b"\x1b[?1003l\x1b[?1006l\x1b[?1049lbye\r\n");
    rec.commit_beat(41).unwrap();

    let arch = rec.finish();
    let tl = PinotMouseTimeline::from_archive(&arch);

    assert!(!tl.sample(BEAT_NS / 2).valid, "?1006h-only scrollback event must be hidden");
    let first_active = tl.sample(BEAT_NS + BEAT_NS / 2);
    assert!(first_active.valid);
    assert_eq!((first_active.x, first_active.y), (2.5, 4.5));

    let b1 = BEAT_NS + BEAT_NS / 2;
    let b2 = 2 * BEAT_NS + BEAT_NS / 2;
    let mid12 = tl.sample((b1 + b2) / 2);
    assert!(mid12.valid);
    assert!(mid12.x > 4.0 && mid12.x < 9.5, "expected smooth mid x, got {}", mid12.x);
    assert!(mid12.y >= 4.4 && mid12.y <= 5.5, "L-turn overshot y: {}", mid12.y);

    // At 6 beats (inside 10-beat idle gap before 125 ms glide), cursor holds at (10.5, 12.5).
    let during_idle = tl.sample(6 * BEAT_NS);
    assert!(during_idle.valid);
    assert!((during_idle.x - 10.5).abs() < 1e-6, "idle drifted x={}", during_idle.x);
    assert!((during_idle.y - 12.5).abs() < 1e-6, "idle drifted y={}", during_idle.y);

    // Distance-scaled 40-cell glide starts 500 ms (8 beats) before beat 33.5, so at beat 29.5 it is mid-flight.
    let mid_long = tl.sample(29 * BEAT_NS + BEAT_NS / 2);
    assert!(mid_long.valid);
    assert!(mid_long.x > 25.0 && mid_long.x < 56.0, "expected smooth long glide x, got {}", mid_long.x);

    // Exact knot reached at beat 33.5.
    let at_end_active = tl.sample(36 * BEAT_NS);
    assert!(at_end_active.valid);
    assert_eq!((at_end_active.x, at_end_active.y), (60.5, 12.5));

    // After mouse tracking and alt-screen exit at beat 41, stale cursor must be hidden.
    assert!(!tl.sample(41 * BEAT_NS).valid, "stale cursor remained valid after tracking exit");
    assert!(!tl.sample(51 * BEAT_NS).valid, "stale cursor remained valid well after exit");

    // Diagonal staircase -> click glides smoothly without pinning intermediate cell centers.
    let mut vt2 = PinotVt::new(24, 80);
    let mut rec2 = PinotRecorder::new(24, 80, Codec::Stored);
    vt2.feed(&mut rec2, b"\x1b[?1049h\x1b[?1003h\x1b[?1006h");
    for (beat, col, row) in [(0u64, 2, 2), (1, 6, 2), (2, 10, 3), (3, 14, 3)] {
        rec2.push_mouse(mv(col, row));
        rec2.commit_beat(beat).unwrap();
    }
    rec2.push_mouse(MouseEvent {
        kind: MouseKind::Press,
        button: MouseButton::Left,
        mods: 0,
        subcell_q4: 0,
        col: 18,
        row: 4,
    });
    rec2.commit_beat(4).unwrap();
    let tl2 = PinotMouseTimeline::from_archive(&rec2.finish());
    let mut prev_y = tl2.sample(BEAT_NS / 2).y;
    for step in 1..16 {
        let t = BEAT_NS / 2 + (step * 4 * BEAT_NS) / 16;
        let s = tl2.sample(t);
        assert!(s.valid);
        assert!(s.y > prev_y, "diagonal staircase paused/plateaued at step {step}: {prev_y} -> {}", s.y);
        prev_y = s.y;
    }
    let click = tl2.sample(4 * BEAT_NS + BEAT_NS / 2);
    assert_eq!((click.x, click.y, click.held), (18.5, 4.5, 1));
    assert!((click.since_discrete_sec - 0.0).abs() < 1e-9);

    // Verify all 4 viewport projection modes.
    assert!((project_y(5.5, spatial_flags::ALT_SCREEN, 24, 24, 24, 0, 0, 0, 0) - 5.5).abs() < 1e-9);
    assert!((project_y(21.5, spatial_flags::PINNED_BOTTOM, 5, 24, 30, 25, 0, 100, 0) - 27.5).abs() < 1e-9);
    assert!((project_y(21.5, 0, 5, 24, 30, 25, 0, 100, 0) - 27.5).abs() < 1e-9);
    assert!((project_y(10.5, 0, 0, 24, 24, 0, 0, 50, 3) - 13.5).abs() < 1e-9);
}

#[test]
fn ed3_command_order_fixture_matches_bulk_and_byte_split() {
    use th::pinot::holder::HolderCore;
    let payload = b"\x1b[?2026h\x1b[3J\x1b[2J\x1b[Hdraft\r\x1b[2Kfinal\r\nsecond\r\nthird\r\nfourth\x1b[?2026l";
    let run = |split: bool| {
        let mut core = HolderCore::new(3, 20, Codec::Stored, ());
        core.on_pty_output(b"history A1\r\nhistory A2\r\nhistory A3\r\n");
        let _ = core.try_commit_beat_at(0);
        if split {
            for b in payload {
                core.on_pty_output(std::slice::from_ref(b));
            }
        } else {
            core.on_pty_output(payload);
        }
        let _ = core.try_commit_beat_at(BEAT_NS);
        let view = core.compose_current();
        let rows: Vec<String> = (0..3u16)
            .map(|r| {
                (0..20u16)
                    .map(|c| {
                        let id = view.screen.get_cell(r, c)[0];
                        if id == 0 { " " } else { core.rec.glyphs.resolve(id) }
                    })
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let arch = core.rec.finish();
        let slot0 = arch.logical.lines.clone();
        let active: Vec<String> = core
            .rec
            .logical
            .lines
            .iter()
            .filter(|l| !l.truncated)
            .map(|l| l.text.clone())
            .collect();
        (arch.active_thalt, slot0, active, rows, (view.cursor_row, view.cursor_col))
    };
    let (slot_b, slot0_b, act_b, rows_b, cur_b) = run(false);
    let (slot_s, slot0_s, act_s, rows_s, cur_s) = run(true);
    assert_eq!(slot_b, 1);
    assert_eq!(slot_s, 1);
    assert!(slot0_b.iter().any(|l| l.text == "history A1"));
    assert_eq!(slot0_b, slot0_s);
    assert_eq!(act_b, act_s);
    assert_eq!(act_b.iter().filter(|s| s.as_str() == "final").count(), 1);
    assert!(!act_b.iter().any(|s| s.contains("draft")), "overwritten draft leaked: {act_b:?}");
    assert_eq!(rows_b, vec!["second", "third", "fourth"]);
    assert_eq!(rows_b, rows_s);
    assert_eq!(cur_b, cur_s);
    assert_eq!((cur_b.0, cur_b.1), (2, 6));
}

#[test]
fn universal_ed3_switch_with_identical_tail_middle_extend_and_post_switch_spinner() {
    use th::pinot::{block::BeatOp, catchup::build_catchup_wire_frames, holder::HolderCore, player::PinotPlayer, wire::{TimedFrameKind, WireFrame}};

    let mut core = HolderCore::new(16, 60, Codec::Stored, ());
    let rule = "─".repeat(60);
    let make_buf = |lines: &[String]| {
        let mut s = String::new();
        for l in lines {
            s.push_str(l);
            s.push_str("\r\n");
        }
        s.push_str(&format!("⠿ Working... 11s\r\n{rule}\r\n> \r\n{rule}\r\ntask running\r\n{rule}\r\nfooter\x1b[4A\r\x1b[2C"));
        s
    };
    let send_split_ed3 = |core: &mut HolderCore, lines: &[String], beat: u64| {
        // Split `\x1b[2J` / `\x1b[3J` / `\x1b[H` and send a 1-line `?2026h..l` prelude first.
        core.on_pty_output(b"\x1b[2J");
        core.on_pty_output(b"\x1b[3J");
        core.on_pty_output(b"\x1b[H");
        core.on_pty_output(b"\x1b[?2026h\x1b[?2026l");
        let body = format!("\x1b[?2026h{}\x1b[?2026l", make_buf(lines));
        core.on_pty_output(body.as_bytes());
        core.try_commit_beat_at(beat * BEAT_NS)
    };

    let mut a: Vec<String> = (0..18).map(|i| format!("alpha line {i:02} steady")).collect();
    a[4] = "task: ...".to_owned();
    a.extend(["shared tail 1", "shared tail 2", "shared tail 3", "shared tail 4"].map(str::to_owned));

    let mut b: Vec<String> = Vec::new();
    for i in 0..18 {
        b.push(format!("alpha line {i:02} steady"));
        b.push(format!("  VERBOSE_B_{i:02}: detailed log output"));
    }
    b.extend(["shared tail 1", "shared tail 2", "shared tail 3", "shared tail 4"].map(str::to_owned));

    core.on_pty_output(format!("\x1b[?2026h{}\x1b[?2026l", make_buf(&a)).as_bytes());
    let _ = core.try_commit_beat_at(0);

    // A -> B with identical final 4 lines and NO subsequent print.
    let rec_b1 = send_split_ed3(&mut core, &b, 1).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 1);
    assert!(rec_b1.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));

    // Post-ED3 upward relative spinner update above a 3-rule bottom box.
    core.on_pty_output("\x1b[?2026h\r\x1b[2A⠿ Working... 12s\r\n\n\x1b[2C\x1b[?2026l".as_bytes());
    let _ = core.try_commit_beat_at(2 * BEAT_NS);
    let view = core.compose_current();
    let row_text = |r: u16| -> String {
        (0..60u16)
            .map(|c| {
                let id = view.screen.get_cell(r, c)[0];
                if id == 0 { " " } else { core.rec.glyphs.resolve(id) }
            })
            .collect()
    };
    let all_rows = (0..16u16).map(row_text).collect::<Vec<_>>().join("\n");
    assert!(all_rows.contains("Working... 12s"), "spinner stayed frozen:\n{all_rows}");
    assert_eq!(view.cursor_col, 2, "resting cursor left col 2");
    assert!(row_text(view.cursor_row).starts_with('>'), "resting cursor left '>' row:\n{all_rows}");

    // B -> A (reuses slot 0), widen middle line incrementally then conceal then widen past max.
    let rec_a1 = send_split_ed3(&mut core, &a, 3).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 0);
    assert!(rec_a1.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));

    let mut a_mid1 = a.clone();
    a_mid1[4] = "task: build ...".to_owned();
    let rec_m1 = send_split_ed3(&mut core, &a_mid1, 4).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 0);
    assert!(rec_m1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { op, .. } if op.stream.contains(&0xf5))));

    let mut a_mid2 = a.clone();
    a_mid2[4] = "task: build libth".to_owned();
    let _ = send_split_ed3(&mut core, &a_mid2, 5).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 0);

    // Conceal back to "task: ..." (canonical tail "build libth" retained).
    let _ = send_split_ed3(&mut core, &a, 6).unwrap();
    assert_eq!(core.rec.logical.lines[4].canonical_text().as_ref(), "task: build libth");

    // Combined 0xF3 reveal + 0xF5 extend in one step to "task: build libth fast".
    let mut a_max = a.clone();
    a_max[4] = "task: build libth fast".to_owned();
    let rec_max = send_split_ed3(&mut core, &a_max, 7).unwrap();
    let mut reflow_max = None;
    for op in &rec_max.ops {
        if let BeatOp::LogicalReflow { op, .. } = op {
            assert!(op.stream.contains(&0xf3) && op.stream.contains(&0xf5), "expected 0xF3+0xF5 in {:02x?}", op.stream);
            assert!(!String::from_utf8_lossy(&op.stream).contains("build libth"), "retransmitted known prefix");
            reflow_max = Some(op.clone());
        }
    }
    let op_max = reflow_max.expect("missing combined reflow");
    let start = op_max.start_line as usize;
    let slice_after = core.rec.logical.lines[start..start + op_max.new_lines as usize].to_vec();
    let rev_lines = op_max.apply(&slice_after, true).unwrap();
    let rev_task = rev_lines.iter().find(|l| l.text.starts_with("task: ")).unwrap();
    assert_eq!(rev_task.text, "task: ...");
    assert_eq!(rev_task.cut_len, 6);
    assert_eq!(rev_task.canonical_tail, "build libth fast");

    // Verify archive seeks & catch-up frames preserve slot 0 and slot 1 immediately.
    let arch = core.rec.finish();
    let wire = build_catchup_wire_frames(
        &arch,
        core.welcome(),
        core.snapshot_gen,
        core.timed_resync_frame(TimedFrameKind::LiveResync),
    );
    assert!(wire.iter().any(|f| matches!(f, WireFrame::TimedFrame { kind: TimedFrameKind::Live, frame_bytes, .. } if frame_bytes.contains(&0x09))));
    let mut p = PinotPlayer::from_archive(arch);
    for (beat, want_slot, want_task) in [
        (1, 1, None),
        (3, 0, Some("task: ...")),
        (4, 0, Some("task: build ...")),
        (5, 0, Some("task: build libth")),
        (6, 0, Some("task: ...")),
        (7, 0, Some("task: build libth fast")),
    ] {
        p.seek_beat(beat).unwrap();
        assert_eq!(p.active_thalt, want_slot, "beat {beat}");
        if let Some(t) = want_task {
            assert_eq!(p.get_line(4).unwrap().text, t, "beat {beat}");
        }
    }
}

#[test]
fn single_screen_ed3_middle_extend_and_thalt_switch_with_identical_tail() {
    use th::pinot::{block::BeatOp, holder::HolderCore};
    let mut core = HolderCore::new(30, 60, Codec::Stored, ());
    let rule = "─".repeat(60);
    let draw = |lines: &[&str]| {
        let mut s = String::from("\x1b[2J\x1b[3J\x1b[H\x1b[?2026h");
        for l in lines {
            s.push_str(l);
            s.push_str("\r\n");
        }
        s.push_str(&format!("Status\r\n{rule}\r\n> \r\n{rule}\r\nfooter\x1b[2A\r\x1b[2C\x1b[?2026l"));
        s
    };
    let a0 = ["header line", "task: ...", "context line", "tail line 1", "tail line 2", "tail line 3"];
    let a1 = ["header line", "task: build libth", "context line", "tail line 1", "tail line 2", "tail line 3"];
    let mut b_lines = vec!["header line", "task: build libth"];
    for i in 0..14 {
        b_lines.push(if i % 2 == 0 { "  VERBOSE_A" } else { "  VERBOSE_B" });
    }
    b_lines.extend(["context line", "tail line 1", "tail line 2", "tail line 3"]);
    core.on_pty_output(draw(&a0).as_bytes());
    let _ = core.try_commit_beat_at(0);
    // Single-screen middle-line widening with identical final 3 lines.
    core.on_pty_output(draw(&a1).as_bytes());
    let r1 = core.try_commit_beat_at(BEAT_NS).unwrap();
    assert!(r1.ops.iter().any(|op| matches!(op, BeatOp::LogicalReflow { op, .. } if op.stream.contains(&0xf5))));
    assert_eq!(core.rec.logical.lines[1].text, "task: build libth");
    // Single-screen A_wide -> B -> A_wide with identical final 3 lines.
    core.on_pty_output(draw(&b_lines).as_bytes());
    let r2 = core.try_commit_beat_at(2 * BEAT_NS).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 1);
    assert!(r2.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));
    core.on_pty_output(draw(&a1).as_bytes());
    let r3 = core.try_commit_beat_at(3 * BEAT_NS).unwrap();
    assert_eq!(core.rec.finish().active_thalt, 0);
    assert!(r3.ops.iter().any(|op| matches!(op, BeatOp::ThaltSwitch { delta: 1 })));
    assert_eq!(core.rec.logical.lines[1].text, "task: build libth");
}
