//! Length-prefixed remote launch and exit events. Screen bytes travel on the beat stream.
use crate::{
    io::Storage,
    wire::{put_blob, put_i32, put_u64, Reader},
    Error, Result,
};
pub trait Calls {
    fn begin_run(&mut self, time: u64, transport: u8, model: &[u8]) -> Result<u64>;
    fn end_run(&mut self, time: u64, kind: u8, value: i32) -> Result<()>;
    fn advance_time(&mut self, time: u64) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
}
pub struct CallLog<S: Storage> {
    out: S,
    count: u64,
    at: u64,
    active: bool,
}
impl<S: Storage> CallLog<S> {
    pub fn new(out: S) -> Self {
        Self {
            out,
            count: 0,
            at: 0,
            active: false,
        }
    }
    fn send(&mut self, mut bytes: Vec<u8>) -> Result<()> {
        let len = (bytes.len() - 4) as u32;
        bytes[..4].copy_from_slice(&len.to_le_bytes());
        self.out.append(&bytes).map(|_| ())
    }
    pub fn into_storage(self) -> S {
        self.out
    }
}
impl<S: Storage> Calls for CallLog<S> {
    fn begin_run(&mut self, time: u64, transport: u8, model: &[u8]) -> Result<u64> {
        if self.active || time < self.at || time == u64::MAX || transport > 1 || model.len() > 4061
        {
            return Err(Error::InvalidArg);
        }
        let mut data = vec![0, 0, 0, 0, 1];
        put_u64(&mut data, time);
        data.push(transport);
        put_blob(&mut data, model);
        self.send(data)?;
        self.count += 1;
        self.at = time;
        self.active = true;
        Ok(self.count)
    }
    fn end_run(&mut self, time: u64, kind: u8, value: i32) -> Result<()> {
        if !(1..=3).contains(&kind) {
            return Err(Error::InvalidArg);
        }
        self.advance_time(time)?;
        let mut data = vec![0, 0, 0, 0, 2];
        put_u64(&mut data, time);
        data.push(kind);
        put_i32(&mut data, value);
        self.send(data)?;
        self.active = false;
        Ok(())
    }
    fn advance_time(&mut self, at: u64) -> Result<()> {
        if !self.active || at < self.at || at == u64::MAX {
            return Err(Error::InvalidArg);
        }
        self.at = at;
        Ok(())
    }
    fn commit(&mut self) -> Result<()> {
        self.out.flush()
    }
}
#[derive(Default)]
pub struct Replay;
impl Replay {
    pub fn new() -> Self {
        Self
    }
    pub fn apply<C: Calls>(&mut self, w: &mut C, mut bytes: &[u8]) -> Result<usize> {
        let total = bytes.len();
        while bytes.len() >= 4 {
            let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
            if !(1..=4096).contains(&len) {
                return Err(Error::Corrupt);
            }
            let Some(frame) = bytes.get(4..4 + len) else {
                break;
            };
            let mut r = Reader::new(frame);
            let (tag, time) = (r.u8()?, r.u64()?);
            match tag {
                1 => {
                    let (transport, model) = (r.u8()?, r.blob()?);
                    r.finish()?;
                    w.begin_run(time, transport, model)?;
                }
                2 => {
                    let (kind, value) = (r.u8()?, r.i32()?);
                    r.finish()?;
                    w.end_run(time, kind, value)?;
                }
                _ => return Err(Error::Corrupt),
            }
            bytes = &bytes[4 + len..];
        }
        Ok(total - bytes.len())
    }
}
