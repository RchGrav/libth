//! §6.1, `ROW_SHIFT`: rows scroll inside a region.
//!
//! Why a scroll is its own change: when a screen scrolls by one line every
//! cell moves, and recorded cell by cell that is the whole screen. Recorded
//! as a shift it is only the rows that left and the rows that arrived. The
//! rows that left are kept in the record, so the scroll can be undone.

use crate::cell::{normalized_blank, RowMeta, ROW_SPATIAL};
use crate::key::{Key, KIND_CELL, KIND_ROW};
use crate::state::State;
use crate::{Error, Result};

pub type Entries = Vec<(Key, Vec<u8>)>;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RowShift {
    pub buffer: u8,
    pub top_row: u32,
    pub bottom_row: u32,
    /// Negative scrolls up (rows leave at the top), positive scrolls down.
    pub delta_rows: i32,
    /// The rows that left: each row's metadata and all of its cells, in key
    /// order.
    pub evicted: Entries,
    /// The rows that arrived, in the same form.
    pub inserted: Entries,
}

impl RowShift {
    /// The scroll that moves `count` rows of the active buffer from row
    /// `source` to row `dest`: the rows it uncovers come from `after`, and
    /// the rows it pushes out are kept from `before` so it can be undone.
    /// The moved rows need not be the same in both: the caller records what
    /// differs after the scroll. None when the move does not fit the screen
    /// or the two states differ in size or active buffer.
    pub(crate) fn between(before: &State, after: &State, source: u32, dest: u32, count: u32) -> Option<Self> {
        let (cols, rows) = before.dims();
        let buffer = before.active_buffer();
        let distance = source.abs_diff(dest);
        let end = source.max(dest).checked_add(count)?;
        if distance == 0 || count == 0 || end > rows || after.dims() != (cols, rows) || after.active_buffer() != buffer {
            return None;
        }
        let top = source.min(dest);
        let (out, inn) = moved_rows(top, end - 1, dest as i32 - source as i32, distance);
        let entries = |state: &State, rows: (u32, u32)| -> Option<Entries> {
            row_keys(buffer, rows, cols).map(|key| state.get(&key).map(|v| (key, v.to_vec()))).collect()
        };
        Some(Self {
            buffer, top_row: top, bottom_row: end - 1,
            delta_rows: dest as i32 - source as i32,
            evicted: entries(before, out)?, inserted: entries(after, inn)?,
        })
    }

    /// Whether this scroll moves or replaces what `key` names.
    pub fn affects(&self, key: &Key) -> bool {
        (key.kind == KIND_ROW || key.kind == KIND_CELL)
            && key.buffer == self.buffer
            && key.row_of().is_some_and(|r| (self.top_row..=self.bottom_row).contains(&r))
    }

    /// The region is inside the screen and the distance inside the region.
    fn check(&self, s: &State) -> Result<(u32, u32)> {
        let (cols, rows) = s.dims();
        let k = self.delta_rows.unsigned_abs();
        let ok = self.buffer <= 1
            && self.top_row <= self.bottom_row
            && self.bottom_row < rows
            && k >= 1
            && k <= self.bottom_row - self.top_row + 1;
        if ok {
            Ok((cols, k))
        } else {
            Err(Error::Corrupt)
        }
    }

    pub fn apply(&self, s: &mut State) -> Result<()> {
        self.run(s, self.delta_rows, &self.evicted, &self.inserted)
    }

    /// The same movement the other way, with the two row lists trading
    /// places: what arrived leaves, and what left comes back.
    pub fn undo(&self, s: &mut State) -> Result<()> {
        self.run(s, self.delta_rows.checked_neg().ok_or(Error::Corrupt)?, &self.inserted, &self.evicted)
    }

    fn run(&self, s: &mut State, d: i32, leaving: &Entries, arriving: &Entries) -> Result<()> {
        let (cols, k) = self.check(s)?;
        let (top, bottom) = (self.top_row, self.bottom_row);
        let (out, inn) = moved_rows(top, bottom, d, k);
        let kept = if d < 0 { top + k..bottom + 1 } else { top..bottom + 1 - k };
        whole_rows(leaving, self.buffer, out, cols)?;
        whole_rows(arriving, self.buffer, inn, cols)?;
        // Every check comes before the first write, so a refused scroll
        // leaves the state untouched.
        if leaving.iter().any(|(key, value)| s.get(key) != Some(value.as_slice())) {
            return Err(Error::Corrupt);
        }
        for row in kept.clone() {
            let cells = s.map.range(Key::cell(self.buffer, row, 0)..=Key::cell(self.buffer, row, u32::MAX)).count();
            if !s.map.contains_key(&Key::row(self.buffer, row)) || cells != cols as usize {
                return Err(Error::Corrupt);
            }
        }
        for (key, _) in leaving {
            s.map.remove(key);
        }
        let mut moved = Vec::with_capacity(kept.len() * (cols as usize + 1));
        for row in kept {
            let to = row.wrapping_add_signed(d);
            let mut keys = vec![Key::row(self.buffer, row)];
            keys.extend((0..cols).map(|col| Key::cell(self.buffer, row, col)));
            for key in keys {
                moved.push((key.on_row(to), s.map.remove(&key).unwrap()));
            }
        }
        s.map.extend(moved);
        s.map.extend(arriving.iter().cloned());
        Ok(())
    }

    /// §5.7, invariant 3, for the rows that leave and arrive, and a check that
    /// each value is well formed. Done before a scroll is recorded.
    pub(crate) fn normalize_rows(&mut self, s: &State, cols: u32, rows: u32) -> Result<()> {
        for (key, value) in &mut self.evicted {
            crate::anchor::check_entry(key, value, cols, rows)?;
            if key.kind == KIND_CELL && s.on_spatial_row(key) {
                if let Some(v) = normalized_blank(value)? {
                    *value = v;
                }
            }
        }
        let mut spatial = Vec::new();
        for (key, value) in &self.inserted {
            crate::anchor::check_entry(key, value, cols, rows)?;
            if key.kind == KIND_ROW && RowMeta::decode(value)?.ending == ROW_SPATIAL {
                spatial.extend(key.row_of());
            }
        }
        for (key, value) in &mut self.inserted {
            if key.kind == KIND_CELL && key.row_of().is_some_and(|r| spatial.contains(&r)) {
                if let Some(v) = normalized_blank(value)? {
                    *value = v;
                }
            }
        }
        Ok(())
    }
}

/// The rows a scroll of `d` rows inside `top..=bottom` pushes out and the
/// rows it uncovers, first and last of each, `k` being `|d|`. Moving up,
/// rows leave at the top and arrive at the bottom.
pub(crate) fn moved_rows(top: u32, bottom: u32, d: i32, k: u32) -> ((u32, u32), (u32, u32)) {
    if d < 0 {
        ((top, top + k - 1), (bottom + 1 - k, bottom))
    } else {
        ((bottom + 1 - k, bottom), (top, top + k - 1))
    }
}

/// The keys of rows `first..=last` of `buffer`, in key order: each row's
/// metadata, then every cell, row by row (§6.1).
pub(crate) fn row_keys(buffer: u8, (first, last): (u32, u32), cols: u32) -> impl Iterator<Item = Key> {
    let metas = (first..=last).map(move |row| Key::row(buffer, row));
    metas.chain((first..=last).flat_map(move |row| (0..cols).map(move |col| Key::cell(buffer, row, col))))
}

/// `entries` is exactly the rows `first..=last` of `buffer`: each row's
/// metadata, then every cell, in key order and nothing else (§6.1: "complete
/// row metadata + columns cells", "strictly sorted").
fn whole_rows(entries: &Entries, buffer: u8, (first, last): (u32, u32), cols: u32) -> Result<()> {
    let rows = (last - first + 1) as usize;
    if entries.len() != rows * (cols as usize + 1) {
        return Err(Error::Corrupt);
    }
    if row_keys(buffer, (first, last), cols).zip(entries).all(|(want, (have, _))| want == *have) {
        Ok(())
    } else {
        Err(Error::Corrupt)
    }
}
