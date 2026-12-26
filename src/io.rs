//! `th_io`: where an archive is kept. The library appends and reads at
//! offsets and knows nothing else about the place, so the same code works on
//! a file, in memory, or wherever the host keeps its records.

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::{Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::FileExt;

use crate::{Error, Result};

pub trait Storage {
    /// Writes at the end; returns the offset the bytes start at.
    fn append(&mut self, data: &[u8]) -> Result<u64>;
    /// Fills `buf` from `offset`, or fails: a short read is an error.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
    /// Used once, when a writer reopens an archive after a crash, to cut
    /// off what was written but never committed.
    fn truncate(&mut self, new_size: u64) -> Result<()>;
    fn size(&self) -> Result<u64>;
    fn flush(&mut self) -> Result<()>;
    /// Asks that what was written survive a power loss.
    fn sync(&mut self) -> Result<()>;
}

/// An archive in memory: for tests, and for a host that keeps it elsewhere.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct MemStorage {
    pub bytes: Vec<u8>,
}

impl Storage for MemStorage {
    fn append(&mut self, data: &[u8]) -> Result<u64> {
        let at = self.bytes.len() as u64;
        self.bytes.extend_from_slice(data);
        Ok(at)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let end = offset.checked_add(buf.len() as u64).ok_or(Error::Io)?;
        if end > self.bytes.len() as u64 {
            return Err(Error::Io);
        }
        buf.copy_from_slice(&self.bytes[offset as usize..end as usize]);
        Ok(())
    }

    fn truncate(&mut self, new_size: u64) -> Result<()> {
        if new_size > self.bytes.len() as u64 {
            return Err(Error::Io);
        }
        self.bytes.truncate(new_size as usize);
        Ok(())
    }

    fn size(&self) -> Result<u64> {
        Ok(self.bytes.len() as u64)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
    }
}

/// An archive in one file.
#[cfg(unix)]
pub struct FileStorage {
    file: File,
}

#[cfg(unix)]
impl FileStorage {
    pub fn new(file: File) -> FileStorage {
        FileStorage { file }
    }
}

#[cfg(unix)]
impl Storage for FileStorage {
    fn append(&mut self, data: &[u8]) -> Result<u64> {
        let at = self.file.seek(SeekFrom::End(0)).map_err(|_| Error::Io)?;
        self.file.write_all(data).map_err(|_| Error::Io)?;
        Ok(at)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.file.read_exact_at(buf, offset).map_err(|_| Error::Io)
    }

    fn truncate(&mut self, new_size: u64) -> Result<()> {
        self.file.set_len(new_size).map_err(|_| Error::Io)
    }

    fn size(&self) -> Result<u64> {
        Ok(self.file.metadata().map_err(|_| Error::Io)?.len())
    }

    fn flush(&mut self) -> Result<()> {
        self.file.flush().map_err(|_| Error::Io)
    }

    fn sync(&mut self) -> Result<()> {
        self.file.sync_data().map_err(|_| Error::Io)
    }
}

/// Callbacks for reading a recording stored on another machine (`th_play_open_chunks`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Calls {
    pub ctx: *mut std::ffi::c_void,
    pub size: unsafe extern "C" fn(*mut std::ffi::c_void, std::ffi::c_int, *mut u64) -> std::ffi::c_int,
    pub read_at: unsafe extern "C" fn(
        *mut std::ffi::c_void,
        std::ffi::c_int,
        u64,
        *mut std::ffi::c_void,
        usize,
    ) -> std::ffi::c_int,
}
