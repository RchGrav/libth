use super::super::{color::attr, layers::L_ATTR, spinner::SPINNER_PREFIX};
use super::{PinotRecorder, PinotVt, Screen};

impl PinotVt {
    /// The alternate screen is a fixed grid. A resize can be the last
    /// event of the session, with no application redraw after SIGWINCH.
    pub(super) fn resize_alt(&mut self, rec: &mut PinotRecorder, rows: u16, cols: u16) {
        if self.active == 0 {
            self.alt = Screen::empty(rows, cols);
            return;
        }
        self.apply_spinner_sync(rec);
        // The resize barrier drops spinner tracking. Keep the last actual
        // glyph in the retained picture instead of a running animation.
        for r in 0..self.alt.rows {
            if !rec.has_active_spinners() {
                break;
            }
            for (c, text) in rec.spinners.take_row_active(self.active, r) {
                let mut cell = self.alt.get_cell(r, c);
                if rec.glyphs.raw_entry(cell[0]).starts_with(SPINNER_PREFIX) {
                    cell[0] = rec.glyphs.intern(&text);
                    self.alt.set_cell(r, c, cell);
                }
            }
        }

        // Consume trailing blank rows first, as libvterm does. Scroll
        // only enough to retain the cursor and the last occupied row.
        let first = (rows..self.alt.rows)
            .rev()
            .find(|&r| r == self.cursor_row || !self.alt.row_is_blank(r))
            .map_or(0, |r| r + 1 - rows);
        self.cursor_row = self.cursor_row.saturating_sub(first);
        if self.alt.cols == cols {
            let width = usize::from(cols);
            let height = usize::from(rows);
            if first > 0 {
                let start = usize::from(first);
                self.alt
                    .data
                    .copy_within(start * width..(start + height) * width, 0);
                self.alt.wraps.copy_within(start..start + height, 0);
            }
            self.alt.data.resize(height * width, [0; 6]);
            self.alt.wraps.resize(height, false);
            self.alt.rows = rows;
        } else {
            let mut resized = Screen::new(rows, cols);
            resized.copy_rows_window(&self.alt, first, 0, rows);
            if cols < self.alt.cols {
                // libvterm reports width one when the trailing cell was clipped.
                for row in resized.data.chunks_exact_mut(usize::from(cols)) {
                    row[usize::from(cols) - 1][L_ATTR] &= !attr::WIDE_LEAD;
                }
            }
            self.alt = resized;
        }
    }
}
