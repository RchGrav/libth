//! §6.1: the three changes a state can undergo, each of which can be undone
//! exactly. Reverse play is these same records applied backward.

use crate::key::Key;
use crate::shift::RowShift;
use crate::state::State;
use crate::wire::{put_optional_blob, put_u32, Reader};
use crate::{Error, Result};

pub const OP_KEY_XOR: u8 = 0;
pub const OP_KEY_REPLACE: u8 = 1;
pub const OP_ROW_SHIFT: u8 = 2;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Change {
    /// The value keeps its length: `delta` is the old bytes XOR the new.
    /// Applying it and undoing it are the same operation.
    Xor { key: Key, delta: Vec<u8> },
    /// The value appears, disappears or changes length: both sides are kept.
    Replace { key: Key, before: Option<Vec<u8>>, after: Option<Vec<u8>> },
    /// Rows scroll inside a region (shift.rs).
    RowShift(RowShift),
}

impl Change {
    /// The change that takes `key` from `before` to `after`. The caller has
    /// made sure they differ.
    pub fn between(key: Key, before: Option<Vec<u8>>, after: Option<Vec<u8>>) -> Change {
        match (&before, &after) {
            (Some(b), Some(a)) if b.len() == a.len() => {
                Change::Xor { key, delta: b.iter().zip(a).map(|(x, y)| x ^ y).collect() }
            }
            _ => Change::Replace { key, before, after },
        }
    }

    /// Fails, leaving the state as it was, when the state is not the one
    /// this change was made from. A change that does not fit means the
    /// record and the state have parted, and going on would compound it.
    pub fn apply(&self, s: &mut State) -> Result<()> {
        match self {
            Change::Xor { key, delta } => xor(s, key, delta),
            Change::Replace { key, before, after } => replace(s, key, before, after),
            Change::RowShift(rs) => rs.apply(s),
        }
    }

    pub fn undo(&self, s: &mut State) -> Result<()> {
        match self {
            Change::Xor { key, delta } => xor(s, key, delta),
            Change::Replace { key, before, after } => replace(s, key, after, before),
            Change::RowShift(rs) => rs.undo(s),
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Change::Xor { key, delta } => {
                out.push(OP_KEY_XOR);
                key.put(out);
                put_u32(out, delta.len() as u32);
                out.extend_from_slice(delta);
            }
            Change::Replace { key, before, after } => {
                out.push(OP_KEY_REPLACE);
                key.put(out);
                put_optional_blob(out, before.as_deref());
                put_optional_blob(out, after.as_deref());
            }
            Change::RowShift(rs) => rs.encode(out),
        }
    }

    /// `allow_shift`: a journal may hold scrolls; a patch may not (§6.4),
    /// because a patch is a net difference, sorted by key.
    pub fn decode(r: &mut Reader, allow_shift: bool) -> Result<Change> {
        match r.u8()? {
            OP_KEY_XOR => {
                let key = Key::get(r)?;
                let len = r.u32()? as usize;
                let delta = r.bytes(len)?.to_vec();
                // §6.1: an XOR that changes nothing is not a valid record.
                if delta.iter().all(|b| *b == 0) {
                    return Err(Error::Corrupt);
                }
                Ok(Change::Xor { key, delta })
            }
            OP_KEY_REPLACE => {
                let key = Key::get(r)?;
                let before = r.optional_blob()?.map(<[u8]>::to_vec);
                let after = r.optional_blob()?.map(<[u8]>::to_vec);
                if before == after {
                    return Err(Error::Corrupt);
                }
                Ok(Change::Replace { key, before, after })
            }
            OP_ROW_SHIFT if allow_shift => Ok(Change::RowShift(RowShift::decode(r)?)),
            _ => Err(Error::Corrupt),
        }
    }
}

fn xor(s: &mut State, key: &Key, delta: &[u8]) -> Result<()> {
    match s.map.get_mut(key) {
        Some(v) if v.len() == delta.len() && !delta.is_empty() => {
            v.iter_mut().zip(delta).for_each(|(x, d)| *x ^= d);
            Ok(())
        }
        _ => Err(Error::Corrupt),
    }
}

fn replace(s: &mut State, key: &Key, from: &Option<Vec<u8>>, to: &Option<Vec<u8>>) -> Result<()> {
    if s.get(key) != from.as_deref() {
        return Err(Error::Corrupt);
    }
    match to {
        Some(v) => s.map.insert(*key, v.clone()),
        None => s.map.remove(key),
    };
    Ok(())
}

/// The net difference from `before` to `after`, one change per key that
/// differs, in key order. This is a beat's patch (§6.4), and it is how a
/// host that keeps two states gets the changes to record (§17,
/// `th_diff_states`).
pub fn diff(before: &State, after: &State) -> Vec<Change> {
    diff_skipping(before, after, None)
}

pub fn diff_after_scroll(before: &State, after: &State, source: u32, dest: u32, count: u32) -> Vec<Change> {
    diff_skipping(before, after, RowShift::observed(before, after, source, dest, count))
}

fn diff_skipping(before: &State, after: &State, shift: Option<RowShift>) -> Vec<Change> {
    let outside = |&(key, _): &(&Key, &[u8])| shift.as_ref().is_none_or(|shift| !shift.affects(key));
    let (mut b, mut a) = (before.iter().filter(outside).peekable(), after.iter().filter(outside).peekable());
    let mut out = Vec::new();
    loop {
        let order = match (b.peek(), a.peek()) {
            (None, None) => break,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some((kb, _)), Some((ka, _))) => kb.cmp(ka),
        };
        match order {
            std::cmp::Ordering::Less => {
                let (k, v) = b.next().unwrap();
                out.push(Change::Replace { key: *k, before: Some(v.to_vec()), after: None });
            }
            std::cmp::Ordering::Greater => {
                let (k, v) = a.next().unwrap();
                out.push(Change::Replace { key: *k, before: None, after: Some(v.to_vec()) });
            }
            std::cmp::Ordering::Equal => {
                let ((k, vb), (_, va)) = (b.next().unwrap(), a.next().unwrap());
                if vb != va {
                    out.push(Change::between(*k, Some(vb.to_vec()), Some(va.to_vec())));
                }
            }
        }
    }
    if let Some(shift) = shift {
        out.insert(0, Change::RowShift(shift));
    }
    out
}
