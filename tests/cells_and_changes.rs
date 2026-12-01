//! SPEC.md §19.1, item 1: the 33-byte cell, and every change undone exactly.

mod common;
use common::*;

use th::cell::{Cell, Cursor, RowMeta};
use th::change::{diff, diff_after_scroll, Change};
use th::key::Key;
use th::state::State;
use th::style::{Color, Style, FLAG_BOLD};
use th::wire::{put_blob, put_u32, Reader};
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
    after.set_cell(0, 2, 0, &glyph("z")).unwrap();
    assert_eq!(diff_after_scroll(&before, &after, 1, 0, 4), diff(&before, &after));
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

#[test]
fn changes_round_trip_as_bytes() {
    let s0 = lettered(3, 4);
    let key = Key::cell(0, 1, 1);
    let changes = [
        Change::Xor { key, delta: vec![0, 7, 0] },
        Change::Replace { key, before: None, after: Some(vec![1, 2]) },
        Change::Replace { key, before: Some(vec![]), after: None },
        Change::RowShift(scroll(&s0, 0, 0, 3, -2)),
    ];
    for change in &changes {
        let mut bytes = Vec::new();
        change.encode(&mut bytes);
        let mut r = Reader::new(&bytes);
        assert_eq!(&Change::decode(&mut r, true).unwrap(), change);
        r.finish().unwrap();
    }
    // A patch holds no scrolls, and an XOR that changes nothing is no record.
    let mut bytes = Vec::new();
    changes[3].encode(&mut bytes);
    assert_eq!(Change::decode(&mut Reader::new(&bytes), false), Err(Error::Corrupt));
    let mut bytes = Vec::new();
    Change::Xor { key, delta: vec![0; 33] }.encode(&mut bytes);
    assert_eq!(Change::decode(&mut Reader::new(&bytes), true), Err(Error::Corrupt));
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

    let entries: Vec<(Key, Vec<u8>)> = s.iter().map(|(k, v)| (*k, v.to_vec())).collect();
    let write = |entries: &[(Key, Vec<u8>)]| {
        let mut out = Vec::new();
        put_u32(&mut out, entries.len() as u32);
        for (key, value) in entries {
            key.put(&mut out);
            put_blob(&mut out, value);
        }
        out
    };
    assert_eq!(State::decode_anchor(&write(&entries)).unwrap(), s);
    let mut swapped = entries.clone();
    swapped.swap(10, 11);
    let missing_cell: Vec<_> = entries.iter().filter(|(k, _)| *k != Key::cell(0, 1, 1)).cloned().collect();
    let missing_link: Vec<_> = entries.iter().filter(|(k, _)| *k != Key::hyperlink(7)).cloned().collect();
    let mut trailing = bytes.clone();
    trailing.push(0);
    for bad in [write(&swapped), write(&missing_cell), write(&missing_link), trailing, bytes[..bytes.len() - 1].to_vec()] {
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
