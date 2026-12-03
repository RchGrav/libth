//! SPEC.md amendments A1 and A2, and §9.3: seconds sealed from beats, and a
//! blank that is drawn over at once left out of the record.

mod common;
use common::*;

use std::sync::Arc;

use th::beats::{SealedGop, SpanRecorder, DEFAULT_SEAL_DELAY_NS};
use th::cell::{Cell, ROLE_EMPTY};
use th::change::Change;
use th::key::Key;
use th::state::State;
use th::txn::Transaction;
use th::{BEAT_NS, SECOND_NS};

const MS: u64 = 1_000_000;
const COLS: u32 = 4;
const ROWS: u32 = 2;

/// A recorder whose screen is full of `digit`.
fn showing(digit: &str) -> SpanRecorder {
    let mut s = spatial(COLS, ROWS);
    for row in 0..ROWS {
        for col in 0..COLS {
            s.set_cell(0, row, col, &glyph(digit)).unwrap();
        }
    }
    SpanRecorder::new(0, s, DEFAULT_SEAL_DELAY_NS).unwrap()
}

/// One transaction at `t` that sets the given cells of buffer 0.
fn put(rec: &mut SpanRecorder, t: u64, cells: &[(u32, u32, Cell)]) {
    let changes = cells
        .iter()
        .map(|(row, col, cell)| {
            let key = Key::cell(0, *row, *col);
            Change::Replace { key, before: rec.state().get(&key).map(<[u8]>::to_vec), after: Some(cell.encode().unwrap()) }
        })
        .collect();
    rec.record(t, &Transaction { changes, ..Transaction::default() }).unwrap();
}

/// One transaction at `t` that sets the whole screen to one cell.
fn paint(rec: &mut SpanRecorder, t: u64, cell: &Cell) {
    let all: Vec<_> = (0..ROWS).flat_map(|row| (0..COLS).map(move |col| (row, col, cell.clone()))).collect();
    put(rec, t, &all);
}

fn text(s: &State) -> String {
    (0..ROWS).map(|row| row_text(s, 0, row)).collect::<Vec<_>>().join("/")
}

fn blanks(s: &State) -> usize {
    (0..ROWS).flat_map(|row| (0..COLS).map(move |col| (row, col))).filter(|(r, c)| s.cell(0, *r, *c).unwrap().role == ROLE_EMPTY).count()
}

/// What every sealed second must satisfy: its journals replay from one
/// capture exactly onto the other, its patches do the same, and its journals
/// undo all the way back. Returns the screen at each beat boundary.
fn replay(gop: &SealedGop) -> Vec<State> {
    let mut by_journal = (*gop.left).clone();
    let mut by_patch = (*gop.left).clone();
    let mut boundaries = vec![by_patch.clone()];
    for beat in &gop.beats {
        beat.journal.iter().for_each(|tx| tx.apply(&mut by_journal).unwrap());
        beat.patch.iter().for_each(|c| c.apply(&mut by_patch).unwrap());
        assert_eq!(by_journal, by_patch, "a beat's patch is the net of its journal");
        boundaries.push(by_patch.clone());
    }
    assert_eq!(by_journal, *gop.right);
    for beat in gop.beats.iter().rev() {
        beat.journal.iter().rev().for_each(|tx| tx.undo(&mut by_journal).unwrap());
    }
    assert_eq!(by_journal, *gop.left);
    boundaries
}

fn journal_sizes(gop: &SealedGop) -> Vec<usize> {
    gop.beats.iter().map(|b| b.journal.len()).collect()
}

/// The worked example of amendment A1. The screen is full of 3s; the program clears it
/// and fills it with 4s; the full capture lands on the blank.
#[test]
fn a_capture_that_lands_on_a_clear_shows_what_was_drawn_next() {
    let mut rec = showing("3");
    paint(&mut rec, SECOND_NS - MS, &Cell::empty());
    paint(&mut rec, SECOND_NS + MS, &glyph("4"));
    let gops = rec.advance(4 * SECOND_NS).unwrap();
    assert_eq!(gops.len(), 2);
    // The capture holds 4s, and the last beat before it goes from 3 to 4.
    assert_eq!(text(&gops[0].right), "4444/4444");
    assert_eq!(journal_sizes(&gops[0])[15], 1);
    assert!(replay(&gops[0]).iter().all(|s| blanks(s) == 0), "no boundary shows the blank");
    // The fill was moved, not copied: the next second records nothing.
    assert!(Arc::ptr_eq(&gops[0].right, &gops[1].left));
    assert!(Arc::ptr_eq(&gops[1].left, &gops[1].right));
    assert_eq!(journal_sizes(&gops[1]).iter().sum::<usize>(), 0);
}

/// The same with the same digit drawn again: nothing happened at all.
#[test]
fn a_clear_and_the_same_picture_again_record_nothing() {
    for (clear_at, draw_at) in [(SECOND_NS - MS, SECOND_NS + MS), (3 * BEAT_NS - MS, 3 * BEAT_NS + MS), (10 * MS, 20 * MS)] {
        let mut rec = showing("3");
        paint(&mut rec, clear_at, &Cell::empty());
        paint(&mut rec, draw_at, &glyph("3"));
        let gops = rec.advance(4 * SECOND_NS).unwrap();
        for gop in &gops {
            assert!(Arc::ptr_eq(&gop.left, &gop.right), "clear at {clear_at}");
            assert_eq!(journal_sizes(gop).iter().sum::<usize>(), 0);
        }
    }
}

#[test]
fn a_blank_across_a_beat_is_dropped_and_the_new_picture_kept() {
    let mut rec = showing("3");
    paint(&mut rec, 3 * BEAT_NS - MS, &Cell::empty()); // the end of beat 2
    paint(&mut rec, 3 * BEAT_NS + MS, &glyph("4")); // the start of beat 3
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    let sizes = journal_sizes(&gops[0]);
    assert_eq!((sizes[2], sizes[3]), (1, 0), "one change, 3 to 4, where the blank was");
    let boundaries = replay(&gops[0]);
    assert_eq!(text(&boundaries[3]), "4444/4444");
    assert!(boundaries.iter().all(|s| blanks(s) == 0));
}

#[test]
fn a_blank_inside_one_beat_is_dropped() {
    let mut rec = showing("3");
    paint(&mut rec, 10 * MS, &Cell::empty());
    paint(&mut rec, 20 * MS, &glyph("4"));
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    assert_eq!(journal_sizes(&gops[0])[0], 1);
    assert_eq!(gops[0].beats[0].journal[0].changes.len(), (COLS * ROWS) as usize);
    replay(&gops[0]);
}

/// A screen left blank through a whole beat was seen blank, and stays so.
#[test]
fn a_blank_that_lasts_is_kept() {
    let mut rec = showing("3");
    paint(&mut rec, 2 * BEAT_NS + MS, &Cell::empty()); // beat 2
    paint(&mut rec, 5 * BEAT_NS + MS, &glyph("4")); // beat 5: beats 3 and 4 were blank
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    let sizes = journal_sizes(&gops[0]);
    assert_eq!((sizes[2], sizes[5]), (1, 1));
    let boundaries = replay(&gops[0]);
    assert_eq!(text(&boundaries[3]), "..../....");
    assert_eq!(text(&boundaries[6]), "4444/4444");
}

/// The capture rule has no look back: a cell of a cleared screen that is
/// written in the first beat of a second is in that second's capture.
#[test]
fn a_capture_of_a_cleared_screen_takes_what_the_next_beat_writes() {
    let mut rec = SpanRecorder::new(0, spatial(COLS, ROWS), DEFAULT_SEAL_DELAY_NS).unwrap();
    put(&mut rec, SECOND_NS + 10 * MS, &[(0, 1, glyph("b"))]); // first beat of second 1
    put(&mut rec, SECOND_NS + BEAT_NS + MS, &[(0, 2, glyph("c"))]); // second beat: too late
    let gops = rec.advance(4 * SECOND_NS).unwrap();
    assert_eq!(text(&gops[0].right), ".b../....");
    assert_eq!(journal_sizes(&gops[0])[15], 1, "recorded as the last thing before the capture");
    assert_eq!(journal_sizes(&gops[1])[..2], [0, 1]);
    gops.iter().for_each(|g| {
        replay(g);
    });
}

/// A screen that shows something is not a cleared screen: its capture holds
/// its blanks as they were, and what the next beat writes stays there.
#[test]
fn a_capture_of_a_screen_with_content_keeps_its_blanks() {
    let mut s = spatial(COLS, ROWS);
    s.set_cell(0, 0, 0, &glyph("a")).unwrap();
    let mut rec = SpanRecorder::new(0, s, DEFAULT_SEAL_DELAY_NS).unwrap();
    put(&mut rec, SECOND_NS + 10 * MS, &[(0, 1, glyph("b"))]);
    let gops = rec.advance(4 * SECOND_NS).unwrap();
    assert_eq!(text(&gops[0].right), "a.../....");
    assert_eq!(journal_sizes(&gops[1])[0], 1);
}

/// A blank among cells that still show something is content, like any other
/// character: text rewritten in place keeps its spaces, even when the cell
/// is written again at once.
#[test]
fn a_blank_on_a_screen_with_content_is_kept() {
    let mut rec = showing("3");
    put(&mut rec, 2 * BEAT_NS + MS, &[(0, 1, Cell::empty())]);
    put(&mut rec, 3 * BEAT_NS + MS, &[(0, 1, glyph("4"))]);
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    let sizes = journal_sizes(&gops[0]);
    assert_eq!((sizes[2], sizes[3]), (1, 1));
    let boundaries = replay(&gops[0]);
    assert_eq!(text(&boundaries[3]), "3.33/3333");
    assert_eq!(text(&boundaries[4]), "3433/3333");
}

/// After a scroll the same key names another cell: nothing is carried over.
#[test]
fn nothing_is_taken_across_a_scroll() {
    let mut rec = showing("3");
    put(&mut rec, 2 * BEAT_NS + MS, &[(1, 0, Cell::empty())]); // beat 2: one cell goes blank
    let shift = Change::RowShift(scroll(rec.state(), 0, 0, 1, -1));
    rec.record(3 * BEAT_NS + MS, &Transaction { changes: vec![shift], ..Transaction::default() }).unwrap();
    put(&mut rec, 3 * BEAT_NS + 2 * MS, &[(1, 0, glyph("9"))]); // the same key, after the scroll
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    let boundaries = replay(&gops[0]);
    assert_eq!(text(&boundaries[3]), "3333/.333", "the blank stays where it was made");
    assert_eq!(text(&boundaries[4]), ".333/9...");
}

/// A spinner is never blank between frames: every frame is kept, in order.
#[test]
fn a_spinner_keeps_every_frame() {
    let frames = ["\u{280B}", "\u{2819}", "\u{2839}", "\u{2838}"];
    let mut rec = showing("x");
    for (i, frame) in frames.iter().enumerate() {
        put(&mut rec, (10 + 10 * i as u64) * MS, &[(0, 0, glyph(frame))]);
    }
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    let journal = &gops[0].beats[0].journal;
    assert_eq!(journal.len(), 4);
    let mut s = (*gops[0].left).clone();
    for (tx, frame) in journal.iter().zip(frames) {
        tx.apply(&mut s).unwrap();
        assert_eq!(s.cell(0, 0, 0).unwrap(), glyph(frame));
    }
    assert_eq!(gops[0].beats[0].patch.len(), 1, "the patch is only where the beat ended up");
}

#[test]
fn a_second_is_sealed_two_seconds_after_it_ends() {
    let mut rec = showing("3");
    paint(&mut rec, 100 * MS, &glyph("4"));
    assert_eq!(rec.advance(3 * SECOND_NS - 1).unwrap().len(), 0);
    let gops = rec.advance(3 * SECOND_NS).unwrap();
    assert_eq!(gops.len(), 1);
    assert_eq!((gops[0].gop_index, gops[0].start_ns, gops[0].end_ns, gops[0].beats.len()), (0, 0, SECOND_NS, 16));
    assert!(rec.record(SECOND_NS, &Transaction::default()).is_err(), "time does not go back");
    assert!(SpanRecorder::new(0, spatial(2, 2), BEAT_NS - 1).is_err(), "the sweep needs one beat of delay");
}

/// §9.3: the last second of a span is as long as the span left it.
#[test]
fn the_last_second_is_cut_to_the_span() {
    let mut rec = showing("3");
    paint(&mut rec, 100 * MS, &glyph("4"));
    let end = SECOND_NS + 300 * MS;
    paint(&mut rec, end, &glyph("5")); // at the closing instant
    let gops = rec.end(end).unwrap();
    assert_eq!(gops.len(), 2);
    assert_eq!((gops[1].start_ns, gops[1].end_ns, gops[1].beats.len()), (SECOND_NS, end, 5)); // 300 ms is 4.8 beats
    assert_eq!(journal_sizes(&gops[1]), [0, 0, 0, 0, 1]);
    assert_eq!(text(&gops[1].right), "5555/5555");
    gops.iter().for_each(|g| {
        replay(g);
    });
    // On an exact second there is no extra, empty second.
    let mut rec = showing("3");
    paint(&mut rec, 2 * SECOND_NS, &glyph("4"));
    let gops = rec.end(2 * SECOND_NS).unwrap();
    assert_eq!((gops.len(), gops[1].beats.len()), (2, 16));
    assert_eq!(text(&gops[1].right), "4444/4444");
    // A span that ends the moment it began has no seconds (§9.3).
    assert_eq!(showing("3").end(0).unwrap().len(), 0);
}
