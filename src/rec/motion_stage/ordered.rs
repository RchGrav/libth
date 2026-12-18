//! Keep the order of real mutations while comparing rows for motion.
//! Runs share one allocation and never bridge unchanged cells.
use super::*;

#[derive(Default)]
pub(super) struct Writes {
    cells: Vec<Cell>,
    runs: Vec<(u16, u16, usize)>,
}

impl Writes {
    pub fn push(&mut self, row: u16, col: u16, cell: Cell) {
        if !matches!(self.runs.last(), Some(&(r, c, first))
            if row == r && usize::from(c) + self.cells.len() - first == usize::from(col))
        {
            self.runs.push((row, col, self.cells.len()));
        }
        self.cells.push(cell);
    }

    pub fn emit(&self, body: &mut Vec<u8>, w: &mut MoveWriter, frame: &mut Frame) -> Result<()> {
        for (i, &(row, col, first)) in self.runs.iter().enumerate() {
            let end = self.runs.get(i + 1).map_or(self.cells.len(), |r| r.2);
            w.write(body, frame, row, col, &self.cells[first..end])?;
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        self.cells.clear();
        self.runs.clear();
    }
    pub fn memory_bytes(&self) -> usize {
        self.cells.capacity() * std::mem::size_of::<Cell>()
            + self.runs.capacity() * std::mem::size_of::<(u16, u16, usize)>()
    }
}

impl MotionStage {
    pub fn full(&self) -> bool {
        self.writes.cells.len() >= 65536
    }

    pub fn changed_in_order(&self) -> bool {
        !self.writes.cells.is_empty()
    }

    pub(super) fn resolve(
        &mut self,
        body: &mut Vec<u8>,
        glyphs: &mut Glyphs,
        old: Option<&Glyphs>,
    ) -> Result<()> {
        if old.is_none() && self.pending_glyphs.is_empty() {
            return Ok(());
        }
        let mut resolve = |cell: &mut Cell| -> Result<()> {
            let g = cell[L_GLYPH];
            let text = if g & PENDING_BIT != 0 {
                &self.pending_glyphs[(g & !PENDING_BIT) as usize][..]
            } else if let Some(previous) = old.filter(|_| g >= FIRST_DEFINED) {
                previous.text(g).ok_or(Error::Corrupt)?
            } else {
                return Ok(());
            };
            cell[L_GLYPH] = match glyphs.find(text) {
                Some(id) => id,
                None => {
                    MoveWriter::define(body, text);
                    glyphs.define(text).map_err(|_| Error::InvalidArg)?
                }
            };
            Ok(())
        };
        // A transient glyph can disappear before the final row comparison.
        for cell in &mut self.writes.cells {
            resolve(cell)?;
        }
        for (r, row) in self.staged_rows.iter_mut().enumerate() {
            if self.dirty[r] {
                let mut h = 0;
                for (c, cell) in row.iter_mut().flatten().enumerate() {
                    resolve(cell)?;
                    h ^= cell_hash(c as u16, cell);
                }
                self.staged_hashes[r] = h;
            }
        }
        Ok(())
    }
}
