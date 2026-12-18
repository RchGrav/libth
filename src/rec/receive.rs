//! Receiving a recording made in spool mode (`FileRecorder::spool`) on
//! another machine.
//!
//! This machine's `NAME` starts as a copy of the spool's `NAME`, which is
//! the header alone, and `NAME.tail` is kept a copy of the spool's tail by
//! the host, so the recording plays here while it is made. Each chunk that
//! closed there goes to `chunk`, which compresses it into `NAME`; `finish`
//! ends the file with the list of its chunks, as a recording made here
//! ends.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::chunk::LeadIn;
use super::file::{beside, index_bytes, io, Entry, Scan, Src, TAIL_MAGIC};
use super::save::private;
use crate::Result;

/// Puts the chunks of a spool into this machine's copy of the recording.
pub struct Receiver {
    main: File,
    path: PathBuf,
    entries: Vec<Entry>,
    pos: u64,
    level: i32,
    seed: Vec<u8>,
}

impl Receiver {
    /// Opens `path`, which holds the spool's header and the chunks received
    /// so far, to go on after them. `level`: the Zstandard level for each
    /// chunk. A chunk received but not yet in the file when this machine
    /// stopped (left as `NAME.closing`) goes in first.
    pub fn open(path: &Path, level: i32) -> Result<Receiver> {
        let mut src = Src::File(io(OpenOptions::new().read(true).write(true).open(path))?);
        let Scan { entries, end, .. } = super::file_index::scan_for_append(&mut src)?;
        let closing = beside(path, ".closing");
        let pending = fs::read(&closing).ok();
        if let Some(record) = &pending { super::file_index::check_chunk(record)?; }
        let seed = if entries.is_empty() { Vec::new() } else { super::seed::first(&mut src)? };
        let Src::File(mut main) = src else { unreachable!("opened as a file") };
        // A list that ended the file goes: chunks may still come.
        io(main.set_len(end))?;
        io(main.seek(SeekFrom::Start(end)))?;
        let mut rx = Receiver { main, seed, path: path.to_owned(), entries, pos: end, level };
        if let Some(record) = pending {
            rx.put(&record)?;
            let _ = fs::remove_file(&closing);
        }
        Ok(rx)
    }

    /// Puts a chunk that closed there into the file. A chunk the file
    /// already holds, sent again after a lost connection, changes nothing.
    pub fn chunk(&mut self, record: &[u8]) -> Result<()> {
        let lead = LeadIn::parse(record)?;
        if self.holds(lead.start_ns) {
            return Ok(());
        }
        // On disk before anything else: if this machine stops before the
        // chunk is in the file, `open` (or `save::recover`) puts it there.
        let closing = beside(&self.path, ".closing");
        io(private().write(true).create(true).truncate(true).open(&closing).and_then(|mut f| f.write_all(record)))?;
        self.put(record)?;
        let _ = fs::remove_file(&closing);
        // The tail held this chunk while it was open there.
        let tail = beside(&self.path, ".tail");
        if tail_start(&tail) == Some(lead.start_ns) {
            let _ = fs::remove_file(&tail);
        }
        Ok(())
    }

    /// Ends the file at `end_ns`, the time the spool's `NAME.end` holds,
    /// with the list of its chunks.
    pub fn finish(mut self, end_ns: u64) -> Result<()> {
        let last = self.entries.last().map_or(0, |e| e.start_ns);
        io(self.main.write_all(&index_bytes(&self.entries, end_ns.max(last))))?;
        io(self.main.sync_data())
    }

    fn holds(&self, start_ns: u64) -> bool {
        self.entries.last().is_some_and(|e| e.start_ns >= start_ns)
    }

    fn put(&mut self, record: &[u8]) -> Result<()> {
        let packed = super::seed::pack(record, self.level, &mut self.seed)?;
        let lead = LeadIn::parse(&packed)?;
        if self.holds(lead.start_ns) {
            return Ok(());
        }
        io(self.main.write_all(&packed))?;
        self.entries.push(Entry { start_ns: lead.start_ns, offset: self.pos, map: lead.map });
        self.pos += packed.len() as u64;
        Ok(())
    }
}

/// The start time of the chunk a tail file holds.
fn tail_start(path: &Path) -> Option<u64> {
    let mut head = [0u8; 12];
    File::open(path).and_then(|mut f| f.read_exact(&mut head)).ok()?;
    (&head[..4] == TAIL_MAGIC).then(|| u64::from_le_bytes(head[4..12].try_into().expect("8 bytes")))
}
