//! SPEC.md §19.1, item 1: the 33-byte cell, and every change undone exactly.

mod common;
use common::*;

use th::cell::{Cell, Cursor, RowMeta};
use th::change::{diff, diff_after_scroll, Change};
use th::journal::{decode_journal, encode_journal};
use th::txn::Transaction;
use th::key::{Key, KIND_CELL};
use th::state::State;
use th::style::{Color, Style, FLAG_BOLD};
use th::wire::{put_blob, put_u16, put_u32};
use th::Error;

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"; // one glyph, 18 bytes

#[test]
fn every_common_cell_is_33_bytes() {
    let style = Style { flags: FLAG_BOLD, fg: Color::rgb(1, 2, 3), bg: Color::indexed(4), ..Style::default() };
    let common = [
        Cell::empty(),
        glyph("a"),
        glyph("\u{2500}"),                        // box drawing
        glyph("\u{280B}"),                        // a Braille spinner frame, 3 bytes
        Cell::glyph("\u{6F22}", 2, style),        // a wide ideograph
        Cell::continuation(style),                // and its second half
        Cell::glyph("\u{1F600}", 2, style),       // one emoji, 4 bytes
    ];
    for cell in &common {
        let bytes = cell.encode().unwrap();
        assert_eq!(bytes.len(), 33, "{cell:?}");
        assert_eq!(&Cell::decode(&bytes).unwrap(), cell);
    }
    let long = Cell::glyph(FAMILY, 2, style);
    let bytes = long.encode().unwrap();
    assert_eq!(bytes.len(), 33 + FAMILY.len() - 4);
    assert_eq!(Cell::decode(&bytes).unwrap(), long);
}

#[test]
fn a_cell_has_one_encoding() {
    let good = glyph("a").encode().unwrap();
    let mut padded = good.clone();
    padded[30] = 1; // padding after a one-byte glyph
    let mut bad_role = good.clone();
    bad_role[0] = 3;
    let mut wide_empty = Cell::empty().encode().unwrap();
    wide_empty[1] = 2;
    let mut trailing = good.clone();
    trailing.push(0);
    for bytes in [&padded, &bad_role, &wide_empty, &trailing, &good[..32].to_vec()] {
        assert_eq!(Cell::decode(bytes), Err(Error::Corrupt));
    }
    assert!(Cell { text: vec![b'x'; 4097], ..glyph("a") }.encode().is_err());
}

/// A screen two cells wide holding one glyph, wide or narrow.
fn showing(text: &str, width: u8) -> State {
    let mut s = State::new(2, 1).unwrap();
    if !text.is_empty() {
        s.set_cell(0, 0, 0, &Cell::glyph(text, width, Style::default())).unwrap();
    }
    if width == 2 {
        s.set_cell(0, 0, 1, &Cell::continuation(Style::default())).unwrap();
    }
    s
}

#[test]
fn every_transition_applies_and_undoes() {
    let kinds = [("", 1), ("a", 1), ("\u{280B}", 1), ("\u{6F22}", 2), ("\u{1F600}", 2), (FAMILY, 2)];
    for (from_text, from_width) in kinds {
        for (to_text, to_width) in kinds {
            let (before, after) = (showing(from_text, from_width), showing(to_text, to_width));
            let changes = diff(&before, &after);
            let mut s = before.clone();
            changes.iter().for_each(|c| c.apply(&mut s).unwrap());
            assert_eq!(s, after, "{from_text:?} to {to_text:?}");
            changes.iter().rev().for_each(|c| c.undo(&mut s).unwrap());
            assert_eq!(s, before, "{from_text:?} back from {to_text:?}");
            // Between two 33-byte cells the change is one XOR of 33 bytes;
            // a long glyph on either side needs both values kept.
            let first = changes.iter().find(|c| matches!(c, Change::Xor { key, .. } | Change::Replace { key, .. } if *key == Key::cell(0, 0, 0)));
            match first {
                None => assert_eq!(from_text, to_text),
                Some(Change::Xor { delta, .. }) => assert!(delta.len() == 33 && from_text != FAMILY && to_text != FAMILY),
                Some(_) => assert!(from_text == FAMILY || to_text == FAMILY),
            }
        }
    }
}

#[test]
fn a_change_that_does_not_fit_is_refused_and_changes_nothing() {
    let s0 = lettered(3, 2);
    let key = Key::cell(0, 0, 0);
    let wrong_before = Change::Replace { key, before: Some(vec![1, 2, 3]), after: None };
    let wrong_length = Change::Xor { key, delta: vec![1; 5] };
    let missing = Change::Xor { key: Key::cell(0, 9, 9), delta: vec![1; 33] };
    for change in [wrong_before, wrong_length, missing] {
        let mut s = s0.clone();
        assert_eq!(change.apply(&mut s), Err(Error::Corrupt));
        assert_eq!(s, s0);
    }
}

#[test]
fn an_observed_scroll_keeps_rows_in_both_directions() {
    let before = lettered(4, 5);
    let mut after = before.clone();
    scroll(&before, 0, 0, 4, -1).apply(&mut after).unwrap();
    let changes = diff_after_scroll(&before, &after, 1, 0, 4);
    assert!(matches!(changes.as_slice(), [Change::RowShift(_)]));
    let mut replay = before.clone();
    changes[0].apply(&mut replay).unwrap();
    assert_eq!(replay, after);
    changes[0].undo(&mut replay).unwrap();
    assert_eq!(replay, before);
    assert!(diff_after_scroll(&after, &after, 1, 0, 4).is_empty());
    // A moved row that also changed is recorded after the scroll, at its
    // new place.
    after.set_cell(0, 2, 0, &glyph("z")).unwrap();
    let changes = diff_after_scroll(&before, &after, 1, 0, 4);
    assert!(matches!(changes.as_slice(), [Change::RowShift(_), Change::Xor { key, .. }] if *key == Key::cell(0, 2, 0)));
    let mut replay = before.clone();
    changes.iter().for_each(|c| c.apply(&mut replay).unwrap());
    assert_eq!(replay, after);
}

#[test]
fn scrolls_apply_and_undo() {
    let s0 = lettered(4, 5); // rows a b c d e
    let cases: [(u32, u32, i32, [&str; 5]); 4] = [
        (1, 3, -1, ["aaaa", "cccc", "dddd", "....", "eeee"]), // up inside margins
        (1, 3, 2, ["aaaa", "....", "....", "bbbb", "eeee"]),  // down by two inside margins
        (0, 4, -5, ["....", "....", "....", "....", "...."]), // the whole screen away
        (0, 4, 1, ["....", "aaaa", "bbbb", "cccc", "dddd"]),  // the whole screen down
    ];
    for (top, bottom, delta, want) in cases {
        let shift = scroll(&s0, 0, top, bottom, delta);
        let mut s = s0.clone();
        shift.apply(&mut s).unwrap();
        let got: Vec<String> = (0..5).map(|row| row_text(&s, 0, row)).collect();
        assert_eq!(got, want, "scroll {top}..{bottom} by {delta}");
        s.validate().unwrap();
        shift.undo(&mut s).unwrap();
        assert_eq!(s, s0);
    }
}

#[test]
fn a_scroll_that_does_not_fit_is_refused_and_changes_nothing() {
    let s0 = lettered(4, 5);
    let good = scroll(&s0, 0, 1, 3, -1);
    let mut stale = good.clone();
    stale.evicted[2].1 = glyph("z").encode().unwrap(); // not what the row holds
    let mut short = good.clone();
    short.inserted.pop();
    let mut far = good.clone();
    far.delta_rows = -4; // more rows than the region has
    let mut outside = good.clone();
    outside.bottom_row = 5;
    for shift in [stale, short, far, outside] {
        let mut s = s0.clone();
        assert_eq!(shift.apply(&mut s), Err(Error::Corrupt));
        assert_eq!(s, s0);
    }
}

/// A journal stores each transaction's changes in planes (§6.2, A15); every
/// kind of change, keys in any order, comes back as it went in.
#[test]
fn changes_round_trip_as_bytes() {
    let s0 = lettered(3, 4);
    let key = Key::cell(0, 1, 1);
    let changes = vec![
        Change::Xor { key, delta: vec![0, 7, 0] },
        Change::Replace { key: Key::cell(0, 2, 0), before: None, after: Some(vec![1, 2]) },
        Change::RowShift(scroll(&s0, 0, 0, 3, -2)),
        Change::Replace { key: Key::cursor(0), before: Some(vec![]), after: None },
        Change::Xor { key: Key::cell(0, 0, 3), delta: vec![9] },
    ];
    let journal = vec![
        (1, Transaction { event_kind: 0, changes: changes.clone(), effects: vec![0] }),
        (2, Transaction { event_kind: 1, changes: changes[..1].to_vec(), effects: Vec::new() }),
    ];
    assert_eq!(decode_journal(&encode_journal(&journal)).unwrap(), journal);
    // An XOR that changes nothing is no record, and a journal cut short or
    // with a count its bytes cannot hold is damage.
    let zero = vec![(1, Transaction { changes: vec![Change::Xor { key, delta: vec![0; 33] }], ..Transaction::default() })];
    assert_eq!(decode_journal(&encode_journal(&zero)), Err(Error::Corrupt));
    let bytes = encode_journal(&journal);
    assert_eq!(decode_journal(&bytes[..bytes.len() - 1]), Err(Error::Corrupt));
    let mut forged = bytes.clone();
    forged[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(decode_journal(&forged), Err(Error::Corrupt));
}

/// An anchor laid out by hand (§5.2): the entries, then each cell's shape
/// byte, the style of each cell marked styled, and the text of each cell
/// marked as having text.
fn anchor(entries: &[(Key, Vec<u8>)], cells: &[(u8, Style, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, entries.len() as u32);
    for (key, value) in entries {
        key.put(&mut out);
        put_blob(&mut out, value);
    }
    out.extend(cells.iter().map(|(shape, _, _)| *shape));
    cells.iter().filter(|(shape, _, _)| shape & 0x20 != 0).for_each(|(_, style, _)| style.put(&mut out));
    for (_, _, text) in cells.iter().filter(|(shape, _, _)| shape & 0x40 != 0) {
        put_u16(&mut out, text.len() as u16);
        out.extend_from_slice(text);
    }
    out
}

#[test]
fn a_full_capture_round_trips_and_must_be_whole() {
    let mut s = lettered(5, 3);
    s.set_title(b"vi notes.txt").unwrap();
    s.set_hyperlink(7, b"", b"https://example.com").unwrap();
    s.set_cell(1, 2, 4, &Cell::glyph("x", 1, Style { hyperlink_id: 7, ..Style::default() })).unwrap();
    s.set_cursor(0, &Cursor { row: 2, column: 4, visible: true, ..Cursor::default() }).unwrap();
    let bytes = s.encode_anchor();
    assert_eq!(State::decode_anchor(&bytes).unwrap(), s);

    // Every entry but the cells, in key order; then the cells, row by row,
    // the primary screen before the alternate one.
    let entries: Vec<(Key, Vec<u8>)> = s.iter().filter(|(k, _)| k.kind != KIND_CELL).map(|(k, v)| (*k, v.to_vec())).collect();
    let cells: Vec<(u8, Style, Vec<u8>)> = s
        .iter()
        .filter(|(k, _)| k.kind == KIND_CELL)
        .map(|(_, v)| {
            let c = Cell::decode(v).unwrap();
            let styled = c.style != Style::default();
            let shape = c.role | c.width << 2 | (c.meaningful as u8) << 4 | (styled as u8) << 5 | (!c.text.is_empty() as u8) << 6;
            (shape, c.style, c.text)
        })
        .collect();
    assert_eq!(cells.len(), 30);
    assert_eq!(anchor(&entries, &cells), bytes);

    // The first cell of the alternate screen is empty and plain: given an
    // unused bit, the default style as a style, or empty text, it is not the
    // one encoding of that cell.
    let blank = 15;
    assert_eq!(cells[blank], (1 << 2, Style::default(), Vec::new()));
    let with = |shape: u8| {
        let mut changed = cells.clone();
        changed[blank].0 = shape;
        anchor(&entries, &changed)
    };
    let mut swapped = entries.clone();
    swapped.swap(10, 11);
    let missing_link: Vec<_> = entries.iter().filter(|(k, _)| *k != Key::hyperlink(7)).cloned().collect();
    let mut cell_as_entry = entries.clone();
    cell_as_entry.push((Key::cell(0, 0, 0), Cell::empty().encode().unwrap()));
    cell_as_entry.sort_by_key(|(k, _)| *k);
    // Version 1: every cell an entry of the map.
    let all: Vec<(Key, Vec<u8>)> = s.iter().map(|(k, v)| (*k, v.to_vec())).collect();
    let mut trailing = bytes.clone();
    trailing.push(0);
    for bad in [
        with(1 << 2 | 0x80),
        with(1 << 2 | 0x20),
        with(1 << 2 | 0x40),
        anchor(&swapped, &cells),
        anchor(&missing_link, &cells),
        anchor(&cell_as_entry, &cells),
        anchor(&all, &[]),
        trailing,
        bytes[..bytes.len() - 1].to_vec(),
    ] {
        assert_eq!(State::decode_anchor(&bad), Err(Error::Corrupt));
    }
}

#[test]
fn a_state_has_bounded_size() {
    for (cols, rows) in [(0, 1), (1, 0), (32_769, 1), (8192, 4096)] {
        assert_eq!(State::new(cols, rows).err(), Some(Error::InvalidArg), "{cols}x{rows}");
    }
    let s = State::new(80, 24).unwrap();
    s.validate().unwrap();
    assert_eq!(s.dims(), (80, 24));
    assert_eq!(s.row_meta(1, 23).unwrap(), RowMeta::default());
}
