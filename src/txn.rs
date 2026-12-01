//! §6.2 and §6.3: a transaction, and the filter every transaction passes
//! before it is recorded.
//!
//! The filter is why a recording of a coding agent stays small. Those
//! programs redraw the whole screen many times a second while one spinner
//! cell changes. The host hands over each burst as it saw it; the filter
//! keeps only what the burst really changed, and a burst that changed
//! nothing leaves no trace at all.

use std::collections::HashMap;

use crate::anchor::check_entry;
use crate::cell::{normalized_blank, RowMeta, ROW_SPATIAL};
use crate::change::Change;
use crate::key::{Key, G_DIMS, KIND_CELL, KIND_HYPERLINK, KIND_ROW};
use crate::state::State;
use crate::sweep::Step;
use crate::{Error, Result};

pub const EVENT_UPDATE: u8 = 0;
pub const EVENT_RESIZE: u8 = 1;
pub const EVENT_BUFFER_SWITCH: u8 = 2;
pub const EVENT_VIEWPORT_RECONSTRUCT: u8 = 3;

pub const EFFECT_BELL: u8 = 0;
pub const EFFECT_SYNC_HOLD: u8 = 1;
pub const EFFECT_SYNC_RELEASE: u8 = 2;

/// One atomic step of the screen: changes in order, and effects that are
/// not state (a bell, the start and end of a held redraw).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Transaction {
    pub event_kind: u8,
    pub changes: Vec<Change>,
    pub effects: Vec<u8>,
}

impl Transaction {
    /// On failure the state may hold some of the changes; the caller keeps a
    /// copy if it needs the state back.
    pub fn apply(&self, s: &mut State) -> Result<()> {
        self.changes.iter().try_for_each(|c| c.apply(s))
    }

    /// §6.2: the inverse of each change, last change first.
    pub fn undo(&self, s: &mut State) -> Result<()> {
        self.changes.iter().rev().try_for_each(|c| c.undo(s))
    }
}

#[derive(Default)]
struct Run {
    /// What will be written for the transaction, in order. A `Set` is the
    /// net change of one key: its value before the first touch and after the
    /// last.
    slots: Vec<Step>,
    /// Keys whose net change is still being added to, and their slot.
    open: HashMap<Key, usize>,
    /// Everything done to the state so far, so a refusal can undo it.
    log: Vec<Change>,
    /// The set of keys changed, so the whole state is checked at the end.
    recheck: bool,
}

/// Applies `tx` to `state` and returns what to record for it: the same
/// step with nothing in it that changed nothing. `None` means the step
/// changed nothing and had no effects, and is not recorded (§6.3, the
/// silent drop rule).
///
/// What the filter does, per §6.3:
/// - Edits to one key are merged into one net change. A key that ends where
///   it began is left out. Merging stops at a scroll that moves the key,
///   because after it the key names a different cell.
/// - A blank on a spatial row is put in its one normal form (§5.7).
/// - A transaction the state cannot take is refused with `InvalidArg`, and
///   the state is exactly as it was.
pub fn record(state: &mut State, tx: &Transaction) -> Result<Option<Transaction>> {
    let changes = to_changes(record_steps(state, tx)?);
    if changes.is_empty() && tx.effects.is_empty() {
        return Ok(None);
    }
    Ok(Some(Transaction { event_kind: tx.event_kind, changes, effects: tx.effects.clone() }))
}

/// Steps as the changes that are written: a step whose two sides are equal
/// is no change and is left out.
pub fn to_changes(steps: Vec<Step>) -> Vec<Change> {
    steps
        .into_iter()
        .filter_map(|step| match step {
            Step::Set { key, before, after } => (before != after).then(|| Change::between(key, before, after)),
            Step::Shift(shift) => Some(Change::RowShift(shift)),
        })
        .collect()
}

/// `record`, giving what is kept as steps with both sides of each change
/// written out. The recorder keeps steps while a second is still open,
/// because the sweep of amendment A1 edits them.
pub fn record_steps(state: &mut State, tx: &Transaction) -> Result<Vec<Step>> {
    if tx.event_kind > EVENT_VIEWPORT_RECONSTRUCT || tx.effects.iter().any(|e| *e > EFFECT_SYNC_RELEASE) {
        return Err(Error::InvalidArg);
    }
    let mut run = Run::default();
    if run.go(state, tx).is_err() {
        for done in run.log.iter().rev() {
            // Each was applied a moment ago to this state, so each undoes.
            let _ = done.undo(state);
        }
        return Err(Error::InvalidArg);
    }
    run.slots.retain(|slot| !matches!(slot, Step::Set { before, after, .. } if before == after));
    Ok(run.slots)
}

impl Run {
    fn go(&mut self, s: &mut State, tx: &Transaction) -> Result<()> {
        for change in &tx.changes {
            match change {
                Change::Xor { key, .. } | Change::Replace { key, .. } => {
                    self.touch(s, *key);
                    change.apply(s)?;
                    self.log.push(change.clone());
                }
                Change::RowShift(shift) => {
                    // What the scroll moves is settled first: its net change
                    // belongs before the scroll, under the key it had then.
                    let moved = self.open.keys().filter(|k| shift.affects(k)).copied().collect();
                    self.close(s, moved)?;
                    let (cols, rows) = s.dims();
                    let mut shift = shift.clone();
                    shift.normalize_rows(s, cols, rows)?;
                    shift.apply(s)?;
                    self.recheck = true;
                    self.log.push(Change::RowShift(shift.clone()));
                    self.slots.push(Step::Shift(shift));
                }
            }
        }
        let rest = self.open.keys().copied().collect();
        self.close(s, rest)?;
        if self.recheck {
            s.validate()?;
        }
        Ok(())
    }

    /// Starts a net change for `key` unless one is open.
    fn touch(&mut self, s: &State, key: Key) {
        if !self.open.contains_key(&key) {
            self.open.insert(key, self.slots.len());
            self.slots.push(Step::Set { key, before: s.get(&key).map(<[u8]>::to_vec), after: None });
        }
    }

    fn pre_of(&self, key: &Key) -> Option<&[u8]> {
        match &self.slots[self.open[key]] {
            Step::Set { before, .. } => before.as_deref(),
            Step::Shift(_) => None,
        }
    }

    /// Settles the net change of each key: checks the value it ended on,
    /// normalizes a blank, and notes the value as the change's far side.
    fn close(&mut self, s: &mut State, mut keys: Vec<Key>) -> Result<()> {
        keys.sort();
        let (cols, rows) = s.dims();
        // A row that has just become spatial takes all of its cells with it:
        // the normal form holds for the row, not only for cells written now.
        let mut joined = Vec::new();
        for key in keys.iter().filter(|k| k.kind == KIND_ROW) {
            let ending = |v: Option<&[u8]>| v.and_then(|v| RowMeta::decode(v).ok()).map(|m| m.ending);
            let (was, is) = (ending(self.pre_of(key)), ending(s.get(key)));
            if let (true, Some(row)) = (is == Some(ROW_SPATIAL) && was != is, key.row_of()) {
                joined.extend((0..cols).map(|col| Key::cell(key.buffer, row, col)).filter(|k| !self.open.contains_key(k)));
            }
        }
        for key in &joined {
            self.touch(s, *key);
        }
        keys.extend(joined);
        for key in keys {
            let slot = self.open.remove(&key).ok_or(Error::InvalidArg)?;
            let mut post = s.get(&key).map(<[u8]>::to_vec);
            if let Some(value) = post.clone() {
                check_entry(&key, &value, cols, rows)?;
                if key.kind == KIND_CELL {
                    // §5.9: a cell may only name a link the state holds.
                    let link = u32::from_le_bytes(value[23..27].try_into().unwrap());
                    if link != 0 && s.get(&Key::hyperlink(link)).is_none() {
                        return Err(Error::InvalidArg);
                    }
                }
                if s.on_spatial_row(&key) {
                    if let Some(normal) = normalized_blank(&value)? {
                        let fix = Change::between(key, Some(value), Some(normal.clone()));
                        fix.apply(s)?;
                        self.log.push(fix);
                        post = Some(normal);
                    }
                }
            }
            let Step::Set { before: pre, after: far, .. } = &mut self.slots[slot] else {
                return Err(Error::InvalidArg);
            };
            if pre.is_some() != post.is_some() {
                // Rows, cells and links may come and go (a resize, a link
                // first used). Whether the state is still whole is checked
                // once, at the end. Nothing else may appear or vanish.
                match key.kind {
                    KIND_ROW | KIND_CELL | KIND_HYPERLINK => self.recheck = true,
                    _ => return Err(Error::InvalidArg),
                }
            }
            if key == Key::global(G_DIMS) {
                self.recheck = true;
            }
            *far = post;
        }
        Ok(())
    }
}
