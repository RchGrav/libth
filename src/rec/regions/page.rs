//! Page through the same rows as terminal scrollback, joining continuations.
//! Count boundaries from wrap bits and decode only the requested rows.
use super::{metadata, wrapped, Frame, History, Playhead, Recording};
use crate::{io::Storage, reader::Reader, Error, Result};

pub(super) fn append(
    rec: &Recording,
    frame: &Frame,
    row: u16,
    end: u16,
    text: &mut String,
) -> Result<()> {
    if row >= frame.rows || end > frame.cols {
        return Err(Error::Corrupt);
    }
    let screen = &frame.screens[frame.active as usize];
    let mut wide = false;
    for col in 0..end {
        let cell = screen.cell(frame.index(row, col));
        let bytes = rec.text(cell[0]).ok_or(Error::Corrupt)?;
        if cell[3] & crate::style::FLAG_CONCEAL != 0 {
            if !wide {
                text.push(' ');
            }
        } else if !bytes.is_empty() {
            text.push_str(std::str::from_utf8(bytes).map_err(|_| Error::Corrupt)?);
        } else if !wide {
            text.push(' ');
        }
        wide = !bytes.is_empty() && cell[3] >> 12 & 3 == 2;
    }
    Ok(())
}

impl Recording {
    /// Read terminal output across process launches, in run order. An
    /// absent offset chooses the final page. The callback receives the
    /// message offset, run id, optional unwrapped live row, and text.
    pub fn run_text_page<S: Storage>(
        &mut self,
        runs: &Reader<S>,
        offset: Option<usize>,
        limit: usize,
        mut visit: impl FnMut(usize, u64, Option<u16>, &str) -> bool,
    ) -> Result<usize> {
        let count = runs.committed_run_count()?;
        let end = self.end_ns()?;
        let saved = self.window;
        let result = (|| {
            let mut total = 0usize;
            let mut start = offset;
            let mut left = limit;
            // A tail read needs a count first. This pass decodes no evicted rows.
            if start.is_none() {
                for id in 1..=count {
                    self.window = Some(runs.run_window(id, Some(end))?.0);
                    total += self.text_page(0, 0, false, |_, _, _| false)?;
                }
                start = Some(total.saturating_sub(limit));
                total = 0;
            }
            for id in 1..=count {
                self.window = Some(runs.run_window(id, Some(end))?.0);
                let skip = start.unwrap_or_default().saturating_sub(total);
                total += self.text_page(skip, left, false, |i, row, text| {
                    let more = visit(total + i, id, row, text);
                    left = if more { left - 1 } else { 0 };
                    more
                })?;
            }
            Ok(total)
        })();
        self.window = saved;
        result
    }

    /// Identify exact search matches on the final screen of each run
    /// without reconstructing earlier evicted rows.
    pub fn visit_screen_lines<S: Storage>(
        &mut self,
        runs: &Reader<S>,
        mut visit: impl FnMut(usize, u64, u16, &str) -> bool,
    ) -> Result<()> {
        let end = self.end_ns()?;
        let saved = self.window;
        let result = (|| {
            let mut total = 0;
            let mut more = true;
            for id in 1..=runs.committed_run_count()? {
                self.window = Some(runs.run_window(id, Some(end))?.0);
                total += self.text_page(0, usize::MAX, true, |i, row, text| {
                    if let Some(y) = row {
                        more = visit(total + i, id, y, text);
                    }
                    more
                })?;
                if !more {
                    break;
                }
            }
            Ok(())
        })();
        self.window = saved;
        result
    }

    fn text_page(
        &mut self,
        offset: usize,
        limit: usize,
        only_screen: bool,
        mut visit: impl FnMut(usize, Option<u16>, &str) -> bool,
    ) -> Result<usize> {
        let mut ph = Playhead::default();
        let time = self.window.ok_or(Error::NotFound)?.end_ns;
        if self.starts().is_empty() {
            return Ok(0);
        }
        ph.seek(self, time, false)?;
        let mut history = History::default();
        history.select(self, &ph)?;
        let f = ph.frame().ok_or(Error::NotFound)?;
        let (terminal, wraps, _) = metadata(f);
        let screen = &f.screens[f.active as usize];
        let last = (0..f.rows).rfind(|&y| (0..f.cols).any(|x| screen.cell(f.index(y, x))[0] != 0));
        let live = last.map_or(0, |row| usize::from(row) + 1);
        let count = history.rows.len() + live;
        let ends = |i: usize| {
            if i + 1 == count {
                return true;
            }
            if let Some(row) = history.rows.get(i) {
                return !row.wrapped;
            }
            !terminal || !wrapped(wraps, (i - history.rows.len()) as u16)
        };
        let total = (0..count).filter(|&i| ends(i)).count();
        let start = offset;
        if limit == 0 || start >= total {
            return Ok(total);
        }
        let mut line = 0usize;
        let mut text = String::new();
        let mut reader = Playhead::default();
        for i in 0..count {
            if line >= start.saturating_add(limit) {
                break;
            }
            if line >= start && (!only_screen || i >= history.rows.len()) {
                if let Some(&r) = history.rows.get(i) {
                    let frame = r.seek(&mut reader, self)?;
                    append(self, frame, r.y, r.end.unwrap_or(frame.cols), &mut text)?;
                } else {
                    if self.shown() != Some(ph.position()?.0) {
                        self.prepare_chunk(ph.position()?.0)?;
                    }
                    append(self, f, (i - history.rows.len()) as u16, f.cols, &mut text)?;
                }
            }
            if ends(i) {
                let row = (i >= history.rows.len() && (i == 0 || ends(i - 1)))
                    .then(|| (i - history.rows.len()) as u16);
                if line >= start && !visit(line, row, text.trim_end_matches(' ')) {
                    break;
                }
                text.clear();
                line += 1;
            }
        }
        Ok(total)
    }
}
