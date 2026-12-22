//! Regression tests for Format 6 incremental tail refresh, beat-0 blank
//! resize skipping, and backward `BM6A` chunk pruning.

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
        "th-rec6-sb-perf-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_file(&p);
    let _ = fs::remove_file(format!("{}.tail", p.display()));
    let _ = fs::remove_file(format!("{}.closing", p.display()));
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
        let cell = state.cell(state.active_buffer(), row, c).unwrap();
        if cell.text.is_empty() {
            out.push(' ');
        } else if let Ok(s) = std::str::from_utf8(&cell.text) {
            out.push_str(s);
        }
    }
    out.trim_end().to_string()
}

#[test]
fn incremental_tail_refresh_and_bm6a_stop_preserve_scrollback() {
    let path = temp("inc-tail.th6");
    let origin = 1_000_000_000u64;
    let mut fr = FileRecorder::create(&path, 6, 32, origin, 3).unwrap();

    // Chunk 0: old shell history before BM6A clear boundary.
    write_row(&mut fr, origin, 0, 32, "old-before-bm6a", 2);
    fr.recorder().scroll(origin, 0, 5, 1).unwrap();
    let t_chunk1 = origin + 300 * 1_000_000_000u64;
    fr.recorder().extra(t_chunk1, b"\0BM6A\x00\0").unwrap();
    fr.recorder().extra(t_chunk1, b"\0BM6T\x25").unwrap();
    write_row(&mut fr, t_chunk1, 0, 32, "row-1", 3);
    fr.recorder().scroll(t_chunk1, 0, 5, 1).unwrap();
    fr.flush().unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    let mut view = State::new(32, 6).unwrap();
    sb.fill_viewport(&mut rec, &mut ph, 1, 6, 32, &mut view).unwrap();
    assert_eq!(sb.evicted_count(), 1);
    assert_eq!(row_text(&view, 0), "row-1");

    // Grow only .tail with another scrolled line and verify incremental refresh.
    let t2 = t_chunk1 + BEAT_NS;
    write_row(&mut fr, t2, 0, 32, "row-2", 3);
    fr.recorder().scroll(t2, 0, 5, 1).unwrap();
    fr.flush().unwrap();

    assert!(rec.refresh_changed().unwrap());
    sb.refresh_tail(rec.chunks().len(), None);
    sb.fill_viewport(&mut rec, &mut ph, 2, 6, 32, &mut view).unwrap();
    assert_eq!(sb.evicted_count(), 2);
    assert_eq!(row_text(&view, 0), "row-1");
    assert_eq!(row_text(&view, 1), "row-2");

    let _ = fr.finish(t2 + BEAT_NS);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(format!("{}.tail", path.display()));
    let _ = fs::remove_file(format!("{}.closing", path.display()));
}

#[test]
fn beat_zero_blank_resize_keeps_scrollback_fast_and_exact() {
    let path = temp("blank-resize.th6");
    let origin = 2_000_000_000u64;
    let mut fr = FileRecorder::create(&path, 40, 120, origin, 3).unwrap();
    // Simulate initial PTY resize on a blank screen before the shell prints.
    fr.recorder().resize(origin, 20, 60).unwrap();
    fr.recorder().extra(origin, b"\0BM6T\x20").unwrap();
    for i in 0..500u32 {
        let t = origin + BEAT_NS * u64::from(i / 50 + 1);
        let msg = format!("line-{i:04}");
        write_row(&mut fr, t, 0, 60, &msg, 7);
        fr.recorder().scroll(t, 0, 19, 1).unwrap();
    }
    fr.finish(origin + 20 * BEAT_NS).unwrap();

    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    let count = sb.count_for_size(&mut rec, &mut ph, 20, 60).unwrap();
    assert_eq!(count, 500);
    let mut view = State::new(60, 20).unwrap();
    sb.fill_viewport(&mut rec, &mut ph, 500, 20, 60, &mut view).unwrap();
    assert_eq!(row_text(&view, 0), "line-0000");
    assert_eq!(row_text(&view, 19), "line-0019");

    // Re-rendering at the same width with fewer rows (playback bar) stays accurate.
    sb.fill_viewport(&mut rec, &mut ph, 1, 19, 60, &mut view).unwrap();
    assert_eq!(row_text(&view, 0), "line-0499");

    let _ = fs::remove_file(&path);
}

#[test]
fn wheel_steps_match_fresh_views_across_resize_and_seek() {
    let path = temp("wheel-steps.th6");
    let origin = 2_000_000_000u64;
    let mut fr = FileRecorder::create(&path, 12, 32, origin, 3).unwrap();
    fr.recorder().extra(origin, b"\0BM6T\x20").unwrap();
    for i in 1..=80u64 {
        let t = origin + BEAT_NS * i;
        write_row(&mut fr, t, 0, 32, &format!("line-{i:04}"), 7);
        fr.recorder().scroll(t, 0, 11, 1).unwrap();
        write_row(&mut fr, t, 11, 32, &format!("prompt-{i:04}"), 2);
    }
    fr.finish(origin + 81 * BEAT_NS).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    for (beat, width) in [(80, 32), (80, 16), (41, 16), (42, 32)] {
        let at = Some(origin + beat * BEAT_NS);
        sb.select(at);
        for up in [1, 4, 7, 5, 23, 20, 2, 0] {
            let mut got = State::new(width, 12).unwrap();
            sb.fill_viewport(&mut rec, &mut ph, up, 12, width, &mut got).unwrap();
            let mut fresh = SpatialScrollback::default();
            fresh.select(at);
            let mut expected = State::new(width, 12).unwrap();
            fresh.fill_viewport(&mut rec, &mut Playhead::default(), up, 12, width, &mut expected).unwrap();
            for y in 0..12 {
                assert_eq!(got.row_meta(0, y), expected.row_meta(0, y));
                for x in 0..width {
                    assert_eq!(got.cell(0, y, x), expected.cell(0, y, x));
                }
            }
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn narrow_playback_matches_full_reflow_in_both_directions() {
    let path = temp("narrow-playback.th6");
    let origin = 3_000_000_000u64;
    let mut fr = FileRecorder::create(&path, 10, 48, origin, 3).unwrap();
    fr.recorder().extra(origin, b"\0BM6T\x20").unwrap();
    for i in 1..=320u64 {
        let t = origin + BEAT_NS * i;
        write_row(&mut fr, t, 0, 48, &format!("earlier line number {i}"), 3);
        fr.recorder().scroll(t, 0, 9, 1).unwrap();
        write_row(&mut fr, t, 9, 48, &format!("current prompt {i}"), 6);
    }
    fr.finish(origin + 321 * BEAT_NS).unwrap();
    let mut play = th::rec::viewport::Viewport::new(Recording::open(&path).unwrap());
    let mut rec = Recording::open(&path).unwrap();
    let mut ph = Playhead::default();
    let mut sb = SpatialScrollback::default();
    for (beat, height) in [(310, 8), (309, 8), (320, 24), (288, 24)] {
        let at = origin + beat * BEAT_NS;
        let mut got = State::new(16, height).unwrap();
        play.seek_view(origin, at, height, 16, &mut got).unwrap();
        sb.select(Some(at));
        let mut expected = State::new(16, height).unwrap();
        sb.fill_viewport(&mut rec, &mut ph, 0, height, 16, &mut expected).unwrap();
        assert_eq!(got.cursor(0), expected.cursor(0));
        for y in 0..height {
            assert_eq!(got.row_meta(0, y), expected.row_meta(0, y));
            assert_eq!(row_text(&got, y), row_text(&expected, y));
        }
    }
    std::fs::remove_file(path).unwrap();
}
