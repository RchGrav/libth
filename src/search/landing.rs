//! Reconstruct the exact recorded Pinot screen at a search occurrence.
use super::Hit;
use crate::{io::FileStorage, reader::Reader, state::State, Error, Result};
use std::path::Path;

pub struct Landing {
    pub state: State,
    pub playback_ns: u64,
}

impl Hit {
    pub fn reconstruct(self, path: &Path, cols: u32, rows: u32) -> Result<Landing> {
        self.reconstruct_from(&path.to_owned(), cols, rows)
    }

    pub fn reconstruct_from(
        self,
        source: &dyn super::Source,
        cols: u32,
        rows: u32,
    ) -> Result<Landing> {
        self.land(source, cols, rows, None)
    }

    pub fn reconstruct_in(
        self,
        source: &dyn super::Source,
        run: u64,
        cols: u32,
        rows: u32,
    ) -> Result<Landing> {
        self.land(source, cols, rows, Some(run))
    }

    pub fn validate_run<S: crate::io::Storage>(
        self,
        reader: &mut Reader<S>,
        id: u64,
    ) -> Result<u64> {
        let (window, _) = reader.run_window(id, None)?;
        if !window.contains(self.time) || !window.contains(self.at) {
            return Err(Error::NotFound);
        }
        Ok(window.start_ns)
    }

    fn land(
        self,
        source: &dyn super::Source,
        cols: u32,
        rows: u32,
        run: Option<u64>,
    ) -> Result<Landing> {
        use super::window::{Catalog, Request, Window};
        let request = Request::Landing {
            line: self.line,
            rows,
        };
        let Window {
            origin,
            archive,
            line_base,
        } = Catalog::default()
            .read(source, self.at, request)?
            .ok_or(Error::NotFound)?;
        let mut view = crate::ffi_rec::PinotViewport::from_archive(archive, 0, origin)?;
        if let Some(id) = run {
            let reader = Reader::open(FileStorage::new(source.archive()?))?;
            let (window, _) = reader.run_window(id, Some(view.end()))?;
            if origin != window.start_ns || !window.contains(self.time) || !window.contains(self.at)
            {
                return Err(Error::NotFound);
            }
        }
        let mut state = State::new(1, 1)?;
        let d = Some((rows, cols));
        view.seek_step(self.at, self.op)?;
        view.focus_line(self.line.saturating_sub(line_base), d)?;
        view.fill(&mut state, d)?;
        Ok(Landing {
            state,
            playback_ns: self.at,
        })
    }
}
