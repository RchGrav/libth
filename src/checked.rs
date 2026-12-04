//! Playing transactions and checking only what they touched (A16).
//!
//! Each change checks itself as it applies (§6.1), and the screen was whole
//! before, so what transactions can break is in the rows and keys they
//! touched. A seek plays every transaction between two moments, then checks
//! what they touched once. Transactions that add or remove a key, or change
//! the screen's size, have it checked whole (`State::validate`).

use std::collections::BTreeSet;

use crate::anchor::check_entry;
use crate::change::Change;
use crate::key::{Key, G_DIMS, KIND_CELL, KIND_GLOBAL, KIND_ROW};
use crate::shift::moved_rows;
use crate::state::State;
use crate::txn::Transaction;
use crate::{Error, Result};

/// What the transactions played since the last check touched.
#[derive(Default)]
pub(crate) struct Touched {
    /// Rows whose metadata or cells changed, where they are now.
    rows: BTreeSet<(u8, u32)>,
    /// Other keys whose value changed.
    keys: Vec<Key>,
    /// The set of keys or the size changed: the screen is checked whole.
    whole: bool,
}

impl Touched {
    /// Applies `tx` to `s`, or undoes it when `forward` is false, and notes
    /// what it touched. A transaction that fails leaves `s` part-changed:
    /// the reader then drops the screen, as it does after any damage.
    pub(crate) fn play(&mut self, tx: &Transaction, s: &mut State, forward: bool) -> Result<()> {
        if forward {
            for change in &tx.changes {
                change.apply(s)?;
                self.note(change, true);
            }
        } else {
            for change in tx.changes.iter().rev() {
                change.undo(s)?;
                self.note(change, false);
            }
        }
        Ok(())
    }

    fn note(&mut self, change: &Change, forward: bool) {
        match change {
            Change::Replace { before: None, .. } | Change::Replace { after: None, .. } => self.whole = true,
            Change::Xor { key, .. } | Change::Replace { key, .. } => match key.kind {
                KIND_ROW | KIND_CELL => self.rows.extend(key.row_of().map(|row| (key.buffer, row))),
                KIND_GLOBAL if key.index == G_DIMS => self.whole = true,
                _ => self.keys.push(*key),
            },
            Change::RowShift(shift) => {
                // Rows touched earlier move with the scroll or leave the
                // screen; the rows it brings in are touched.
                let d = if forward { shift.delta_rows } else { -shift.delta_rows };
                let (out, inn) = moved_rows(shift.top_row, shift.bottom_row, d, d.unsigned_abs());
                let region = shift.top_row..=shift.bottom_row;
                self.rows = std::mem::take(&mut self.rows).into_iter().filter_map(|(buffer, row)| {
                    if buffer != shift.buffer || !region.contains(&row) {
                        Some((buffer, row))
                    } else if (out.0..=out.1).contains(&row) {
                        None
                    } else {
                        Some((buffer, row.wrapping_add_signed(d)))
                    }
                }).collect();
                self.rows.extend((inn.0..=inn.1).map(|row| (shift.buffer, row)));
            }
        }
    }

    /// Checks what was touched, and starts again.
    pub(crate) fn check(&mut self, s: &State) -> Result<()> {
        let touched = std::mem::take(self);
        if touched.whole {
            return s.validate();
        }
        let (cols, rows) = s.dims();
        for key in &touched.keys {
            check_entry(key, s.get(key).ok_or(Error::Corrupt)?, cols, rows)?;
        }
        touched.rows.into_iter().try_for_each(|(buffer, row)| s.check_row(buffer, row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::{Cell, RowMeta};
    use crate::change::diff;
    use crate::shift::{row_keys, RowShift};
    use crate::style::Style;

    /// A 4 by 3 screen with a wide glyph and its continuation at row 2.
    fn wide() -> State {
        let mut s = State::new(4, 3).unwrap();
        s.set_cell(0, 2, 0, &Cell::glyph("\u{6F22}", 2, Style::default())).unwrap();
        s.set_cell(0, 2, 1, &Cell::continuation(Style::default())).unwrap();
        s.validate().unwrap();
        s
    }

    /// The same screen with the continuation overwritten: a broken pair.
    fn broken(s: &State) -> Transaction {
        let mut after = s.clone();
        after.set_cell(0, 2, 1, &Cell::glyph("x", 1, Style::default())).unwrap();
        Transaction { changes: diff(s, &after), ..Transaction::default() }
    }

    #[test]
    fn a_broken_row_is_found_where_it_is_now() {
        let s = wide();
        let mut touched = Touched::default();
        let mut played = s.clone();
        touched.play(&broken(&s), &mut played, true).unwrap();
        assert_eq!(touched.check(&played), Err(Error::Corrupt));
        // A later scroll moves the broken row up: it is checked at row 1.
        let mut played = s.clone();
        touched.play(&broken(&s), &mut played, true).unwrap();
        let blank = Cell::empty().encode().unwrap();
        let entries = |state: &State, row| row_keys(0, (row, row), 4).map(|k| (k, state.get(&k).unwrap().to_vec())).collect();
        let inserted = row_keys(0, (2, 2), 4)
            .map(|k| (k, if k.kind == KIND_ROW { RowMeta::default().encode() } else { blank.clone() }))
            .collect();
        let up = RowShift { buffer: 0, top_row: 0, bottom_row: 2, delta_rows: -1, evicted: entries(&played, 0), inserted };
        let scroll = Transaction { changes: vec![Change::RowShift(up)], ..Transaction::default() };
        touched.play(&scroll, &mut played, true).unwrap();
        assert!(played.check_row(0, 2).is_ok());
        assert_eq!(touched.check(&played), Err(Error::Corrupt));
        // Played back, the scroll and the change leave the screen whole.
        touched.play(&scroll, &mut played, false).unwrap();
        touched.play(&broken(&s), &mut played, false).unwrap();
        touched.check(&played).unwrap();
        assert_eq!(played, s);
    }

    #[test]
    fn a_key_added_or_removed_has_the_screen_checked_whole() {
        let s = wide();
        let mut touched = Touched::default();
        let mut played = s.clone();
        let gone = Change::Replace { key: Key::cell(0, 0, 3), before: s.get(&Key::cell(0, 0, 3)).map(<[u8]>::to_vec), after: None };
        touched.play(&Transaction { changes: vec![gone], ..Transaction::default() }, &mut played, true).unwrap();
        assert!(touched.whole);
        assert_eq!(touched.check(&played), Err(Error::Corrupt));
        assert!(!touched.whole);
    }
}
