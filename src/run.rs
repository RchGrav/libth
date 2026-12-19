//! One playback interval on the archive's clock. The last run can have
//! screen updates past the last run entry. Older runs stop before the
//! next process launch, including a launch inside the same beat.
use crate::{gop::RunRecord, io::Storage, reader::Reader, Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunWindow {
    pub id: u64,
    pub start_ns: u64,
    pub end_ns: u64,
}

impl RunWindow {
    pub fn contains(self, at: u64) -> bool {
        (self.start_ns..=self.end_ns).contains(&at)
    }
}

impl<S: Storage> Reader<S> {
    /// The caller supplies the end of the screen recording when available.
    pub fn run_window(&self, id: u64, screens_end: Option<u64>) -> Result<(RunWindow, RunRecord)> {
        let record = self.run(id)?;
        let start_ns = record.start_ns;
        let mut end_ns = record.end_ns.min(self.committed_through_ns());
        if id < self.committed_run_count()? {
            let next = self.run(id + 1)?;
            if next.start_ns > start_ns {
                end_ns = end_ns.min(next.start_ns - 1);
            }
        } else if let Some(last) = screens_end {
            end_ns = end_ns.max(last);
        }
        if end_ns < start_ns {
            return Err(Error::NotFound);
        }
        Ok((
            RunWindow {
                id,
                start_ns,
                end_ns,
            },
            record,
        ))
    }
}
