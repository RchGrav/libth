//! §5.2, §5.9, §16: a full capture of the state ("anchor") as bytes, and the
//! checks that make a state trustworthy.
//!
//! An anchor is the whole map written in key order. Nothing in it refers to
//! anything outside it: a reader can start from any anchor without the
//! history that led to it, which is what makes seeking to a second cheap.

use std::collections::BTreeMap;

use crate::cell::{Cell, Cursor, RowMeta};
use crate::key::{
    Key, G_ACTIVE, G_COLORS, G_DIMS, G_MODES, G_MOUSE, G_TITLE, KIND_CELL, KIND_CURSOR, KIND_GLOBAL, KIND_HYPERLINK,
    KIND_PALETTE, KIND_ROW,
};
use crate::state::{check_geometry, State};
use crate::wire::{put_blob, put_u32, Reader};
use crate::{Error, Result};

/// Whether `value` is a well-formed value for `key` in a state of that size.
/// Everything a state holds passes this, whether it came from the host or
/// from an archive (§16: archive bytes are untrusted).
pub fn check_entry(key: &Key, value: &[u8], cols: u32, rows: u32) -> Result<()> {
    let bad = Err(Error::Corrupt);
    match key.kind {
        KIND_GLOBAL if key.buffer == 0 => match key.index {
            G_DIMS => {
                if value.len() != 8 {
                    return bad;
                }
                let c = u32::from_le_bytes(value[0..4].try_into().unwrap());
                let r = u32::from_le_bytes(value[4..8].try_into().unwrap());
                check_geometry(c, r).or(bad)
            }
            G_ACTIVE if value.len() == 1 && value[0] <= 1 => Ok(()),
            // §5.4: only bits 0 to 9 are defined in version 1.
            G_MODES if value.len() == 8 && u64::from_le_bytes(value.try_into().unwrap()) >> 10 == 0 => Ok(()),
            G_MOUSE if value.len() == 1 && value[0] <= 3 => Ok(()),
            G_TITLE if value.len() <= 65_536 => Ok(()),
            G_COLORS if value.len() == 9 => Ok(()),
            _ => bad,
        },
        KIND_CURSOR if key.buffer <= 1 && key.index == 0 => {
            let c = Cursor::decode(value)?;
            if c.row < rows && c.column < cols {
                Ok(())
            } else {
                bad
            }
        }
        KIND_ROW if key.buffer <= 1 && key.index < rows as u64 => {
            if RowMeta::decode(value)?.used_columns <= cols {
                Ok(())
            } else {
                bad
            }
        }
        KIND_CELL if key.buffer <= 1 && (key.index >> 32) < rows as u64 && (key.index & 0xffff_ffff) < cols as u64 => {
            Cell::decode(value).map(|_| ())
        }
        KIND_PALETTE if key.buffer == 0 && key.index <= 255 && value.len() == 3 => Ok(()),
        KIND_HYPERLINK if key.buffer == 0 && (1..=u32::MAX as u64).contains(&key.index) => {
            let mut r = Reader::new(value);
            let (id_param, uri) = (r.blob()?, r.blob()?);
            r.finish()?;
            if id_param.len() <= 1024 && uri.len() <= 16_384 {
                Ok(())
            } else {
                bad
            }
        }
        _ => bad,
    }
}

impl State {
    /// §5.9 and §16. A state is whole when every key that must exist does,
    /// none exists that must not, and every value is well formed.
    ///
    /// Why it must be whole: a capture is where a reader starts, with no
    /// earlier record to fill a gap from.
    pub fn validate(&self) -> Result<()> {
        let (cols, rows) = self.dims();
        check_geometry(cols, rows).map_err(|_| Error::Corrupt)?;
        let mut counts = [0u64; 6];
        let mut links_used = Vec::new();
        for (key, value) in self.iter() {
            check_entry(key, value, cols, rows)?;
            counts[key.kind as usize] += 1;
            if key.kind == KIND_CELL {
                // The style's link id is the last four bytes of the style.
                let id = u32::from_le_bytes(value[23..27].try_into().unwrap());
                if id != 0 {
                    links_used.push(id);
                }
            }
        }
        let cells = 2 * cols as u64 * rows as u64;
        // Keys are unique and each was checked to be in range, so the right
        // count of a kind means every key of that kind is present.
        let complete = counts[KIND_GLOBAL as usize] == 6
            && counts[KIND_CURSOR as usize] == 2
            && counts[KIND_ROW as usize] == 2 * rows as u64
            && counts[KIND_CELL as usize] == cells
            && counts[KIND_PALETTE as usize] == 256;
        if !complete || links_used.iter().any(|id| !self.map.contains_key(&Key::hyperlink(*id))) {
            return Err(Error::Corrupt);
        }
        // §5.7, invariant 2: a wide leading cell and its continuation always
        // appear as an adjacent pair on the same row.
        for buf in 0..2u8 {
            for row in 0..rows {
                let mut col = 0u32;
                while col < cols {
                    let c = self.cell(buf, row, col)?;
                    if c.role == crate::cell::ROLE_CONTINUATION {
                        return Err(Error::Corrupt);
                    }
                    if c.role == crate::cell::ROLE_LEADING && c.width == 2 {
                        if col + 1 >= cols {
                            return Err(Error::Corrupt);
                        }
                        let next = self.cell(buf, row, col + 1)?;
                        if next.role != crate::cell::ROLE_CONTINUATION || next.width != 0 {
                            return Err(Error::Corrupt);
                        }
                        col += 2;
                    } else {
                        col += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// §5.2: the count of entries, then each key and its value as a blob, in
    /// key order.
    pub fn encode_anchor(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len() * 48);
        put_u32(&mut out, self.len() as u32);
        for (key, value) in self.iter() {
            key.put(&mut out);
            put_blob(&mut out, value);
        }
        out
    }

    pub fn decode_anchor(bytes: &[u8]) -> Result<State> {
        let mut r = Reader::new(bytes);
        let count = r.u32()?;
        let mut map = BTreeMap::new();
        let mut last: Option<Key> = None;
        for _ in 0..count {
            let key = Key::get(&mut r)?;
            // §16.4: strictly increasing, so no key is given twice and no
            // order but one is accepted.
            if last.is_some_and(|l| key <= l) {
                return Err(Error::Corrupt);
            }
            last = Some(key);
            map.insert(key, r.blob()?.to_vec());
        }
        r.finish()?;
        let state = State { map };
        state.validate()?;
        Ok(state)
    }
}
