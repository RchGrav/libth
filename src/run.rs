//! One playback interval on the archive's clock. The last run can have
//! screen updates past the last line commit. Older runs stop before the
//! next process launch, including a launch inside the same beat.
use crate::{gop::RunRecord, io::Storage, played::Cut, reader::Reader, Error, Result};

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

    pub fn limit(self, cut: Cut) -> Cut {
        if cut.time_ns > self.end_ns {
            Cut::at(Some(self.end_ns))
        } else {
            cut
        }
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

    /// Skip every earlier run before building a scrollbar or export.
    /// Line numbers increase across the recording. Runs can share a time.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn first_line_in(&mut self, run: RunWindow) -> Result<Option<u64>> {
        let Some((first, last)) = self.line_range()? else {
            return Ok(None);
        };
        if run.id == 1 {
            return Ok(Some(first));
        }
        let (mut lo, mut hi) = (first, last);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.line_version(mid, None)?.run_id < run.id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok((self.line_version(lo, None)?.run_id == run.id).then_some(lo))
    }
}
