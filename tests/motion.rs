//! Motion search (SPEC.md A15): a program that scrolls by drawing every row
//! again is recorded as one scroll and the rows it uncovered.

mod common;
use common::*;

use th::change::{diff, diff_after_scroll, diff_with_scrolls, Change};
use th::state::State;

/// A screen with a title on the first row, a status line on the last, and
/// numbered lines between them, starting at `first`.
fn pager(first: u32, cols: u32, rows: u32) -> State {
    let mut s = spatial(cols, rows);
    write(&mut s, 0, "title");
    for row in 1..rows - 1 {
        write(&mut s, row, &line(first + row, cols));
    }
    write(&mut s, rows - 1, &format!("status {first}"));
    s
}

/// Line `n` of a text: unlike its neighbours along all of its length.
fn line(n: u32, cols: u32) -> String {
    (0..cols).map(|col| (b'a' + ((n * 7 + col * 3 + n * col) % 26) as u8) as char).collect()
}

fn write(s: &mut State, row: u32, text: &str) {
    let (cols, _) = s.dims();
    for (col, ch) in text.chars().take(cols as usize).enumerate() {
        s.set_cell(0, row, col as u32, &glyph(&ch.to_string())).unwrap();
    }
}

fn replays(before: &State, after: &State, changes: &[Change]) {
    let mut s = before.clone();
    changes.iter().for_each(|c| c.apply(&mut s).unwrap());
    assert_eq!(&s, after);
    changes.iter().rev().for_each(|c| c.undo(&mut s).unwrap());
    assert_eq!(&s, before);
}

#[test]
fn a_redrawn_scroll_is_one_scroll_and_the_rows_it_uncovers() {
    let (cols, rows) = (20, 12);
    for distance in [1, 3, 4] {
        for (from, to) in [(0, distance), (distance, 0)] {
            let (before, after) = (pager(from, cols, rows), pager(to, cols, rows));
            let changes = diff_with_scrolls(&before, &after);
            let Change::RowShift(shift) = &changes[0] else { panic!("no scroll for {from} to {to}: {changes:?}") };
            assert_eq!((shift.top_row, shift.bottom_row), (1, rows - 2), "{from} to {to}");
            assert_eq!(shift.delta_rows, from as i32 - to as i32);
            // Besides the scroll, only the status line changed.
            assert!(changes[1..].iter().all(|c| matches!(c, Change::Xor { key, .. } if key.row_of() == Some(rows - 1))));
            replays(&before, &after, &changes);
            assert!(changes.len() < diff(&before, &after).len());
        }
    }
}

#[test]
fn a_scroll_is_recorded_only_when_it_saves_cells() {
    let before = pager(0, 20, 12);
    // A change of a few cells: no scroll is sought.
    let mut after = before.clone();
    write(&mut after, 5, "LINE");
    assert_eq!(diff_with_scrolls(&before, &after), diff(&before, &after));
    // Lines that move nine rows across a ten-row region: the rows the
    // scroll would keep are fewer than the rows it would store.
    let after = pager(9, 20, 12);
    assert_eq!(diff_with_scrolls(&before, &after), diff(&before, &after));
    // Blank rows and repeated rows do not count as moved.
    let (mut before, mut after) = (spatial(20, 12), spatial(20, 12));
    for row in 0..12 {
        write(&mut before, row, if row % 2 == 0 { "----" } else { "" });
        write(&mut after, row, if row % 2 == 1 { "----" } else { "" });
    }
    assert_eq!(diff_with_scrolls(&before, &after), diff(&before, &after));
}

#[test]
fn a_hint_and_the_search_are_weighed_together() {
    let (before, after) = (pager(0, 20, 12), pager(2, 20, 12));
    // A wrong hint loses to the move the search finds.
    let changes = diff_after_scroll(&before, &after, 0, 5, 3);
    assert!(matches!(&changes[0], Change::RowShift(s) if s.delta_rows == -2));
    replays(&before, &after, &changes);
    // So does a hint that does not fit the screen.
    assert_eq!(diff_after_scroll(&before, &after, 0, 11, 5), changes);
}
