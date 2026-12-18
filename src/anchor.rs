//! §5.2, §5.9, §16: a full capture of the state ("anchor") as bytes, and the
//! checks that make a state trustworthy.
//!
//! An anchor holds the whole map: every entry but the cells in key order,
//! then the cells in planes (`encode_anchor`). Nothing in it refers to
//! anything outside it: a reader can start from any anchor without the
//! history that led to it, which is what makes seeking to a second cheap.

use std::collections::BTreeMap;

use crate::cell::{Cell, Cursor, RowMeta, ROW_SPATIAL};
use crate::key::{
    Key, G_ACTIVE, G_COLORS, G_DIMS, G_MODES, G_MOUSE, G_TITLE, KIND_CELL, KIND_CURSOR, KIND_GLOBAL, KIND_HYPERLINK,
    KIND_PALETTE, KIND_ROW,
};
use crate::state::{check_geometry, State};
use crate::style::Style;
use crate::wire::{put_blob, put_u16, put_u32, Reader};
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
        for buf in 0..2u8 {
            for row in 0..rows {
                self.check_pairs(buf, row)?;
            }
        }
        Ok(())
    }

    /// One row checked as `validate` checks it: its metadata and its cells
    /// well formed and all there, each link a cell names present, and its
    /// wide cells in pairs. For a state that was whole before a change
    /// touched this row and kept every key (`checked.rs`).
    pub(crate) fn check_row(&self, buf: u8, row: u32) -> Result<()> {
        let (cols, rows) = self.dims();
        let meta = Key::row(buf, row);
        check_entry(&meta, self.get(&meta).ok_or(Error::Corrupt)?, cols, rows)?;
        let mut count = 0;
        for (key, value) in self.map.range(Key::cell(buf, row, 0)..Key::cell(buf, row + 1, 0)) {
            check_entry(key, value, cols, rows)?;
            let id = u32::from_le_bytes(value[23..27].try_into().unwrap());
            if id != 0 && !self.map.contains_key(&Key::hyperlink(id)) {
                return Err(Error::Corrupt);
            }
            count += 1;
        }
        if count != cols {
            return Err(Error::Corrupt);
        }
        self.check_pairs(buf, row)
    }

    /// §5.7, invariant 2: a wide leading cell and its continuation always
    /// appear as an adjacent pair on the same row.
    fn check_pairs(&self, buf: u8, row: u32) -> Result<()> {
        let (cols, _) = self.dims();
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
        Ok(())
    }

    // Only a host placeholder has both buffers marked spatial with all
    // other values at their defaults. A changed palette alone disqualifies it.
    fn empty_spatial(&self) -> bool {
        let (cols, rows) = self.dims();
        if u64::from(cols) * u64::from(rows) > EMPTY_LIMIT {
            return false;
        }
        let row = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() }.encode();
        let cell = Cell::empty().encode().expect("empty cell");
        self.iter().all(|(k, value)| match k.kind {
            KIND_CELL => value == cell,
            KIND_ROW => value == row,
            KIND_HYPERLINK => false,
            KIND_GLOBAL if k.index == G_DIMS => true,
            KIND_GLOBAL if k.index == G_TITLE => value.is_empty(),
            _ => value.iter().all(|&b| b == 0),
        })
    }

    /// A13 bounds replay work by the full capture size. The empty marker
    /// reconstructs both grids, all row metadata and the default palette.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn checkpoint(&self) -> (Vec<u8>, u64) {
        let bytes = self.encode_anchor();
        let size = if bytes.starts_with(&[0; 4]) {
            let (cols, rows) = self.dims();
            let entry = (Key::LEN + 4) as u64;
            let globals = 6 * entry + 27;
            let cursors = 2 * (entry + Cursor::LEN as u64);
            let palette = 256 * (entry + 3);
            let grids = 2 * u64::from(rows) * (entry + RowMeta::LEN as u64 + u64::from(cols));
            4 + globals + cursors + palette + grids
        } else {
            bytes.len() as u64
        };
        (bytes, size)
    }

    /// §5.2: every entry but the cells, in key order, then the cells in
    /// three planes: one shape byte per cell, the styles that are not the
    /// default, and the texts. The state must be whole (`validate`).
    ///
    /// Why planes: a screen is mostly blank or in a few styles, and runs of
    /// alike bytes compress far better than the same cells as key-value
    /// entries, each with its own key.
    pub fn encode_anchor(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.empty_spatial() {
            let (cols, rows) = self.dims();
            put_u32(&mut out, 0);
            put_u32(&mut out, cols);
            put_u32(&mut out, rows);
            return out;
        }
        let (mut shapes, mut styles, mut texts) = (Vec::new(), Vec::new(), Vec::new());
        put_u32(&mut out, self.iter().filter(|(key, _)| key.kind != KIND_CELL).count() as u32);
        for (key, value) in self.iter() {
            if key.kind != KIND_CELL {
                key.put(&mut out);
                put_blob(&mut out, value);
                continue;
            }
            // §5.7: role, width, meaningful, style (24 bytes), text_len,
            // four inline text bytes, then the rest of the text.
            let style = &value[3..27];
            let length = u16::from_le_bytes([value[27], value[28]]);
            let mut shape = value[0] | value[1] << 2 | value[2] << 4;
            if style.iter().any(|b| *b != 0) {
                shape |= SHAPE_STYLED;
                styles.extend_from_slice(style);
            }
            if length > 0 {
                shape |= SHAPE_TEXT;
                put_u16(&mut texts, length);
                texts.extend_from_slice(&value[29..29 + usize::from(length).min(4)]);
                texts.extend_from_slice(&value[Cell::LEN..]);
            }
            shapes.push(shape);
        }
        [out, shapes, styles, texts].concat()
    }

    pub fn decode_anchor(bytes: &[u8]) -> Result<State> {
        let mut r = Reader::new(bytes);
        let count = r.u32()?;
        if count == 0 {
            let (cols, rows) = (r.u32()?, r.u32()?);
            r.finish()?;
            check_geometry(cols, rows).map_err(|_| Error::Corrupt)?;
            if u64::from(cols) * u64::from(rows) > EMPTY_LIMIT {
                return Err(Error::Corrupt);
            }
            let mut state = State::new(cols, rows)?;
            let meta = RowMeta { ending: ROW_SPATIAL, ..RowMeta::default() }.encode();
            for buffer in 0..2 {
                for row in 0..rows {
                    state.map.insert(Key::row(buffer, row), meta.clone());
                }
            }
            return Ok(state);
        }
        let mut map = BTreeMap::new();
        let mut last: Option<Key> = None;
        for _ in 0..count {
            let key = Key::get(&mut r)?;
            // §16.4: strictly increasing, so no key is given twice and no
            // order but one is accepted. Cells come after, in planes.
            if key.kind == KIND_CELL || last.is_some_and(|l| key <= l) {
                return Err(Error::Corrupt);
            }
            last = Some(key);
            map.insert(key, r.blob()?.to_vec());
        }
        let dims = map.get(&Key::global(G_DIMS)).ok_or(Error::Corrupt)?;
        check_entry(&Key::global(G_DIMS), dims, 0, 0)?;
        let cols = u32::from_le_bytes(dims[0..4].try_into().unwrap());
        let rows = u32::from_le_bytes(dims[4..8].try_into().unwrap());
        // One shape byte per cell must be there before anything is built
        // from the count: the dimensions alone are not trusted with memory.
        let shapes = r.bytes(2 * cols as usize * rows as usize)?;
        let styled = shapes.iter().filter(|shape| *shape & SHAPE_STYLED != 0).count();
        let mut styles = Reader::new(r.bytes(24 * styled)?);
        let mut shape = shapes.iter();
        for buffer in 0..2u8 {
            for row in 0..rows {
                for col in 0..cols {
                    let &bits = shape.next().ok_or(Error::Corrupt)?;
                    // One cell, one encoding: no unused bit, no default
                    // style given as a style, no empty text given as text.
                    let style = if bits & SHAPE_STYLED != 0 { Style::get(&mut styles)? } else { Style::default() };
                    let text = if bits & SHAPE_TEXT != 0 {
                        let length = r.u16()?;
                        r.bytes(length.into())?.to_vec()
                    } else {
                        Vec::new()
                    };
                    if bits & SHAPE_UNUSED != 0
                        || (bits & SHAPE_STYLED != 0 && style == Style::default())
                        || (bits & SHAPE_TEXT != 0 && text.is_empty()) {
                        return Err(Error::Corrupt);
                    }
                    let cell = Cell { role: bits & 3, width: bits >> 2 & 3, meaningful: bits & SHAPE_MEANINGFUL != 0, style, text };
                    map.insert(Key::cell(buffer, row, col), cell.encode()?);
                }
            }
        }
        styles.finish()?;
        r.finish()?;
        let state = State { map };
        state.validate()?;
        Ok(state)
    }
}

/// A cell's shape byte in an anchor: bits 0-1 its role, 2-3 its width, then
/// these.
const SHAPE_MEANINGFUL: u8 = 1 << 4;
const SHAPE_STYLED: u8 = 1 << 5;
const SHAPE_TEXT: u8 = 1 << 6;
const SHAPE_UNUSED: u8 = 1 << 7;


// Bound expansion from twelve bytes of untrusted input. Larger grids
// carry the ordinary shape plane so the decoder checks it before allocation.
const EMPTY_LIMIT: u64 = 65536;
