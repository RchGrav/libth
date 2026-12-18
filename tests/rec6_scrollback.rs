//! End-to-end tests for production Format 6 (`THK6`) recording, vertical motion
//! compensation, Zstd level 12 packing, and application-scoped spatially derived
//! scrollback with and without mouse reporting.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use th::rec::file::Recording;
use th::rec::playhead::Playhead;
use th::rec::recorder::CellIn;
use th::rec::save::FileRecorder;
use th::rec::scrollback::SpatialScrollback;
use th::state::State;
use th::BEAT_NS;

fn temp(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!(
        "th-rec6-sb-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_file(&p);
    p
}

fn write_row(fr: &mut FileRecorder, t: u64, row: u16, cols: usize, text: &str, fg: u32) {
    let mut bufs: Vec<[u8; 4]> = Vec::with_capacity(cols);
    let mut lens: Vec<usize> = Vec::with_capacity(cols);
    for ch in text.chars().take(cols) {
        let mut b = [0u8; 4];
        let n = ch.encode_utf8(&mut b).len();
        bufs.push(b);
        lens.push(n);
    }
    while bufs.len() < cols {
        bufs.push([0; 4]);
        lens.push(0);
    }
    let cells: Vec<CellIn<'_>> = bufs
        .iter()
        .zip(lens.iter())
        .map(|(b, &len)| {
            if len == 0 {
                CellIn::default()
            } else {
                CellIn { text: &b[..len], fg, ..Default::default() }
            }
        })
        .collect();
    fr.recorder().write(t, row, 0, &cells).unwrap();
}

fn row_text(state: &State, row: u32) -> String {
    let (cols, _) = state.dims();
    let mut out = String::new();
    for c in 0..cols {
        let cell = state.cell(0, row, c).unwrap();
        if cell.text.is_empty() {
            out.push(' ');
        } else if let Ok(s) = std::str::from_utf8(&cell.text) {
            out.push_str(s);
        }
    }
    out.trim_end().to_string()
}

#[test]
fn alternate_screen_with_mouse_reporting_preserves_footer_and_launch_boundary() {
    let path = temp("alternate.th5");
    let origin = 1_000_000_000u64;
    let rows = 12u16;
    let cols = 40u16;
    // Production Zstandard level 12
    let mut fr = FileRecorder::create(&path, rows, cols, origin, 12).unwrap();

    // Pre-launch primary-screen activity (parent shell prompt before app switches to alt screen).
    let t0 = origin;
    fr.recorder().begin_change();
    write_row(&mut fr, t0, 0, cols as usize, "user@host:~$ app", 1 + 2);
    fr.recorder().end_change();
    fr.recorder().scroll(origin + BEAT_NS, 0, rows - 1, 1).unwrap();

    // Launch interactive PTY application on alternate screen (launch boundary!).
    let t_launch = origin + 4 * BEAT_NS;
    fr.recorder().screen(t_launch, true).unwrap();

    fr.recorder().extra(t_launch, b"\0BM6T\x02").unwrap();
    // Simulate 16 atomic redraws of an application with mouse reporting.
    // rows 0..8 = scrolling conversation (8 rows), rows 8..12 = fixed input footer (4 rows).
    let samples = [
        "User: inspect the recording pipeline",
        "Checking THK6 chunk headers...",
        "Found 4 chunks packed at zstd level 12",
        "Analyzing vertical motion compensation",
        "Detected fixed 4-row footer at bottom",
        "Scroll region isolated to rows 0..7",
        "Mapping evicted rows to ScrollIndex",
        "Zero duplicate cell storage confirmed",
        "Verifying forward and reverse playback",
        "Checking HTML export web/reader.js",
        "Testing 12 WebGL CRT display profiles",
        "Phosphor persistence decay verified",
        "Presentation orchestrator clock active",
        "Multi-segment clip composition ready",
        "All Backmux CLI export tests passing",
        "Done: ready for interactive scrolling",
    ];
    let mut log_lines: Vec<&str> = Vec::new();
    for (step, &msg) in samples.iter().enumerate() {
        log_lines.push(msg);
        let t = t_launch + (step as u64 + 1) * BEAT_NS;
        fr.recorder().begin_change();
        let visible_start = log_lines.len().saturating_sub(8);
        for r in 0..8u16 {
            let line = log_lines.get(visible_start + r as usize).copied().unwrap_or("");
            write_row(&mut fr, t, r, cols as usize, line, 1 + 7);
        }
        write_row(&mut fr, t, 8, cols as usize, "----------------------------------------", 1 + 8);
        write_row(&mut fr, t, 9, cols as usize, "> Enter a question", 1 + 6);
        write_row(&mut fr, t, 10, cols as usize, "[model: test]", 1 + 4);
        write_row(&mut fr, t, 11, cols as usize, "status: ready", 1 + 2);
        fr.recorder().end_change();
    }
    fr.finish(t_launch + 20 * BEAT_NS).unwrap();

    // 1. Verify on-disk chunk uses Format 6 (THK6) magic.
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.windows(4).any(|w| w == b"THK6"), "expected THK6 chunk magic on disk");

    // 2. Open recording and verify spatially derived scrollback.
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    sb.ensure_built(&mut rec, &mut ph).unwrap();

    // 16 lines in an 8-row viewport => 8 evicted rows from the application.
    assert!(!sb.terminal());
    assert_eq!(sb.evicted_count(), 8, "expected exactly 8 evicted rows within the launch boundary");
    assert_eq!(sb.region(), (0, 7), "expected scrolling region 0..=7 preserving 4-row fixed footer");

    // 3. Scroll up to the very beginning of the application's history (scroll_up = 8, and clamped at 99).
    let mut view = State::new(u32::from(cols), u32::from(rows)).unwrap();
    sb.fill_viewport(&mut rec, &mut ph, 99, u32::from(rows), u32::from(cols), &mut view).unwrap();

    // Top of viewport shows samples[0] (launch boundary), NEVER "user@host:~$ app"!
    assert_eq!(row_text(&view, 0), samples[0]);
    assert_eq!(row_text(&view, 7), samples[7]);
    // Fixed input footer (rows 8..11) remains intact while scrolled!
    assert_eq!(row_text(&view, 9), "> Enter a question");
    assert_eq!(row_text(&view, 11), "status: ready");

    // 4. Scroll up by 3 rows: shows samples[5..12] with fixed footer intact.
    sb.fill_viewport(&mut rec, &mut ph, 3, u32::from(rows), u32::from(cols), &mut view).unwrap();
    assert_eq!(row_text(&view, 0), samples[5]);
    assert_eq!(row_text(&view, 7), samples[12]);
    assert_eq!(row_text(&view, 9), "> Enter a question");

    let _ = fs::remove_file(&path);
}

#[test]
fn primary_screen_app_scrollback_without_alt_buffer() {
    let path = temp("primary_app.th5");
    let origin = 2_000_000_000u64;
    let rows = 10u16;
    let cols = 40u16;
    let mut fr = FileRecorder::create(&path, rows, cols, origin, 12).unwrap();

    // Mouse reporting also supports a fixed input bar on the primary screen.
    fr.recorder().extra(origin, b"\0BM6T\x02").unwrap();
    let lines = [
        "alpha: initializing workspace context",
        "bravo: loading model configuration",
        "charlie: indexing repository symbols",
        "delta: inspecting crate dependencies",
        "echo: running targeted verification",
        "foxtrot: checking spatial scrollback",
        "golf: validating fixed input region",
        "hotel: confirming primary buffer mode",
        "india: streaming assistant response",
        "juliet: verifying boundary clamping",
        "kilo: final summary line printed",
        "lima: waiting for user input prompt",
    ];
    let mut shown: Vec<&str> = Vec::new();
    for (step, &line) in lines.iter().enumerate() {
        shown.push(line);
        let t = origin + (step as u64 + 1) * BEAT_NS;
        fr.recorder().begin_change();
        let start = shown.len().saturating_sub(8);
        for r in 0..8u16 {
            let text = shown.get(start + r as usize).copied().unwrap_or("");
            write_row(&mut fr, t, r, cols as usize, text, 1 + 7);
        }
        write_row(&mut fr, t, 8, cols as usize, "========================================", 1 + 8);
        write_row(&mut fr, t, 9, cols as usize, "> primary-screen input bar", 1 + 2);
        fr.recorder().end_change();
    }
    fr.finish(origin + 20 * BEAT_NS).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    sb.ensure_built(&mut rec, &mut ph).unwrap();

    // 12 lines in an 8-row primary-screen viewport => 4 evicted rows.
    assert_eq!(sb.evicted_count(), 4);
    assert_eq!(sb.region(), (0, 7));

    let mut view = State::new(u32::from(cols), u32::from(rows)).unwrap();
    sb.fill_viewport(&mut rec, &mut ph, 100, u32::from(rows), u32::from(cols), &mut view).unwrap();
    assert_eq!(row_text(&view, 0), lines[0]);
    assert_eq!(row_text(&view, 7), lines[7]);
    assert_eq!(row_text(&view, 9), "> primary-screen input bar");

    let _ = fs::remove_file(&path);
}

#[test]
fn zero_history_app_leaves_display_unchanged() {
    let path = temp("zero_history.th5");
    let origin = 3_000_000_000u64;
    let rows = 8u16;
    let cols = 40u16;
    let mut fr = FileRecorder::create(&path, rows, cols, origin, 12).unwrap();

    // App draws a single screen with no scrolling yet.
    fr.recorder().begin_change();
    write_row(&mut fr, origin + BEAT_NS, 0, cols as usize, "Welcome to the application", 1 + 6);
    write_row(&mut fr, origin + BEAT_NS, 6, cols as usize, "----------------------------------------", 1 + 8);
    write_row(&mut fr, origin + BEAT_NS, 7, cols as usize, "> Type a prompt...", 1 + 2);
    fr.recorder().end_change();
    fr.finish(origin + 4 * BEAT_NS).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    sb.ensure_built(&mut rec, &mut ph).unwrap();

    assert_eq!(sb.evicted_count(), 0);
    let mut view = State::new(u32::from(cols), u32::from(rows)).unwrap();
    sb.fill_viewport(&mut rec, &mut ph, 10, u32::from(rows), u32::from(cols), &mut view).unwrap();
    assert_eq!(row_text(&view, 0), "Welcome to the application");
    assert_eq!(row_text(&view, 7), "> Type a prompt...");

    let _ = fs::remove_file(&path);
}

#[test]
fn multiple_evictions_in_one_primary_update_survive_seek_and_reopen() {
    let path = temp("held.th5");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 5, 16, t, 12).unwrap();
    write_row(&mut file, t, 0, 16, "shell", 1);
    file.recorder().scroll(t, 0, 4, 1).unwrap();
    file.recorder().extra(t, b"\0BM6A\x01\0").unwrap();
    file.recorder().extra(t, b"\0BM6T\x02").unwrap();
    let at = t + 250 * BEAT_NS;
    file.recorder().begin_change();
    for label in ["parent", "first", "twice", "twice", "fourth"] {
        write_row(&mut file, at, 0, 16, label, 3);
        file.recorder().scroll(at, 0, 3, 1).unwrap();
    }
    write_row(&mut file, at, 4, 16, "fixed", 2);
    file.recorder().end_change();
    file.flush().unwrap();
    let verify = || {
        let mut rec = Recording::open(&path).unwrap();
        let mut ph = Playhead::default();
        let mut sb = SpatialScrollback::default();
        let mut view = State::new(16, 5).unwrap();
        for (position, count) in [(at, 4), (t, 0), (at, 4)] {
            sb.select(Some(position));
            sb.fill_viewport(&mut rec, &mut ph, 99, 5, 16, &mut view).unwrap();
            assert_eq!(sb.evicted_count(), count);
            if count == 4 {
                for (row, label) in ["first", "twice", "twice", "fourth", "fixed"].iter().enumerate() {
                    assert_eq!(row_text(&view, row as u32), *label);
                }
            }
        }
    };
    verify();
    file.finish(at + BEAT_NS).unwrap();
    verify();
    fs::remove_file(path).unwrap();
}

#[test]
fn repeat_uses_cell_time_and_keeps_move_addresses() {
    let path = temp("weight.th5");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 3, 16, t, 12).unwrap();
    write_row(&mut file, t, 0, 12, "aaaaaaaaaaaa", 42);
    file.finish(t + BEAT_NS).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    for n in [6, 3, 9, 12] {
        let at = t + BEAT_NS * n / 12;
        let f = ph.seek(&mut rec, at, true).unwrap();
        assert_eq!(u64::from(f.cursor.1), n);
        assert_eq!(rec.seek_spread(at, None).unwrap().cursor, f.cursor);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn dense_changes_split_before_the_time_limit_and_reopen() {
    let path = temp("dense");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 40, 100, t, 12).unwrap();
    for beat in 0..40 {
        let row: Vec<_> = (0..100).map(|x| CellIn {
            text: if beat % 2 == 0 { b"A" } else { b"B" },
            fg: 10 + x % 17,
            ..Default::default()
        }).collect();
        let r = file.recorder();
        r.begin_change();
        for y in 0..40 {
            r.write(t + beat * BEAT_NS, y, 0, &row).unwrap();
        }
        r.end_change();
        if beat == 0 {
            let body = r.tail().unwrap().body;
            assert!(body.contains(&246) && body.len() < 9000);
        }
    }
    file.finish(t + 40 * BEAT_NS).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    assert!(rec.chunks().len() > 1);
    let mut ph = Playhead::default();
    for beat in [39, 0, 37, 2] {
        let f = ph.seek(&mut rec, t + beat * BEAT_NS, false).unwrap();
        let cell = f.screens[0].cell(3999);
        assert_eq!(cell[1], 10 + 99 % 17);
        assert_eq!(cell[0], if beat % 2 == 0 { 34 } else { 35 });
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn seeded_chunks_are_independent_on_export() {
    use th::rec::chunk::{LeadIn, Chunk};
    let path = temp("seed");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 4, 20, t, 12).unwrap();
    let mut word = 1u32;
    let data: Vec<_> = (0..8192).map(|_| {
        word = word.wrapping_mul(1664525).wrapping_add(1013904223);
        (word >> 24) as u8
    }).collect();
    for at in [t, t + 240_000_000_000] {
        file.recorder().extra(at, &data).unwrap();
        file.recorder().extra(at + BEAT_NS, b"").unwrap();
    }
    file.finish(t + 241_000_000_000).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    let e = rec.chunks().last().unwrap();
    let start = e.start_ns;
    let bytes = fs::read(&path).unwrap();
    assert_eq!(LeadIn::parse(&bytes[e.offset as usize..]).unwrap().codec, 2);
    Chunk::parse(&rec.record(start).unwrap()).unwrap();
    assert_eq!(Playhead::default().seek(&mut rec, start, false).unwrap().extra, data);
    fs::remove_file(path).unwrap();
}

#[test]
fn terminal_scrollback_moves_the_prompt_out_of_view() {
    let path = temp("terminal-prompt.th5");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 6, 24, t, 12).unwrap();
    // The application redraws the conversation above the prompt. The
    // terminal still owns scrollback, even for a recognized agent.
    file.recorder().extra(t, b"\0BM6T\x05").unwrap();
    for (row, line) in ["A", "B", "C", "D", "E", "> prompt"].into_iter().enumerate() {
        write_row(&mut file, t, row as u16, 24, line, 1);
    }
    let scroll = t + BEAT_NS;
    file.recorder().scroll(scroll, 0, 4, 1).unwrap();
    write_row(&mut file, scroll, 4, 24, "F", 1);
    let mouse = scroll + BEAT_NS;
    file.recorder().extra(mouse, b"\0BM6T\x07").unwrap();
    let terminal = mouse + BEAT_NS;
    file.recorder().extra(terminal, b"\0BM6T\x05").unwrap();
    file.finish(terminal + BEAT_NS).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    let mut view = State::new(24, 6).unwrap();
    for at in [scroll, mouse, terminal, mouse, scroll] {
        sb.select(Some(at));
        sb.fill_viewport(&mut rec, &mut ph, 1, 6, 24, &mut view).unwrap();
        assert_eq!(sb.evicted_count(), 1);
        assert_eq!(sb.terminal(), at != mouse);
        let last = if at == mouse { "> prompt" } else { "F" };
        for (row, text) in ["A", "B", "C", "D", "E", last].into_iter().enumerate() {
            assert_eq!(row_text(&view, row as u32), text, "time {at}, row {row}");
        }
        sb.fill_viewport(&mut rec, &mut ph, 0, 6, 24, &mut view).unwrap();
        assert_eq!(row_text(&view, 0), "B");
        assert_eq!(row_text(&view, 5), "> prompt");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn interior_redraw_does_not_replace_primary_history() {
    let path = temp("interior.th5");
    let t = 1_000_000_000;
    let mut file = FileRecorder::create(&path, 12, 32, t, 12).unwrap();
    file.recorder().extra(t, b"\0BM6T\x05").unwrap();
    let line = |n| format!("line {n:02} scrolling output");
    for y in 0..12 {
        write_row(&mut file, t, y, 32, &line(y), 1);
    }
    let scroll = t + BEAT_NS;
    file.recorder().scroll(scroll, 0, 11, 4).unwrap();
    for y in 8..12 {
        write_row(&mut file, scroll, y, 32, &line(y + 4), 1);
    }
    let redraw = scroll + BEAT_NS;
    file.recorder().begin_change();
    for y in 4..12 {
        write_row(&mut file, redraw, y, 32, &line(y + 5), 1);
    }
    file.recorder().end_change();
    let mouse = redraw + BEAT_NS;
    file.recorder().extra(mouse, b"\0BM6T\x07").unwrap();
    let resume = mouse + BEAT_NS;
    file.recorder().extra(resume, b"\0BM6T\x05").unwrap();
    file.recorder().scroll(resume, 0, 11, 1).unwrap();
    file.finish(resume + BEAT_NS).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    let mut view = State::new(32, 12).unwrap();
    let mut history = th::rec::regions::Regions::default();
    for at in [scroll, mouse, redraw, resume, redraw, scroll] {
        sb.select(Some(at));
        sb.fill_viewport(&mut rec, &mut ph, 99, 12, 32, &mut view).unwrap();
        if at == mouse {
            // The same redraw supplies a separate region when the app owns the wheel.
            assert_eq!(sb.region(), (4, 11));
            assert_eq!(sb.evicted_count(), 1);
            assert_eq!(row_text(&view, 4), line(8));
            continue;
        }
        assert!(sb.terminal(), "time {at}, region {:?}", sb.region());
        assert_eq!(sb.evicted_count(), if at == resume { 5 } else { 4 });
        ph.seek(&mut rec, at, false).unwrap();
        history.select(&mut rec, &ph).unwrap();
        assert_eq!(history.scrollbar(), (sb.evicted_count() as usize, 0));
        for y in 0..12 {
            let n = if y >= 8 && at >= redraw { y + 1 } else { y };
            assert_eq!(row_text(&view, y), line(n as u16), "time {at}, row {y}");
        }
    }
    if std::process::Command::new("node").arg("--version").output().is_ok() {
        let input = path.with_extension("chunk");
        fs::write(&input, rec.record(t).unwrap()).unwrap();
        let status = std::process::Command::new("node")
            .arg("web/check_redraw.js")
            .arg(&input)
            .status()
            .unwrap();
        fs::remove_file(input).unwrap();
        assert!(status.success());
    }
    fs::remove_file(path).unwrap();
}
