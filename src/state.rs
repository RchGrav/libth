//! §5: the canonical terminal state. One sorted map from key to bytes holds
//! everything a terminal shows: its size, both buffers' cells and rows, the
//! cursors, the modes, the palette and the links.
//!
//! Why one map of bytes and not a struct of grids: a change is then the same
//! three operations for every kind of thing (§6.1), a full capture is the
//! map written out in order (§5.2), and the difference between two states is
//! a walk down two sorted lists.

use std::collections::BTreeMap;

use crate::cell::{blank_normal_form, normalized_blank, Cell, Cursor, RowMeta, ROW_SPATIAL};
use crate::key::{Key, G_ACTIVE, G_COLORS, G_DIMS, G_MODES, G_MOUSE, G_TITLE, KIND_CELL};
use crate::wire::put_blob;
use crate::{Error, Result};

/// §16.3: the most a state may hold, so that a forged archive cannot ask for
/// an allocation it has no right to.
pub const MAX_SIDE: u32 = 32_768;
pub const MAX_CELLS: u64 = 16_777_216;

pub fn check_geometry(cols: u32, rows: u32) -> Result<()> {
    let ok = (1..=MAX_SIDE).contains(&cols) && (1..=MAX_SIDE).contains(&rows) && cols as u64 * rows as u64 <= MAX_CELLS;
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidArg)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct State {
    pub(crate) map: BTreeMap<Key, Vec<u8>>,
}

fn dims_bytes(cols: u32, rows: u32) -> Vec<u8> {
    let mut v = cols.to_le_bytes().to_vec();
    v.extend_from_slice(&rows.to_le_bytes());
    v
}

impl State {
    /// A complete state of that size with every value zero: empty cells, a
    /// black palette, the cursor hidden at the origin.
    ///
    /// Why zero and not a terminal's usual defaults: the library cannot know
    /// the host terminal's palette or modes, and a guess would be recorded
    /// as if it had been observed. The host sets what its terminal has.
    pub fn new(cols: u32, rows: u32) -> Result<State> {
        check_geometry(cols, rows)?;
        let mut map = BTreeMap::new();
        map.insert(Key::global(G_DIMS), dims_bytes(cols, rows));
        map.insert(Key::global(G_ACTIVE), vec![0]);
        map.insert(Key::global(G_MODES), vec![0; 8]);
        map.insert(Key::global(G_MOUSE), vec![0]);
        map.insert(Key::global(G_TITLE), Vec::new());
        map.insert(Key::global(G_COLORS), vec![0; 9]);
        for i in 0..=255u8 {
            map.insert(Key::palette(i), vec![0; 3]);
        }
        let mut s = State { map };
        for buffer in 0..2 {
            s.map.insert(Key::cursor(buffer), Cursor::default().encode());
            s.fill(buffer, 0..rows, 0..cols)?;
        }
        Ok(s)
    }

    /// Empty cells for that block, and blank metadata for any of its rows
    /// that has none yet.
    fn fill(&mut self, buffer: u8, rows: std::ops::Range<u32>, cols: std::ops::Range<u32>) -> Result<()> {
        let blank = Cell::empty().encode()?;
        for row in rows {
            self.map.entry(Key::row(buffer, row)).or_insert_with(|| RowMeta::default().encode());
            for col in cols.clone() {
                self.map.insert(Key::cell(buffer, row, col), blank.clone());
            }
        }
        Ok(())
    }

    /// Columns, then rows. (0, 0) when the size is not readable, which only
    /// happens in the middle of a transaction that is about to be refused.
    pub fn dims(&self) -> (u32, u32) {
        match self.map.get(&Key::global(G_DIMS)) {
            Some(v) if v.len() == 8 => {
                (u32::from_le_bytes(v[0..4].try_into().unwrap()), u32::from_le_bytes(v[4..8].try_into().unwrap()))
            }
            _ => (0, 0),
        }
    }

    pub fn get(&self, key: &Key) -> Option<&[u8]> {
        self.map.get(key).map(Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key, &[u8])> {
        self.map.iter().map(|(k, v)| (k, v.as_slice()))
    }

    pub fn active_buffer(&self) -> u8 {
        self.get(&Key::global(G_ACTIVE)).and_then(|v| v.first().copied()).unwrap_or(0)
    }

    pub fn cursor(&self, buffer: u8) -> Result<Cursor> {
        Cursor::decode(self.get(&Key::cursor(buffer)).ok_or(Error::NotFound)?)
    }

    pub fn cell(&self, buffer: u8, row: u32, col: u32) -> Result<Cell> {
        Cell::decode(self.get(&Key::cell(buffer, row, col)).ok_or(Error::NotFound)?)
    }

    pub fn row_meta(&self, buffer: u8, row: u32) -> Result<RowMeta> {
        RowMeta::decode(self.get(&Key::row(buffer, row)).ok_or(Error::NotFound)?)
    }

    fn in_bounds(&self, buffer: u8, row: u32, col: u32) -> Result<()> {
        let (cols, rows) = self.dims();
        if buffer > 1 || row >= rows || col >= cols {
            return Err(Error::InvalidArg);
        }
        Ok(())
    }

    // The setters. The host builds the state its terminal is in with these,
    // and the difference between two states is what it records (change.rs).

    /// On a spatial row a blank is kept in its normal form (§5.7), as the
    /// writer records it. Why: a host that diffs its state against the
    /// writer's (`diff`) would otherwise find every such blank changed, on
    /// every transaction.
    pub fn set_cell(&mut self, buffer: u8, row: u32, col: u32, cell: &Cell) -> Result<()> {
        self.in_bounds(buffer, row, col)?;
        let key = Key::cell(buffer, row, col);
        let normal = if self.on_spatial_row(&key) { blank_normal_form(cell) } else { None };
        let bytes = normal.as_ref().unwrap_or(cell).encode().map_err(|_| Error::InvalidArg)?;
        self.map.insert(key, bytes);
        Ok(())
    }

    /// A row that becomes spatial puts its blanks in their normal form.
    pub fn set_row_meta(&mut self, buffer: u8, row: u32, meta: &RowMeta) -> Result<()> {
        self.in_bounds(buffer, row, 0)?;
        let cols = self.dims().0;
        if meta.ending > ROW_SPATIAL || meta.used_columns > cols {
            return Err(Error::InvalidArg);
        }
        let was_spatial = self.row_meta(buffer, row).is_ok_and(|m| m.ending == ROW_SPATIAL);
        self.map.insert(Key::row(buffer, row), meta.encode());
        if meta.ending == ROW_SPATIAL && !was_spatial {
            self.normalize_row(buffer, row, cols)?;
        }
        Ok(())
    }

    pub fn set_cursor(&mut self, buffer: u8, cursor: &Cursor) -> Result<()> {
        self.in_bounds(buffer, cursor.row, cursor.column)?;
        if cursor.shape > 2 {
            return Err(Error::InvalidArg);
        }
        self.map.insert(Key::cursor(buffer), cursor.encode());
        Ok(())
    }

    pub fn set_active_buffer(&mut self, buffer: u8) -> Result<()> {
        if buffer > 1 {
            return Err(Error::InvalidArg);
        }
        self.map.insert(Key::global(G_ACTIVE), vec![buffer]);
        Ok(())
    }

    /// §5.4: bits 0 to 9 are defined; the rest must stay zero.
    pub fn set_modes(&mut self, flags: u64) -> Result<()> {
        if flags >> 10 != 0 {
            return Err(Error::InvalidArg);
        }
        self.map.insert(Key::global(G_MODES), flags.to_le_bytes().to_vec());
        Ok(())
    }

    pub fn set_mouse(&mut self, mode: u8) -> Result<()> {
        if mode > 3 {
            return Err(Error::InvalidArg);
        }
        self.map.insert(Key::global(G_MOUSE), vec![mode]);
        Ok(())
    }

    pub fn set_title(&mut self, title: &[u8]) -> Result<()> {
        if title.len() > 65_536 {
            return Err(Error::InvalidArg);
        }
        self.map.insert(Key::global(G_TITLE), title.to_vec());
        Ok(())
    }

    /// Foreground, background and cursor, three bytes each.
    pub fn set_default_colors(&mut self, rgb: [u8; 9]) {
        self.map.insert(Key::global(G_COLORS), rgb.to_vec());
    }

    pub fn set_palette(&mut self, index: u8, rgb: [u8; 3]) {
        self.map.insert(Key::palette(index), rgb.to_vec());
    }

    pub fn set_hyperlink(&mut self, id: u32, id_param: &[u8], uri: &[u8]) -> Result<()> {
        if id == 0 || id_param.len() > 1024 || uri.len() > 16_384 {
            return Err(Error::InvalidArg);
        }
        let mut v = Vec::with_capacity(8 + id_param.len() + uri.len());
        put_blob(&mut v, id_param);
        put_blob(&mut v, uri);
        self.map.insert(Key::hyperlink(id), v);
        Ok(())
    }

    /// Both buffers take the new size. What falls outside is dropped; what
    /// is new is empty. A cursor left outside is brought to the nearest edge.
    pub fn resize(&mut self, cols: u32, rows: u32) -> Result<()> {
        check_geometry(cols, rows)?;
        let (old_cols, old_rows) = self.dims();
        self.map.retain(|k, _| match (k.row_of(), k.col_of()) {
            (Some(r), Some(c)) => r < rows && c < cols,
            (Some(r), None) => r < rows,
            _ => true,
        });
        self.map.insert(Key::global(G_DIMS), dims_bytes(cols, rows));
        for buffer in 0..2 {
            let kept_rows = old_rows.min(rows);
            self.fill(buffer, 0..kept_rows, old_cols.min(cols)..cols)?;
            self.fill(buffer, kept_rows..rows, 0..cols)?;
            for row in 0..rows {
                let mut meta = self.row_meta(buffer, row)?;
                if meta.used_columns > cols {
                    meta.used_columns = cols;
                    self.map.insert(Key::row(buffer, row), meta.encode());
                }
            }
            let mut cur = self.cursor(buffer)?;
            if cur.row >= rows || cur.column >= cols {
                cur.row = cur.row.min(rows - 1);
                cur.column = cur.column.min(cols - 1);
                self.map.insert(Key::cursor(buffer), cur.encode());
            }
        }
        Ok(())
    }

    /// §5.7, invariant 3, for a whole state: what a spatial span starts from.
    pub fn normalize_spatial_blanks(&mut self) -> Result<()> {
        let (cols, rows) = self.dims();
        for buffer in 0..2 {
            for row in 0..rows {
                if self.row_meta(buffer, row)?.ending == ROW_SPATIAL {
                    self.normalize_row(buffer, row, cols)?;
                }
            }
        }
        Ok(())
    }

    /// The keys of the cells this changed.
    pub(crate) fn normalize_row(&mut self, buffer: u8, row: u32, cols: u32) -> Result<Vec<Key>> {
        let mut changed = Vec::new();
        for col in 0..cols {
            let key = Key::cell(buffer, row, col);
            let fixed = match self.map.get(&key) {
                Some(v) => normalized_blank(v)?,
                None => None,
            };
            if let Some(v) = fixed {
                self.map.insert(key, v);
                changed.push(key);
            }
        }
        Ok(changed)
    }

    /// Whether the row a cell key is on is a spatial row.
    pub(crate) fn on_spatial_row(&self, key: &Key) -> bool {
        key.kind == KIND_CELL
            && key
                .row_of()
                .and_then(|row| self.row_meta(key.buffer, row).ok())
                .is_some_and(|m| m.ending == ROW_SPATIAL)
    }
}
