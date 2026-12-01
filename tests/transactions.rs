//! SPEC.md §6.3 and §19.1, items 1 and 2: what the filter keeps of a
//! transaction, and what it leaves out.

mod common;
use common::*;

use th::cell::{Cell, RowMeta, ROW_SPATIAL};
use th::change::{diff, Change};
use th::key::{Key, G_ACTIVE};
use th::state::State;
use th::style::{Color, Style, FLAG_REVERSE};
use th::txn::{record, Transaction, EFFECT_BELL, EVENT_BUFFER_SWITCH, EVENT_RESIZE};
use th::Error;

fn update(changes: Vec<Change>) -> Transaction {
    Transaction { changes, ..Transaction::default() }
}

/// The change that writes `cell` at a place, as a host would make it.
fn write(s: &State, row: u32, col: u32, cell: &Cell) -> Change {
    let key = Key::cell(0, row, col);
    Change::Replace { key, before: s.get(&key).map(<[u8]>::to_vec), after: Some(cell.encode().unwrap()) }
}

/// Writes one cell through the filter; what the filter kept of it.
fn put(s: &mut State, row: u32, col: u32, cell: &Cell) -> Option<Transaction> {
    let change = write(s, row, col, cell);
    record(s, &update(vec![change])).unwrap()
}

/// §19.1 item 2, the coding-agent benchmark. 1,000 bursts each clear 40 rows
/// and draw them again as they were; a Braille spinner steps on every 4th.
/// 750 bursts must leave nothing, and 250 must leave exactly the spinner's
/// 33-byte XOR, with no blank state in between.
#[test]
fn a_thousand_redraws_record_only_the_spinner() {
    const FRAMES: [&str; 4] = ["\u{280B}", "\u{2819}", "\u{2839}", "\u{2838}"];
    // 40 rows as the spec says; 20 columns keep an unoptimized run to a few
    // seconds (1,600 changes a burst).
    let (cols, rows) = (20u32, 40u32);
    let mut s = spatial(cols, rows);
    for row in 0..rows {
        for col in 0..cols {
            s.set_cell(0, row, col, &glyph("x")).unwrap();
        }
    }
    s.set_cell(0, 0, 0, &glyph(FRAMES[0])).unwrap();
    let (mut silent, mut spinner_only) = (0, 0);
    for burst in 1..=1000usize {
        let mut scratch = s.clone();
        let mut changes = Vec::new();
        // The program clears every row, then draws every cell again.
        for pass in 0..2 {
            for row in 0..rows {
                for col in 0..cols {
                    let cell = match (pass, row, col) {
                        (0, _, _) => Cell::empty(),
                        (_, 0, 0) => glyph(FRAMES[(burst / 4) % 4]),
                        _ => glyph("x"),
                    };
                    changes.push(write(&scratch, row, col, &cell));
                    scratch.set_cell(0, row, col, &cell).unwrap();
                }
            }
        }
        match record(&mut s, &update(changes)).unwrap() {
            None => silent += 1,
            Some(tx) => {
                assert!(burst % 4 == 0, "burst {burst} recorded something");
                assert!(matches!(&tx.changes[..], [Change::Xor { key, delta }] if *key == Key::cell(0, 0, 0) && delta.len() == 33));
                spinner_only += 1;
            }
        }
        assert_eq!(s, scratch);
    }
    assert_eq!((silent, spinner_only), (750, 250));
}

#[test]
fn what_changes_nothing_is_not_recorded() {
    let s0 = lettered(4, 2);
    let key = Key::cell(0, 0, 0);
    let a = s0.get(&key).unwrap().to_vec();
    let b = glyph("z").encode().unwrap();
    let there_and_back = vec![
        Change::between(key, Some(a.clone()), Some(b.clone())),
        Change::between(key, Some(b.clone()), Some(a.clone())),
    ];
    let nothing = [
        vec![Change::Xor { key, delta: vec![0; 33] }],
        vec![Change::Replace { key, before: Some(a.clone()), after: Some(a.clone()) }],
        there_and_back,
        vec![],
    ];
    for changes in nothing {
        let mut s = s0.clone();
        assert_eq!(record(&mut s, &update(changes)).unwrap(), None);
        assert_eq!(s, s0);
    }
    // Three edits of one key become its one net change.
    let c = glyph("q").encode().unwrap();
    let edits = vec![
        Change::between(key, Some(a.clone()), Some(b.clone())),
        Change::between(key, Some(b.clone()), Some(a.clone())),
        Change::between(key, Some(a.clone()), Some(c.clone())),
    ];
    let mut s = s0.clone();
    let tx = record(&mut s, &update(edits)).unwrap().unwrap();
    assert_eq!(tx.changes, vec![Change::between(key, Some(a), Some(c))]);
    // An effect is kept though no state changed: a bell is not state.
    let bell = Transaction { effects: vec![EFFECT_BELL], ..Transaction::default() };
    assert_eq!(record(&mut s, &bell).unwrap(), Some(bell));
}

#[test]
fn a_blank_on_a_spatial_row_has_one_form() {
    let mut s = spatial(4, 2);
    let erased = Cell::empty();
    // A plain space over an erased cell is the same picture: nothing.
    assert_eq!(put(&mut s, 0, 0, &glyph(" ")), None);
    assert_eq!(s.cell(0, 0, 0).unwrap(), erased);
    // A space on a background keeps the background and nothing else.
    let on_blue = Style { bg: Color::indexed(4), ..Style::default() };
    put(&mut s, 0, 1, &Cell::glyph(" ", 1, on_blue)).unwrap();
    assert_eq!(s.cell(0, 0, 1).unwrap(), Cell { style: on_blue, ..erased.clone() });
    // A reversed space is a visible block and stays a glyph.
    let block = Cell::glyph(" ", 1, Style { flags: FLAG_REVERSE, ..Style::default() });
    put(&mut s, 0, 2, &block).unwrap();
    assert_eq!(s.cell(0, 0, 2).unwrap(), block);

    // Off a spatial row a space is text and is kept: it is part of a line.
    let mut lines = State::new(4, 2).unwrap();
    put(&mut lines, 0, 0, &glyph(" ")).unwrap();
    assert_eq!(lines.cell(0, 0, 0).unwrap(), glyph(" "));
    // When that row becomes spatial, its space takes the normal form with it.
    let key = Key::row(0, 0);
    let meta = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() };
    let to_spatial = Change::between(key, lines.get(&key).map(<[u8]>::to_vec), Some(meta.encode()));
    let tx = record(&mut lines, &update(vec![to_spatial])).unwrap().unwrap();
    assert_eq!(lines.cell(0, 0, 0).unwrap(), erased);
    assert_eq!(tx.changes.len(), 2); // the row, and the one cell that was a space
}

#[test]
fn a_buffer_switch_and_resizes_undo_exactly() {
    let before = lettered(4, 3);
    let mut switched = before.clone();
    switched.set_active_buffer(1).unwrap();
    let (mut smaller, mut larger) = (before.clone(), before.clone());
    smaller.resize(2, 2).unwrap();
    larger.resize(6, 5).unwrap();
    for (after, kind) in [(switched, EVENT_BUFFER_SWITCH), (smaller, EVENT_RESIZE), (larger, EVENT_RESIZE)] {
        let tx = Transaction { event_kind: kind, changes: diff(&before, &after), effects: vec![] };
        let mut s = before.clone();
        let kept = record(&mut s, &tx).unwrap().unwrap();
        assert_eq!(s, after);
        s.validate().unwrap();
        kept.undo(&mut s).unwrap();
        assert_eq!(s, before, "the cells a shrink cropped come back");
    }
}

#[test]
fn a_refused_transaction_leaves_the_state_as_it_was() {
    let s0 = lettered(4, 3);
    let first = write(&s0, 0, 0, &glyph("z"));
    let second = write(&s0, 1, 1, &glyph("y"));
    let cell = Key::cell(0, 2, 2);
    let refused = [
        // The third change names a cell that is not there.
        vec![first.clone(), second.clone(), Change::Xor { key: Key::cell(0, 9, 9), delta: vec![1; 33] }],
        // A cell cannot vanish while the screen keeps its size.
        vec![first.clone(), Change::Replace { key: cell, before: s0.get(&cell).map(<[u8]>::to_vec), after: None }],
        // The cursor is not a thing that can be absent.
        vec![Change::Replace { key: Key::cursor(0), before: s0.get(&Key::cursor(0)).map(<[u8]>::to_vec), after: None }],
        // A value that is not a cell.
        vec![first.clone(), Change::Replace { key: cell, before: s0.get(&cell).map(<[u8]>::to_vec), after: Some(vec![9; 33]) }],
        // A link the state does not hold.
        vec![write(&s0, 0, 0, &Cell::glyph("x", 1, Style { hyperlink_id: 3, ..Style::default() }))],
        // The active buffer is 0 or 1.
        vec![Change::Xor { key: Key::global(G_ACTIVE), delta: vec![2] }],
    ];
    for (i, changes) in refused.into_iter().enumerate() {
        let mut s = s0.clone();
        assert_eq!(record(&mut s, &update(changes)), Err(Error::InvalidArg), "case {i}");
        assert_eq!(s, s0, "case {i}");
    }
    let mut s = s0.clone();
    assert_eq!(record(&mut s, &Transaction { event_kind: 9, ..Transaction::default() }), Err(Error::InvalidArg));
}

/// Edits merge up to a scroll that moves the cell, and not across it: after
/// the scroll the same key names a different cell. A key the scroll does not
/// move merges across it.
#[test]
fn edits_merge_up_to_a_scroll_and_not_across_it() {
    let s0 = lettered(3, 4); // rows a b c d
    let mut scratch = s0.clone();
    let mut changes = Vec::new();
    let step = |scratch: &mut State, changes: &mut Vec<Change>, change: Change| {
        change.apply(scratch).unwrap();
        changes.push(change);
    };
    let cursor = |s: &State, col: u32| {
        let mut c = s.cursor(0).unwrap();
        c.column = col;
        Change::between(Key::cursor(0), s.get(&Key::cursor(0)).map(<[u8]>::to_vec), Some(c.encode()))
    };
    step(&mut scratch, &mut changes, write(&s0, 2, 0, &glyph("1"))); // row c, before the scroll
    let moved = cursor(&scratch, 2);
    step(&mut scratch, &mut changes, moved);
    let shift = Change::RowShift(scroll(&scratch, 0, 1, 3, -1));
    step(&mut scratch, &mut changes, shift.clone());
    let again = write(&scratch, 2, 0, &glyph("2")); // the same key: now row d's cell
    step(&mut scratch, &mut changes, again);
    let back = cursor(&scratch, 0);
    step(&mut scratch, &mut changes, back); // the cursor ends where it began

    let mut s = s0.clone();
    let kept = record(&mut s, &update(changes)).unwrap().unwrap();
    assert_eq!(s, scratch);
    let key = Key::cell(0, 2, 0);
    let (c, one, d, two) = (glyph("c"), glyph("1"), glyph("d"), glyph("2"));
    let enc = |cell: &Cell| Some(cell.encode().unwrap());
    assert_eq!(kept.changes, vec![Change::between(key, enc(&c), enc(&one)), shift, Change::between(key, enc(&d), enc(&two))]);
    // What was kept is a whole record: it replays and it undoes.
    let mut replay = s0.clone();
    kept.apply(&mut replay).unwrap();
    assert_eq!(replay, scratch);
    kept.undo(&mut replay).unwrap();
    assert_eq!(replay, s0);
}
