//! Differential oracle: the full reader and a one-chunk request must agree
//! on every visible cell, even when a later layout needs an earlier prefix.
use super::*;
use crate::pinot::{block::BeatOp, layers::CursorState, vt::PinotVt};
use crate::state::State;

fn compare(
    eager: &mut Native,
    window: &mut Native,
    ns: u64,
    dims: Option<(u32, u32)>,
    spread: bool,
) {
    let mut expected = State::new(1, 1).unwrap();
    let mut actual = State::new(1, 1).unwrap();
    for (reader, dst) in [(eager, &mut expected), (window, &mut actual)] {
        reader.seek(ns, spread).unwrap();
        reader.fill(dst, dims).unwrap();
    }
    let (w, h) = expected.dims();
    let b = expected.active_buffer();
    assert_eq!(actual.dims(), (w, h));
    assert_eq!(actual.active_buffer(), b);
    assert_eq!(
        actual.cursor(b).unwrap(),
        expected.cursor(b).unwrap(),
        "{ns} {dims:?}"
    );
    for y in 0..h {
        assert_eq!(
            actual.row_meta(b, y).unwrap(),
            expected.row_meta(b, y).unwrap()
        );
        for x in 0..w {
            assert_eq!(
                actual.cell_ref(b, y, x).unwrap(),
                expected.cell_ref(b, y, x).unwrap(),
                "at {ns} {dims:?} ({x}, {y})"
            );
        }
    }
}

fn commit(writer: &mut ChunkWriter, rec: &mut PinotRecorder, beat: u64) {
    let frame = rec.commit_beat(beat).unwrap();
    writer.append(rec, &frame).unwrap();
}

fn resized() -> Fixture {
    let (root, mut writer, mut rec) = recording();
    for i in 0..12 {
        rec.resize_spatial(80, 0, 4, 0, false);
        for j in 0..5 {
            rec.logical_append(LineRecord::plain(format!("wide 界 row {i:02}-{j}"), true));
        }
        commit(&mut writer, &mut rec, i * 10);
        // A second, taller full keyframe follows a shorter one in this file.
        rec.resize_spatial(90, 0, 11, 0, false);
        rec.logical_append(LineRecord::plain(format!("next {i:02}"), true));
        rec.spatial_curr.cursor = CursorState::Logical {
            byte_offset: 3,
            flags: 5,
        };
        commit(&mut writer, &mut rec, i * 10 + 3);
        writer.seal().unwrap();
    }
    root
}

#[test]
fn later_tall_frame_and_taller_wider_host_match_full_history() {
    let root = resized();
    let mut eager = Native::open(&root.0).unwrap();
    let mut window = Native::open_window(&root.0, None, 1, &AtomicBool::new(false)).unwrap();
    let ns = |beat| ORIGIN + beat * BEAT_NS + BEAT_NS / 3;
    compare(&mut eager, &mut window, ns(113), None, false);
    compare(&mut eager, &mut window, ns(113), Some((23, 160)), false);
    let before = metrics::snapshot();
    compare(&mut eager, &mut window, ns(113), Some((23, 160)), false);
    let work = metrics::snapshot() - before;
    assert_eq!((work.chunks_decoded, work.bytes_read), (0, 0));
    for beat in [113, 53, 7, 71, 0, 10, 103, 110, 59, 23, 13, 93, 84, 9, 111] {
        for dims in [None, Some((2, 6)), Some((24, 10)), Some((31, 161))] {
            compare(&mut eager, &mut window, ns(beat), dims, beat % 2 == 1);
        }
    }
}

#[test]
fn ed3_reflow_and_styles_match_full_history_in_both_directions() {
    let (root, mut writer, _) = recording();
    let mut vt = PinotVt::new(24, 80);
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut lines = vec!["─".repeat(80)];
    lines.extend((0..20).map(|i| format!("  prefix line {i:02} stays unchanged across resize")));
    lines.push("  word wrap paragraph part one that was split at column eighty".into());
    lines.push("  continuation words moved up when terminal widened".into());
    lines.push("─".repeat(80));
    for line in &lines {
        vt.feed(&mut rec, format!("{line}\r\n").as_bytes());
    }
    commit(&mut writer, &mut rec, 0);
    writer.seal().unwrap();
    vt.on_resize(&mut rec, 24, 160);
    lines[0] = "─".repeat(160);
    lines.truncate(22);
    lines[21].push_str(" continuation words moved up when terminal widened");
    lines.push("─".repeat(160));
    lines.push("  new trailing reply after widen".into());
    let repaint = format!(
        "\x1b[2J\x1b[3J\x1b[H\x1b[?2026h{}\r\n\x1b[?2026l",
        lines.join("\r\n")
    );
    vt.feed(&mut rec, repaint.as_bytes());
    let frame = rec.commit_beat(3).unwrap();
    assert!(frame
        .ops
        .iter()
        .any(|op| matches!(op, BeatOp::LogicalReflow { .. })));
    writer.append(&rec, &frame).unwrap();
    writer.seal().unwrap();
    for i in 1..=7 {
        vt.on_resize(&mut rec, 4 + i as u16, 80);
        vt.feed(
            &mut rec,
            format!("\x1b[1;31;48;5;236mcolored {i}\x1b[m\r\n").as_bytes(),
        );
        commit(&mut writer, &mut rec, 3 + i);
        writer.seal().unwrap();
    }
    let mut eager = Native::open(&root.0).unwrap();
    let mut window = Native::open_window(&root.0, None, 1, &AtomicBool::new(false)).unwrap();
    for beat in [10, 5, 0, 3, 9, 4, 1, 6, 2, 3, 10] {
        for dims in [None, Some((8, 24)), Some((40, 181))] {
            compare(
                &mut eager,
                &mut window,
                ORIGIN + beat * BEAT_NS,
                dims,
                false,
            );
        }
    }
}

#[test]
fn prepared_height_covers_resizes_without_compositor_io() {
    let root = resized();
    let cancel = AtomicBool::new(false);
    let target = ORIGIN + 83 * BEAT_NS;
    let path = chunks::session(&root.0, None).unwrap();
    let mut eager = Native::open(&root.0).unwrap();
    // Six lines per chunk. The 23-row viewport starts exactly three
    // chunks before this one at its first frame, with no future reads.
    for (rows, count) in [(11, 2), (23, 4)] {
        let before = metrics::snapshot();
        let mut window = Native::open_selected_view(&path, Some(target), 1, rows, &cancel).unwrap();
        let work = metrics::snapshot() - before;
        eprintln!(
            "height {rows} loaded {} chunks, {} bytes",
            work.chunks_decoded, work.bytes_read
        );
        assert_eq!(work.chunks_decoded, count);
        assert!(window.resident(target, rows));
        assert!(window.resident(ORIGIN + 80 * BEAT_NS, rows));
        assert!(!window.resident(target, rows + 1));
        assert!(!window.resident(ORIGIN + 79 * BEAT_NS, rows));
        let before = metrics::snapshot();
        for beat in [80, 83, 82, 83] {
            for width in [161, 6, 80] {
                compare(
                    &mut eager,
                    &mut window,
                    ORIGIN + beat * BEAT_NS,
                    Some((rows.into(), width)),
                    false,
                );
            }
        }
        let work = metrics::snapshot() - before;
        assert_eq!((work.chunks_decoded, work.bytes_read), (0, 0));
    }
}

#[test]
fn prepared_height_skips_erased_rows_before_rendering() {
    let (root, mut writer, mut rec) = recording();
    for i in 0..8 {
        for j in 0..5 {
            rec.logical_append(LineRecord::plain(format!("row {i}-{j}"), true));
        }
        if i == 7 {
            rec.logical_truncate(32);
        }
        commit(&mut writer, &mut rec, i);
        writer.seal().unwrap();
    }
    let target = ORIGIN + 7 * BEAT_NS;
    let path = chunks::session(&root.0, None).unwrap();
    let mut eager = Native::open(&root.0).unwrap();
    let mut window =
        Native::open_selected_view(&path, Some(target), 1, 8, &AtomicBool::new(false)).unwrap();
    assert!(window.resident(target, 8));
    let before = metrics::snapshot();
    compare(&mut eager, &mut window, target, Some((8, 120)), false);
    let work = metrics::snapshot() - before;
    assert_eq!((work.chunks_decoded, work.bytes_read), (0, 0));
}
