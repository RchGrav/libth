//! Run directory. A live screen can extend beyond the last process event.
use crate::{
    gop::{RunRecord, SpanRecord},
    io::Storage,
    lifetimes::Directory,
    Error, Result, BEAT_NS,
};

pub struct Reader<S: Storage> {
    pub io: S,
    pub end: u64,
    directory: Directory,
}

impl<S: Storage> Reader<S> {
    pub fn open(io: S) -> Result<Self> {
        if !Directory::detect(&io)? {
            return Err(Error::Unsupported);
        }
        let mut reader = Self {
            io,
            end: 0,
            directory: Directory::default(),
        };
        reader.refresh()?;
        Ok(reader)
    }
    pub fn refresh(&mut self) -> Result<()> {
        if self.io.size()? < self.end {
            return Err(Error::Corrupt);
        }
        self.directory.refresh(&self.io)?;
        self.end = self.directory.end;
        Ok(())
    }
    pub fn committed_through_ns(&self) -> u64 {
        self.directory.through
    }
    pub fn run(&self, id: u64) -> Result<RunRecord> {
        self.directory.run(id).cloned()
    }
    pub fn committed_run_count(&self) -> Result<u64> {
        Ok(self.directory.runs.len() as u64)
    }
    pub fn span_at_or_before(&self, at: u64) -> Result<SpanRecord> {
        let n = self.directory.runs.partition_point(|r| r.start_ns <= at);
        self.directory.span(n as u64)
    }
    pub fn beat_start(&self, at: u64) -> Result<u64> {
        let start = self.span_at_or_before(at)?.start_ns;
        Ok(at - (at - start) % BEAT_NS)
    }
    pub fn beat_time(&self, at: u64) -> Result<u64> {
        let start = self.beat_start(at)?;
        let end = self
            .span_at_or_before(at)?
            .end_ns
            .min(start.saturating_add(BEAT_NS));
        if end <= start || end - start == BEAT_NS {
            return Ok(at);
        }
        Ok(start + ((at.min(end) - start) * BEAT_NS / (end - start)).min(BEAT_NS - 1))
    }
}
