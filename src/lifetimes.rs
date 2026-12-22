//! Process lifetimes for a Format 6 recording. No cells, lines or frame indexes.
use crate::{
    crc::crc32c,
    gop::{RunRecord, SpanRecord, REPR_SPATIAL, STILL_OPEN},
    io::Storage,
    Error, Result,
};

const MAGIC: &[u8; 8] = b"THRUN006";
const START: u8 = 1;
const END: u8 = 2;
const MAX: usize = 4096;

#[derive(Default)]
pub(crate) struct Directory {
    pub runs: Vec<RunRecord>,
    pub through: u64,
    pub end: u64,
}

impl Directory {
    pub fn detect(io: &impl Storage) -> Result<bool> {
        let mut head = [0; 8];
        if io.size()? < 8 {
            return Ok(false);
        }
        io.read_at(0, &mut head)?;
        Ok(&head == MAGIC)
    }

    pub fn refresh(&mut self, io: &impl Storage) -> Result<()> {
        let size = io.size()?;
        self.end = self.end.max(8);
        while size >= self.end + 6 {
            let mut head = [0; 2];
            io.read_at(self.end, &mut head)?;
            let n = usize::from(u16::from_le_bytes(head));
            if !(1..=MAX).contains(&n) {
                return Err(Error::Corrupt);
            }
            if size - self.end < n as u64 + 6 {
                break;
            }
            let mut data = vec![0; n + 4];
            io.read_at(self.end + 2, &mut data)?;
            if crc32c(&data[..n]).to_le_bytes() != data[n..] {
                return Err(Error::Corrupt);
            }
            let bytes = &data[1..n];
            match data[0] {
                START => {
                    let run = RunRecord::decode(bytes)?;
                    if run.run_id != self.runs.len() as u64 + 1
                        || run.end_ns != STILL_OPEN
                        || run.start_ns < self.through
                    {
                        return Err(Error::Corrupt);
                    }
                    if let Some(last) = self.runs.last_mut().filter(|r| r.end_ns == STILL_OPEN) {
                        last.end_ns = run.start_ns.saturating_sub(1).max(last.start_ns);
                        last.exit_kind = 3;
                    }
                    self.through = run.start_ns;
                    self.runs.push(run);
                }
                END => {
                    let last = self.runs.last_mut().ok_or(Error::Corrupt)?;
                    let mut r = crate::wire::Reader::new(bytes);
                    let at = r.u64()?;
                    if at < self.through || at == STILL_OPEN || last.end_ns != STILL_OPEN {
                        return Err(Error::Corrupt);
                    }
                    {
                        let (kind, value) = (r.u8()?, r.i32()?);
                        if !(1..=3).contains(&kind) {
                            return Err(Error::Corrupt);
                        }
                        r.finish()?;
                        last.end_ns = at;
                        last.exit_kind = kind;
                        last.exit_value = value;
                    }
                    self.through = at;
                }
                _ => return Err(Error::Corrupt),
            }
            self.end += n as u64 + 6;
        }
        Ok(())
    }

    pub fn run(&self, id: u64) -> Result<&RunRecord> {
        let i = usize::try_from(id).map_err(|_| Error::NotFound)?;
        self.runs.get(i.wrapping_sub(1)).ok_or(Error::NotFound)
    }

    pub fn span(&self, id: u64) -> Result<SpanRecord> {
        let r = self.run(id)?;
        Ok(SpanRecord {
            span_id: id,
            run_id: id,
            start_ns: r.start_ns,
            end_ns: r.end_ns,
            representation: REPR_SPATIAL,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Runs<S: Storage> {
    io: S,
    count: u64,
    active: bool,
    through: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: Storage> Runs<S> {
    pub fn open(mut io: S) -> Result<Self> {
        if io.size()? == 0 {
            io.append(MAGIC)?;
        }
        if !Directory::detect(&io)? {
            return Err(Error::Unsupported);
        }
        let mut d = Directory::default();
        d.refresh(&io)?;
        if d.end < io.size()? {
            io.truncate(d.end)?;
        }
        Ok(Self {
            io,
            count: d.runs.len() as u64,
            active: false,
            through: d.through,
        })
    }

    // Only a relay with a matching saved spool position may resume
    // an open lifetime. Normal launches always append a new start.
    pub(crate) fn resume(&mut self) -> Result<()> {
        let mut d=Directory::default();
        d.refresh(&self.io)?;
        if !d.runs.last().is_some_and(|r|r.end_ns==STILL_OPEN){
            return Err(Error::InvalidArg);
        }
        self.active=true;
        Ok(())
    }
    pub fn into_storage(self) -> S {
        self.io
    }

    fn append(&mut self, tag: u8, payload: &[u8]) -> Result<()> {
        if payload.len() >= MAX {
            return Err(Error::InvalidArg);
        }
        let mut bytes = ((payload.len() + 1) as u16).to_le_bytes().to_vec();
        bytes.push(tag);
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&crc32c(&bytes[2..]).to_le_bytes());
        self.io.append(&bytes)?;
        self.io.flush()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: Storage> crate::calls::Calls for Runs<S> {
    fn begin_run(&mut self, at: u64, transport: u8, model: &[u8]) -> Result<u64> {
        if self.active
            || at < self.through
            || at == STILL_OPEN
            || transport > 1
            || model.len() >= MAX
        {
            return Err(Error::InvalidArg);
        }
        let run = RunRecord {
            run_id: self.count + 1,
            start_ns: at,
            end_ns: STILL_OPEN,
            transport,
            exit_kind: 0,
            exit_value: 0,
            terminal_model: model.to_vec(),
        };
        self.append(START, &run.encode())?;
        self.count += 1;
        self.active = true;
        self.through = at;
        Ok(self.count)
    }
    fn end_run(&mut self, at: u64, kind: u8, value: i32) -> Result<()> {
        if !(1..=3).contains(&kind) {
            return Err(Error::InvalidArg);
        }
        self.advance_time(at)?;
        let mut bytes = at.to_le_bytes().to_vec();
        bytes.push(kind);
        bytes.extend_from_slice(&value.to_le_bytes());
        self.append(END, &bytes)?;
        self.active = false;
        Ok(())
    }
    fn advance_time(&mut self, at: u64) -> Result<()> {
        if !self.active || at < self.through || at == STILL_OPEN {
            return Err(Error::InvalidArg);
        }
        self.through = at;
        Ok(())
    }
    fn commit(&mut self) -> Result<()> {
        self.io.flush()
    }
}
