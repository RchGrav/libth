//! Shared conversion from a recording frame to terminal state.
use super::{
    file::Recording,
    frame::Frame,
    playhead::Playhead,
    regions::Regions,
    scrollback::{state_cell, SpatialScrollback},
};
use crate::{
    cell::{Cursor, RowMeta, ROW_SPATIAL},
    state::State,
    Error, Result,
};

/// A recording opened to play, and its stateful playhead.
pub struct Viewport {
    pub(crate) recording: Recording,
    pub(crate) playhead: Playhead,
    pub(crate) scrollback: SpatialScrollback,
    pub(crate) regions: Regions,
    /// What `fill` last wrote, and where: the next call
    /// writes only the cells that differ.
    pub(crate) filled: Option<(usize, u64, Frame)>,
}

impl Viewport {
    pub fn new(recording: Recording) -> Self {
        Self {
            recording,
            playhead: Playhead::default(),
            scrollback: SpatialScrollback::default(),
            regions: Regions::default(),
            filled: None,
        }
    }

    /// Restrict playback, scrollback and export to one launch. Following
    /// growth in the selected run preserves the current scroll position.
    pub fn select_run(&mut self, window: crate::run::RunWindow) {
        if self.recording.window.is_none_or(|old| old.id != window.id) {
            self.playhead.reset();
            self.scrollback.reset();
            self.regions = Regions::default();
            self.filled = None;
        }
        self.recording.window = Some(window);
    }

    /// Draw the active screen at a time in one run. A recording can have
    /// several runs. Never satisfy a seek from another run's last chunk.
    pub fn seek_in(
        &mut self,
        start_ns: u64,
        at_ns: u64,
        spread: bool,
        state: &mut State,
    ) -> Result<()> {
        if at_ns < start_ns {
            return Err(Error::InvalidArg);
        }
        self.playhead.seek(&mut self.recording, at_ns, spread)?;
        if self.recording.shown().ok_or(Error::NotFound)? < start_ns {
            return Err(Error::NotFound);
        }
        self.fill(state, None)
    }

    /// A playback buffer has a stable key. A search cut is independent of
    /// scroll positions and always needs a full frame.
    pub(crate) fn fill(&mut self, s: &mut State, key: Option<usize>) -> Result<()> {
        let f = self.playhead.frame().ok_or(Error::NotFound)?;
        let shown = self.recording.shown().ok_or(Error::NotFound)?;
        let (rows, cols) = (u32::from(f.rows), u32::from(f.cols));
        let old = self.filled.take().filter(|o| {
            Some(o.0) == key
                && o.1 == shown
                && (o.2.rows, o.2.cols, o.2.active) == (f.rows, f.cols, f.active)
                && s.dims() == (cols, rows)
        });
        if old.is_none() {
            s.resize(cols, rows)?;
            let meta = RowMeta {
                ending: ROW_SPATIAL,
                ..RowMeta::default()
            };
            for row in 0..rows {
                s.set_row_meta(f.active, row, &meta)?;
            }
        }
        s.set_active_buffer(f.active)?;
        let screen = &f.screens[usize::from(f.active)];
        for row in 0..f.rows {
            for col in 0..f.cols {
                let i = f.index(row, col);
                let (c, before) = (screen.cell(i), (col > 0).then(|| screen.cell(i - 1)));
                if let Some((_, _, was)) = &old {
                    let w = &was.screens[usize::from(f.active)];
                    if w.cell(i) == c && (col == 0 || Some(w.cell(i - 1)) == before) {
                        continue;
                    }
                }
                s.set_cell(
                    f.active,
                    u32::from(row),
                    u32::from(col),
                    &state_cell(&self.recording, &c, before.as_ref())?,
                )?;
            }
        }
        let cursor = Cursor {
            row: u32::from(f.cursor.0),
            column: u32::from(f.cursor.1.min(f.cols - 1)),
            shape: f.cursor_flags >> 2 & 3,
            blink: f.cursor_flags & 2 != 0,
            visible: f.cursor_flags & 1 != 0,
            wrap_pending: false,
        };
        s.set_cursor(f.active, &cursor)?;
        let title = match f.extra.strip_prefix(b"\0BM6") {
            Some([b'T', _, title @ ..]) => title,
            Some([b'A', _, _] | [b'R', ..]) => &[],
            _ => &f.extra[..],
        };
        s.set_title(title)?;
        if let Some(key) = key {
            self.regions.select(&mut self.recording, &self.playhead)?;
            if self.regions.active() {
                self.regions
                    .overlay(&mut self.recording, &self.playhead, s)?;
            } else {
                self.filled = Some((key, shown, f.clone()));
            }
        }
        Ok(())
    }
}
