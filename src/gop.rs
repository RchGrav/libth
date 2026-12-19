//! A process launch and its exit.
use crate::wire::{put_blob, put_i32, put_u64, Reader};
use crate::{Error, Result};

pub const TRANSPORT_PIPE: u8 = 0;
pub const TRANSPORT_PTY: u8 = 1;
pub const REPR_SPATIAL: u8 = 1;
/// the end of something that has not ended.
pub const STILL_OPEN: u64 = u64::MAX;

/// one execution of the process.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunRecord {
    pub run_id: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub transport: u8,
    /// 0 running, 1 exited, 2 signalled, 3 unknown.
    pub exit_kind: u8,
    pub exit_value: i32,
    /// Informational, such as "xterm-256color".
    pub terminal_model: Vec<u8>,
}

impl RunRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(34 + self.terminal_model.len());
        [self.run_id, self.start_ns, self.end_ns]
            .iter()
            .for_each(|v| put_u64(&mut out, *v));
        out.push(self.transport);
        out.push(self.exit_kind);
        put_i32(&mut out, self.exit_value);
        put_blob(&mut out, &self.terminal_model);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<RunRecord> {
        let mut r = Reader::new(bytes);
        let run = RunRecord {
            run_id: r.u64()?,
            start_ns: r.u64()?,
            end_ns: r.u64()?,
            transport: r.u8()?,
            exit_kind: r.u8()?,
            exit_value: r.i32()?,
            terminal_model: r.blob()?.to_vec(),
        };
        r.finish()?;
        if run.run_id == 0
            || run.start_ns == STILL_OPEN
            || run.transport > TRANSPORT_PTY
            || run.exit_kind > 3
            || run.end_ns < run.start_ns
            || (run.exit_kind == 0 && run.end_ns < STILL_OPEN)
        {
            return Err(Error::Corrupt);
        }
        Ok(run)
    }
}

/// a stretch of one run recorded one way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SpanRecord {
    pub span_id: u64,
    pub run_id: u64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub representation: u8,
}
