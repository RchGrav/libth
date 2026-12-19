//! A projected viewport for native playback. Only distinct visible cells
//! own text. The two grids index them through lazily allocated byte planes.
use crate::cell::{blank_normal_form, Cell, Cursor, RowMeta, ROW_SPATIAL};
use crate::rec::plane::Layer;
use crate::{Error, Result};
use std::{collections::HashMap, sync::Arc};

pub const MAX_SIDE: u32 = 32_768;
pub const MAX_CELLS: u64 = 4_194_304;

pub fn check_geometry(cols: u32, rows: u32) -> Result<()> {
    if !(1..=MAX_SIDE).contains(&cols)
        || !(1..=MAX_SIDE).contains(&rows)
        || u64::from(cols) * u64::from(rows) > MAX_CELLS
    {
        return Err(Error::InvalidArg);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct State {
    cols: u32,
    rows: u32,
    active: u8,
    grid: [Layer; 2],
    meta: [Vec<RowMeta>; 2],
    cursors: [Cursor; 2],
    cells: Vec<(Arc<Cell>, usize)>,
    ids: HashMap<Arc<Cell>, u32>,
    free: Vec<u32>,
    title: Vec<u8>,
}

impl State {
    pub fn new(cols: u32, rows: u32) -> Result<Self> {
        check_geometry(cols, rows)?;
        let blank = Arc::new(Cell::empty());
        Ok(Self {
            cols,
            rows,
            active: 0,
            grid: std::array::from_fn(|_| Layer::new((cols * rows) as usize)),
            meta: std::array::from_fn(|_| vec![RowMeta::default(); rows as usize]),
            cursors: [Cursor::default(); 2],
            cells: vec![(blank.clone(), 0)],
            ids: HashMap::from([(blank, 0)]),
            free: Vec::new(),
            title: Vec::new(),
        })
    }
    pub fn dims(&self) -> (u32, u32) {
        (self.cols, self.rows)
    }
    pub fn allocated_cell_bytes(&self) -> usize {
        self.grid.iter().map(Layer::bytes).sum()
    }
    pub fn active_buffer(&self) -> u8 {
        self.active
    }
    fn index(&self, buffer: u8, row: u32, col: u32) -> Result<usize> {
        if buffer > 1 || row >= self.rows || col >= self.cols {
            return Err(Error::InvalidArg);
        }
        Ok((row * self.cols + col) as usize)
    }
    pub fn cell_ref(&self, buffer: u8, row: u32, col: u32) -> Result<&Cell> {
        let i = self.index(buffer, row, col)?;
        Ok(&self.cells[self.grid[buffer as usize].get(i) as usize].0)
    }
    pub fn cell(&self, buffer: u8, row: u32, col: u32) -> Result<Cell> {
        self.cell_ref(buffer, row, col).cloned()
    }
    pub fn cursor(&self, buffer: u8) -> Result<Cursor> {
        self.cursors
            .get(buffer as usize)
            .copied()
            .ok_or(Error::InvalidArg)
    }
    pub fn row_meta(&self, buffer: u8, row: u32) -> Result<RowMeta> {
        self.index(buffer, row, 0)?;
        Ok(self.meta[buffer as usize][row as usize])
    }
    fn replace(&mut self, b: usize, i: usize, cell: &Cell) {
        let old = self.grid[b].get(i);
        if self.cells[old as usize].0.as_ref() == cell {
            return;
        }
        if old != 0 {
            let (value, refs) = &mut self.cells[old as usize];
            *refs -= 1;
            if *refs == 0 {
                self.ids.remove(value);
                self.free.push(old);
                self.cells[old as usize].0 = self.cells[0].0.clone();
            }
        }
        let id = if let Some(&id) = self.ids.get(cell) {
            id
        } else {
            let value = Arc::new(cell.clone());
            let id = if let Some(id) = self.free.pop() {
                self.cells[id as usize] = (value.clone(), 0);
                id
            } else {
                self.cells.push((value.clone(), 0));
                (self.cells.len() - 1) as u32
            };
            self.ids.insert(value, id);
            id
        };
        if id != 0 {
            self.cells[id as usize].1 += 1;
        }
        self.grid[b].set(i, id);
    }
    pub fn set_cell(&mut self, buffer: u8, row: u32, col: u32, cell: &Cell) -> Result<()> {
        let i = self.index(buffer, row, col)?;
        cell.check().map_err(|_| Error::InvalidArg)?;
        let b = buffer as usize;
        let normal = if self.meta[b][row as usize].ending == ROW_SPATIAL {
            blank_normal_form(cell)
        } else {
            None
        };
        self.replace(b, i, normal.as_ref().unwrap_or(cell));
        Ok(())
    }
    pub fn set_row_meta(&mut self, buffer: u8, row: u32, meta: &RowMeta) -> Result<()> {
        let i = self.index(buffer, row, 0)?;
        if meta.ending > ROW_SPATIAL || meta.used_columns > self.cols {
            return Err(Error::InvalidArg);
        }
        let b = buffer as usize;
        if meta.ending == ROW_SPATIAL && self.meta[b][row as usize].ending != ROW_SPATIAL {
            for j in i..i + self.cols as usize {
                if let Some(cell) = blank_normal_form(&self.cells[self.grid[b].get(j) as usize].0) {
                    self.replace(b, j, &cell);
                }
            }
        }
        self.meta[b][row as usize] = *meta;
        Ok(())
    }
    pub fn set_cursor(&mut self, buffer: u8, cursor: &Cursor) -> Result<()> {
        self.index(buffer, cursor.row, cursor.column)?;
        if cursor.shape > 2 {
            return Err(Error::InvalidArg);
        }
        self.cursors[buffer as usize] = *cursor;
        Ok(())
    }
    pub fn set_active_buffer(&mut self, b: u8) -> Result<()> {
        if b > 1 {
            return Err(Error::InvalidArg);
        }
        self.active = b;
        Ok(())
    }
    pub fn set_title(&mut self, title: &[u8]) -> Result<()> {
        if title.len() > 65536 {
            return Err(Error::InvalidArg);
        }
        self.title.clear();
        self.title.extend_from_slice(title);
        Ok(())
    }
    pub fn resize(&mut self, cols: u32, rows: u32) -> Result<()> {
        if (cols, rows) == self.dims() {
            return Ok(());
        }
        let mut next = Self::new(cols, rows)?;
        next.active = self.active;
        next.title = std::mem::take(&mut self.title);
        for b in 0..2 {
            let mut c = self.cursors[b];
            c.column = c.column.min(cols - 1);
            c.row = c.row.min(rows - 1);
            next.cursors[b] = c;
            for y in 0..self.rows.min(rows) as usize {
                let mut m = self.meta[b][y];
                m.used_columns = m.used_columns.min(cols);
                next.meta[b][y] = m;
                if self.grid[b].bytes() > 0 {
                    for x in 0..self.cols.min(cols) as usize {
                        let id = self.grid[b].get(y * self.cols as usize + x);
                        if id != 0 {
                            next.replace(b, y * cols as usize + x, &self.cells[id as usize].0);
                        }
                    }
                }
            }
        }
        *self = next;
        Ok(())
    }
}
