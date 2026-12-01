//! §6.1, `ROW_SHIFT`: rows scroll inside a region.
//!
//! Why a scroll is its own change: when a screen scrolls by one line every
//! cell moves, and recorded cell by cell that is the whole screen. Recorded
//! as a shift it is only the rows that left and the rows that arrived. The
//! rows that left are kept in the record, so the scroll can be undone.

use crate::cell::{normalized_blank, RowMeta, ROW_SPATIAL};
use crate::key::{Key, KIND_CELL, KIND_ROW};
use crate::state::State;
use crate::wire::{put_blob, put_i32, put_u32, Reader};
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
    /// An observed whole-row move can be encoded as one change when the
    /// retained rows are identical at their new positions.
    pub(crate) fn observed(before: &State, after: &State, source: u32, dest: u32, count: u32) -> Option<Self> {
        let (cols, rows) = before.dims();
        let buffer = before.active_buffer();
        let distance = source.abs_diff(dest);
        let source_end = source.checked_add(count)?;
        let dest_end = dest.checked_add(count)?;
        if distance == 0 || count < distance.saturating_mul(2) || source_end.max(dest_end) > rows
            || after.dims() != (cols, rows) || after.active_buffer() != buffer
        {
            return None;
        }
        let same_metas = before.map.range(Key::row(buffer, source)..Key::row(buffer, source_end))
            .map(|(_, value)| value)
            .eq(after.map.range(Key::row(buffer, dest)..Key::row(buffer, dest_end)).map(|(_, value)| value));
        let same_cells = before.map.range(Key::cell(buffer, source, 0)..Key::cell(buffer, source_end, 0))
            .map(|(_, value)| value)
            .eq(after.map.range(Key::cell(buffer, dest, 0)..Key::cell(buffer, dest_end, 0)).map(|(_, value)| value));
        if !same_metas || !same_cells {
            return None;
        }
        let top = source.min(dest);
        let bottom = source_end.max(dest_end);
        let region = Key::cell(buffer, top, 0)..Key::cell(buffer, bottom, 0);
        let metas = Key::row(buffer, top)..Key::row(buffer, bottom);
        if before.map.range(region.clone()).eq(after.map.range(region))
            && before.map.range(metas.clone()).eq(after.map.range(metas))
        {
            return None;
        }
        let (evicted, inserted) = if dest < source {
            (top, bottom - distance)
        } else {
            (bottom - distance, top)
        };
        let entries = |state: &State, first: u32| {
            let end = first + distance;
            state.map.range(Key::row(buffer, first)..Key::row(buffer, end))
                .chain(state.map.range(Key::cell(buffer, first, 0)..Key::cell(buffer, end, 0)))
                .map(|(key, value)| (*key, value.clone()))
                .collect()
        };
        Some(Self {
            buffer, top_row: top, bottom_row: bottom - 1,
            delta_rows: dest as i32 - source as i32,
            evicted: entries(before, evicted), inserted: entries(after, inserted),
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
        // Moving up, rows leave at the top and arrive at the bottom.
        let (out, inn, kept) = if d < 0 {
            ((top, top + k - 1), (bottom + 1 - k, bottom), top + k..bottom + 1)
        } else {
            ((bottom + 1 - k, bottom), (top, top + k - 1), top..bottom + 1 - k)
        };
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

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(crate::change::OP_ROW_SHIFT);
        out.push(self.buffer);
        put_u32(out, self.top_row);
        put_u32(out, self.bottom_row);
        put_i32(out, self.delta_rows);
        for list in [&self.evicted, &self.inserted] {
            put_u32(out, list.len() as u32);
            for (key, value) in list {
                key.put(out);
                put_blob(out, value);
            }
        }
    }

    /// Reads what follows the op byte.
    pub fn decode(r: &mut Reader) -> Result<RowShift> {
        let (buffer, top_row, bottom_row, delta_rows) = (r.u8()?, r.u32()?, r.u32()?, r.i32()?);
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            let count = r.u32()? as usize;
            // An entry is at least a key and a length: a count the bytes
            // cannot hold is refused before anything is allocated for it.
            if count > r.remaining() / (Key::LEN + 4) {
                return Err(Error::Corrupt);
            }
            for _ in 0..count {
                list.push((Key::get(r)?, r.blob()?.to_vec()));
            }
        }
        let [evicted, inserted] = lists;
        Ok(RowShift { buffer, top_row, bottom_row, delta_rows, evicted, inserted })
    }
}

/// `entries` is exactly the rows `first..=last` of `buffer`: each row's
/// metadata, then every cell, in key order and nothing else (§6.1: "complete
/// row metadata + columns cells", "strictly sorted").
fn whole_rows(entries: &Entries, buffer: u8, (first, last): (u32, u32), cols: u32) -> Result<()> {
    let rows = (last - first + 1) as usize;
    if entries.len() != rows * (cols as usize + 1) {
        return Err(Error::Corrupt);
    }
    let metas = (first..=last).map(|row| Key::row(buffer, row));
    let cells = (first..=last).flat_map(|row| (0..cols).map(move |col| Key::cell(buffer, row, col)));
    if metas.chain(cells).zip(entries).all(|(want, (have, _))| want == *have) {
        Ok(())
    } else {
        Err(Error::Corrupt)
    }
}
