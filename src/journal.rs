//! §6.1 and §6.2: a beat's journal in bytes (A15). A transaction stores its
//! changes in planes: their operations, then their keys, the heads of their
//! scrolls, their lengths and their values, each field beside its own kind.
//!
//! Why: the same field of neighbouring changes is alike (keys a few cells
//! apart, XOR deltas that differ in the same bytes), and compresses far
//! better beside its own kind than changes stored one after another.

use crate::change::{Change, OP_KEY_REPLACE, OP_KEY_XOR, OP_ROW_SHIFT};
use crate::gop::Numbered;
use crate::key::Key;
use crate::shift::{moved_rows, row_keys, RowShift};
use crate::txn::{Transaction, EFFECT_SYNC_RELEASE, EVENT_VIEWPORT_RECONSTRUCT};
use crate::wire::{put_i32, put_u16, put_u32, put_u64, put_varint, Reader};
use crate::{Error, Result};

/// §6.2. The journal of one beat: every transaction, in order.
pub fn encode_journal(journal: &[Numbered]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u32(&mut out, journal.len() as u32);
    for (ordinal, tx) in journal {
        encode_transaction(&mut out, *ordinal, tx);
    }
    out
}

/// The bytes a beat's journal adds to a `BEAT_GROUP`: its blob length and
/// what `encode_journal` gives it. 0 for an empty journal, which takes none.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn journal_size(journal: &[Transaction]) -> u64 {
    if journal.is_empty() {
        return 0;
    }
    let mut out = Vec::new();
    journal.iter().for_each(|tx| encode_transaction(&mut out, 0, tx));
    (4 + 4 + out.len()) as u64
}

fn encode_transaction(out: &mut Vec<u8>, ordinal: u64, tx: &Transaction) {
    put_u64(out, ordinal);
    out.push(tx.event_kind);
    encode_changes(out, &tx.changes);
    put_u16(out, tx.effects.len() as u16);
    out.extend_from_slice(&tx.effects);
}

/// A key's index is stored as its distance from the key before it in the
/// transaction, which is small and either way: changes come in key order,
/// and a scroll can come between.
fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// A value that may be absent, as the length plane gives it: 0 for absent,
/// else its length plus one.
fn present(value: &Option<Vec<u8>>) -> u64 {
    value.as_ref().map_or(0, |v| v.len() as u64 + 1)
}

/// A scroll's entries: the rows it pushes out, then the rows it uncovers.
/// Their keys follow from its head (`shift::row_keys`) and are not stored.
fn shift_values(shift: &RowShift) -> impl Iterator<Item = &Vec<u8>> {
    shift.evicted.iter().chain(&shift.inserted).map(|(_, v)| v)
}

fn encode_changes(out: &mut Vec<u8>, changes: &[Change]) {
    put_u32(out, changes.len() as u32);
    out.extend(changes.iter().map(|c| match c {
        Change::Xor { .. } => OP_KEY_XOR,
        Change::Replace { .. } => OP_KEY_REPLACE,
        Change::RowShift(_) => OP_ROW_SHIFT,
    }));
    let mut previous = 0u64;
    for c in changes {
        if let Change::Xor { key, .. } | Change::Replace { key, .. } = c {
            out.push(key.kind);
            out.push(key.buffer);
            put_varint(out, zigzag(key.index.wrapping_sub(previous) as i64));
            previous = key.index;
        }
    }
    for c in changes {
        if let Change::RowShift(shift) = c {
            let k = shift.delta_rows.unsigned_abs() as usize;
            out.push(shift.buffer);
            put_u32(out, shift.top_row);
            put_u32(out, shift.bottom_row);
            put_i32(out, shift.delta_rows);
            put_u32(out, (shift.evicted.len() / k.max(1)).saturating_sub(1) as u32);
        }
    }
    for c in changes {
        match c {
            Change::Xor { delta, .. } => put_varint(out, delta.len() as u64),
            Change::Replace { before, after, .. } => {
                put_varint(out, present(before));
                put_varint(out, present(after));
            }
            Change::RowShift(shift) => shift_values(shift).for_each(|v| put_varint(out, v.len() as u64)),
        }
    }
    for c in changes {
        match c {
            Change::Xor { delta, .. } => out.extend_from_slice(delta),
            Change::Replace { before, after, .. } => {
                for value in [before, after].into_iter().flatten() {
                    out.extend_from_slice(value);
                }
            }
            Change::RowShift(shift) => shift_values(shift).for_each(|v| out.extend_from_slice(v)),
        }
    }
}

pub fn decode_journal(bytes: &[u8]) -> Result<Vec<Numbered>> {
    let mut r = Reader::new(bytes);
    let count = r.u32()? as usize;
    // A transaction is at least 15 bytes: a count the bytes cannot hold is
    // refused before anything is allocated for it (§16).
    if count == 0 || count > r.remaining() / 15 {
        return Err(Error::Corrupt);
    }
    let mut out = Vec::with_capacity(count);
    let mut prev_ord: Option<u64> = None;
    for _ in 0..count {
        let (ordinal, event_kind) = (r.u64()?, r.u8()?);
        if prev_ord.is_some_and(|p| ordinal <= p) || event_kind > EVENT_VIEWPORT_RECONSTRUCT {
            return Err(Error::Corrupt);
        }
        prev_ord = Some(ordinal);
        let changes = decode_changes(&mut r)?;
        let effects = r.u16()? as usize;
        let effects = r.bytes(effects)?.to_vec();
        if effects.iter().any(|e| *e > EFFECT_SYNC_RELEASE) {
            return Err(Error::Corrupt);
        }
        out.push((ordinal, Transaction { event_kind, changes, effects }));
    }
    r.finish()?;
    Ok(out)
}

/// A scroll's head, from the scroll plane.
struct Head {
    buffer: u8,
    top_row: u32,
    bottom_row: u32,
    delta_rows: i32,
    columns: u32,
}

impl Head {
    fn read(r: &mut Reader) -> Result<Head> {
        let head = Head { buffer: r.u8()?, top_row: r.u32()?, bottom_row: r.u32()?, delta_rows: r.i32()?, columns: r.u32()? };
        let k = head.delta_rows.unsigned_abs();
        if head.buffer > 1 || head.top_row > head.bottom_row || k == 0 || k > head.bottom_row - head.top_row + 1 || head.columns == 0 {
            return Err(Error::Corrupt);
        }
        Ok(head)
    }

    /// How many entries each of its two lists holds: whole rows.
    fn entries(&self) -> Option<usize> {
        (self.delta_rows.unsigned_abs() as usize).checked_mul(self.columns as usize + 1)
    }

    fn shift(self, mut values: impl Iterator<Item = Vec<u8>>) -> RowShift {
        let k = self.delta_rows.unsigned_abs();
        let (out, inn) = moved_rows(self.top_row, self.bottom_row, self.delta_rows, k);
        let mut list = |rows| row_keys(self.buffer, rows, self.columns).zip(values.by_ref()).collect();
        let (evicted, inserted) = (list(out), list(inn));
        RowShift { buffer: self.buffer, top_row: self.top_row, bottom_row: self.bottom_row, delta_rows: self.delta_rows, evicted, inserted }
    }
}

/// The lengths of one change's values, from the length plane.
enum Lengths {
    Xor(usize),
    Replace(Option<usize>, Option<usize>),
    Shift(Head, Vec<usize>),
}

fn decode_changes(r: &mut Reader) -> Result<Vec<Change>> {
    let count = r.u32()? as usize;
    // Each change takes at least its operation's byte (§16).
    if count > r.remaining() {
        return Err(Error::Corrupt);
    }
    let ops = r.bytes(count)?;
    let mut keys = Vec::with_capacity(count);
    let mut previous = 0u64;
    for &op in ops {
        match op {
            OP_KEY_XOR | OP_KEY_REPLACE => {
                let (kind, buffer) = (r.u8()?, r.u8()?);
                let index = previous.wrapping_add(unzigzag(r.varint()?) as u64);
                previous = index;
                keys.push(Key { kind, buffer, index });
            }
            OP_ROW_SHIFT => {}
            _ => return Err(Error::Corrupt),
        }
    }
    let mut heads = Vec::new();
    for &op in ops {
        if op == OP_ROW_SHIFT {
            heads.push(Head::read(r)?);
        }
    }
    // `total` counts the bytes the values take, for the check below.
    let mut total = 0usize;
    let mut length = |r: &mut Reader, absent_is_zero: bool| -> Result<Option<usize>> {
        let n = usize::try_from(r.varint()?).map_err(|_| Error::Corrupt)?;
        let n = if absent_is_zero { n.checked_sub(1) } else { Some(n) };
        total = total.checked_add(n.unwrap_or(0)).ok_or(Error::Corrupt)?;
        Ok(n)
    };
    let (mut keys, mut heads) = (keys.into_iter(), heads.into_iter());
    let mut lengths = Vec::with_capacity(count);
    for &op in ops {
        lengths.push(match op {
            OP_KEY_XOR => match length(r, false)? {
                Some(0) | None => return Err(Error::Corrupt),
                Some(n) => Lengths::Xor(n),
            },
            OP_KEY_REPLACE => Lengths::Replace(length(r, true)?, length(r, true)?),
            _ => {
                let head = heads.next().ok_or(Error::Corrupt)?;
                // Each entry's length takes at least a byte: a scroll larger
                // than what is left is refused before it is allocated.
                let n = head.entries().and_then(|n| n.checked_mul(2)).filter(|n| *n <= r.remaining()).ok_or(Error::Corrupt)?;
                let sizes = (0..n).map(|_| length(r, false).map(Option::unwrap_or_default)).collect::<Result<_>>()?;
                Lengths::Shift(head, sizes)
            }
        });
    }
    if total > r.remaining() {
        return Err(Error::Corrupt);
    }
    let mut out = Vec::with_capacity(count);
    for l in lengths {
        out.push(match l {
            Lengths::Xor(n) => {
                let delta = r.bytes(n)?;
                // §6.1: an XOR that changes nothing is not a valid record.
                if delta.iter().all(|b| *b == 0) {
                    return Err(Error::Corrupt);
                }
                Change::Xor { key: keys.next().ok_or(Error::Corrupt)?, delta: delta.to_vec() }
            }
            Lengths::Replace(before, after) => {
                let value = |r: &mut Reader, n: Option<usize>| n.map(|n| r.bytes(n).map(<[u8]>::to_vec)).transpose();
                let (before, after) = (value(r, before)?, value(r, after)?);
                if before == after {
                    return Err(Error::Corrupt);
                }
                Change::Replace { key: keys.next().ok_or(Error::Corrupt)?, before, after }
            }
            Lengths::Shift(head, sizes) => {
                let values = sizes.into_iter().map(|n| r.bytes(n).map(<[u8]>::to_vec)).collect::<Result<Vec<_>>>()?;
                Change::RowShift(head.shift(values.into_iter()))
            }
        });
    }
    Ok(out)
}
