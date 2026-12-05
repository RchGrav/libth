//! A recording on disk.
//!
//! The file is a header and then chunk records, one after another, each
//! compressed once. The chunk still being recorded lives beside it,
//! uncompressed, in `NAME.tail`, and grows as changes happen: a crash loses
//! nothing that reached the file system. A clean finish ends the file with
//! a list of its chunks and which hold a full keyframe; without the list a
//! reader finds the same by reading each chunk's lead-in.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::chunk::{Chunk, LeadIn, Recorder, LEAD_IN};
use super::frame::Frame;
use super::moves::Note;
use super::CHUNK_BEATS;
use crate::{Error, Result, BEAT_NS};

const FILE_MAGIC: &[u8; 8] = b"THREC005";
const HEADER: u64 = 16;
const TAIL_MAGIC: &[u8; 4] = b"THT5";
const TAIL_HEADER: usize = 4 + 8 + 8 + 1;
const INDEX_MAGIC: &[u8; 4] = b"THIX";
const INDEX_ENTRY: usize = 8 + 8 + 2;

fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|_| Error::Io)
}

fn tail_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".tail");
    PathBuf::from(s)
}

/// One chunk of a file: its time, where its record begins, and its map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub start_ns: u64,
    pub offset: u64,
    /// Bit i is set when the keyframe of slice i is full. Zero: the chunk
    /// holds no full keyframe and leans on an earlier chunk.
    pub map: u16,
}

fn write_index(file: &mut File, entries: &[Entry]) -> Result<()> {
    let mut out = Vec::with_capacity(12 + entries.len() * INDEX_ENTRY);
    out.extend_from_slice(INDEX_MAGIC);
    for e in entries {
        out.extend_from_slice(&e.start_ns.to_le_bytes());
        out.extend_from_slice(&e.offset.to_le_bytes());
        out.extend_from_slice(&e.map.to_le_bytes());
    }
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    out.extend_from_slice(INDEX_MAGIC);
    io(file.write_all(&out))
}

/// The chunks of a file, and where the last whole record ends.
fn scan(file: &mut File) -> Result<(u64, Vec<Entry>, u64)> {
    let len = io(file.metadata())?.len();
    let mut head = [0u8; HEADER as usize];
    io(file.seek(SeekFrom::Start(0)))?;
    io(file.read_exact(&mut head))?;
    if &head[..8] != FILE_MAGIC {
        return Err(Error::Corrupt);
    }
    let origin_ns = u64::from_le_bytes(head[8..].try_into().expect("8 bytes"));
    let (mut entries, mut pos) = (Vec::new(), HEADER);
    let mut lead = [0u8; LEAD_IN];
    while pos + LEAD_IN as u64 <= len {
        io(file.seek(SeekFrom::Start(pos)))?;
        io(file.read_exact(&mut lead))?;
        let Ok(l) = LeadIn::parse(&lead) else { break };
        if pos + l.len() as u64 > len || entries.last().is_some_and(|e: &Entry| e.start_ns >= l.start_ns) {
            break;
        }
        entries.push(Entry { start_ns: l.start_ns, offset: pos, map: l.map });
        pos += l.len() as u64;
    }
    Ok((origin_ns, entries, pos))
}

fn load(file: &mut File, e: &Entry) -> Result<Chunk> {
    let mut lead = [0u8; LEAD_IN];
    io(file.seek(SeekFrom::Start(e.offset)))?;
    io(file.read_exact(&mut lead))?;
    let l = LeadIn::parse(&lead)?;
    let mut rec = vec![0u8; l.len()];
    rec[..LEAD_IN].copy_from_slice(&lead);
    io(file.read_exact(&mut rec[LEAD_IN..]))?;
    Ok(Chunk::parse(&rec)?.0)
}

/// Records one terminal into a file.
#[cfg(not(target_arch = "wasm32"))]
pub struct FileRecorder {
    rec: Recorder,
    main: File,
    tail_path: PathBuf,
    /// The tail file: the time of its chunk, and how much of the chunk it holds.
    tail: Option<(u64, File, usize)>,
    entries: Vec<Entry>,
    pos: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileRecorder {
    /// Starts a new recording. `level`: the Zstandard level for a closed
    /// chunk; closing is rare, so a high level costs little.
    pub fn create(path: &Path, rows: u16, cols: u16, origin_ns: u64, level: i32) -> Result<FileRecorder> {
        let mut main = io(OpenOptions::new().write(true).create(true).truncate(true).open(path))?;
        io(main.write_all(FILE_MAGIC))?;
        io(main.write_all(&origin_ns.to_le_bytes()))?;
        let tail_path = tail_path(path);
        let _ = fs::remove_file(&tail_path);
        Ok(FileRecorder { rec: Recorder::new(rows, cols, origin_ns, level), main, tail_path, tail: None, entries: Vec::new(), pos: HEADER })
    }

    /// The recorder: report each change to it, then call `flush`.
    pub fn recorder(&mut self) -> &mut Recorder {
        &mut self.rec
    }

    /// Hands what was recorded to the file system: closed chunks to the
    /// file, and the new bytes of the open chunk to the tail. It does not
    /// force the disk; `sync` does.
    pub fn flush(&mut self) -> Result<()> {
        for rec in self.rec.take_chunks() {
            let l = LeadIn::parse(&rec)?;
            io(self.main.write_all(&rec))?;
            self.entries.push(Entry { start_ns: l.start_ns, offset: self.pos, map: l.map });
            self.pos += rec.len() as u64;
        }
        match self.rec.tail() {
            None => {
                if self.tail.take().is_some() {
                    let _ = fs::remove_file(&self.tail_path);
                }
            }
            Some(t) => {
                if self.tail.as_ref().map(|x| x.0) != Some(t.start_ns) {
                    let mut f = io(OpenOptions::new().write(true).create(true).truncate(true).open(&self.tail_path))?;
                    let mut head = Vec::with_capacity(TAIL_HEADER);
                    head.extend_from_slice(TAIL_MAGIC);
                    head.extend_from_slice(&t.start_ns.to_le_bytes());
                    head.extend_from_slice(&t.base.map_or(0, |b| b.0).to_le_bytes());
                    head.push(t.base.map_or(0xff, |b| b.1));
                    io(f.write_all(&head))?;
                    self.tail = Some((t.start_ns, f, 0));
                }
                let (_, f, written) = self.tail.as_mut().expect("just set");
                io(f.write_all(&t.body[*written..]))?;
                *written = t.body.len();
            }
        }
        Ok(())
    }

    /// Forces what was flushed onto the disk.
    pub fn sync(&mut self) -> Result<()> {
        io(self.main.sync_data())?;
        if let Some((_, f, _)) = &self.tail {
            io(f.sync_data())?;
        }
        Ok(())
    }

    /// Closes the open chunk and ends the file with the list of its chunks.
    pub fn finish(mut self) -> Result<()> {
        self.rec.finish()?;
        self.flush()?;
        write_index(&mut self.main, &self.entries)?;
        io(self.main.sync_data())
    }
}

/// After a crash: closes the chunk the recorder left in the tail file, and
/// ends the file as a clean finish would. A move cut short at the very end
/// is dropped. True when there was a tail.
#[cfg(not(target_arch = "wasm32"))]
pub fn recover(path: &Path, level: i32) -> Result<bool> {
    let tp = tail_path(path);
    let Ok(bytes) = fs::read(&tp) else { return Ok(false) };
    let mut main = io(OpenOptions::new().read(true).write(true).open(path))?;
    let (_, mut entries, pos) = scan(&mut main)?;
    if let Ok(chunk) = read_tail(&mut main, &entries, &bytes) {
        if entries.last().is_none_or(|e| e.start_ns < chunk.start_ns) {
            let rec = chunk.record(level)?;
            io(main.set_len(pos))?;
            io(main.seek(SeekFrom::Start(pos)))?;
            io(main.write_all(&rec))?;
            entries.push(Entry { start_ns: chunk.start_ns, offset: pos, map: chunk.map() });
        }
    } else {
        io(main.set_len(pos))?;
    }
    io(main.seek(SeekFrom::End(0)))?;
    write_index(&mut main, &entries)?;
    io(main.sync_data())?;
    io(fs::remove_file(&tp))?;
    Ok(true)
}

fn read_tail(main: &mut File, entries: &[Entry], bytes: &[u8]) -> Result<Chunk> {
    if bytes.len() < TAIL_HEADER || &bytes[..4] != TAIL_MAGIC {
        return Err(Error::Corrupt);
    }
    let start_ns = u64::from_le_bytes(bytes[4..12].try_into().expect("8 bytes"));
    let base_ns = u64::from_le_bytes(bytes[12..20].try_into().expect("8 bytes"));
    let leans = (bytes[20] != 0xff).then_some((base_ns, bytes[20]));
    let base = match leans {
        Some((ns, _)) => Some(load(main, entries.iter().find(|e| e.start_ns == ns).ok_or(Error::NotFound)?)?),
        None => None,
    };
    Chunk::from_tail(start_ns, leans, bytes[TAIL_HEADER..].to_vec(), base.as_ref())
}

/// A recording, opened to play. It may still be growing.
pub struct Recording {
    file: File,
    origin_ns: u64,
    entries: Vec<Entry>,
    tail: Option<Chunk>,
    /// The chunks read last: the one played, and the one it leans on.
    cache: Vec<Chunk>,
}

impl Recording {
    pub fn open(path: &Path) -> Result<Recording> {
        let mut file = io(File::open(path))?;
        let (origin_ns, entries, _) = scan(&mut file)?;
        let tail = match fs::read(tail_path(path)) {
            Ok(bytes) => read_tail(&mut file, &entries, &bytes).ok().filter(|c| entries.last().is_none_or(|e| e.start_ns < c.start_ns)),
            Err(_) => None,
        };
        Ok(Recording { file, origin_ns, entries, tail, cache: Vec::new() })
    }

    /// When the recording began.
    pub fn origin_ns(&self) -> u64 {
        self.origin_ns
    }

    /// The closed chunks, oldest first.
    pub fn chunks(&self) -> &[Entry] {
        &self.entries
    }

    /// The chunks that hold a full keyframe. A chunk not listed leans on
    /// one that is, so a listed chunk must be kept while a later chunk
    /// leans on it.
    pub fn full_chunks(&self) -> Vec<u64> {
        self.entries.iter().filter(|e| e.map != 0).map(|e| e.start_ns).collect()
    }

    /// The end of the last chunk: no change is recorded after it.
    pub fn end_ns(&self) -> u64 {
        let last = self.tail.as_ref().map(|c| c.start_ns).or(self.entries.last().map(|e| e.start_ns));
        last.map_or(self.origin_ns, |s| s + CHUNK_BEATS * BEAT_NS)
    }

    fn fetch(&mut self, start_ns: u64) -> Result<()> {
        if self.cache.iter().any(|c| c.start_ns == start_ns) {
            return Ok(());
        }
        let e = *self.entries.iter().find(|e| e.start_ns == start_ns).ok_or(Error::NotFound)?;
        let c = load(&mut self.file, &e)?;
        if self.cache.len() >= 4 {
            self.cache.remove(0);
        }
        self.cache.push(c);
        Ok(())
    }

    /// The screen at a time. Before the first change it is the screen the
    /// recording began with; after the last, the last. With `notes`, also
    /// what the moves since the keyframe replaced, to step backward.
    pub fn seek(&mut self, time_ns: u64, notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        let in_tail = self.tail.as_ref().is_some_and(|c| c.start_ns <= time_ns);
        let start = if in_tail {
            self.tail.as_ref().expect("checked").start_ns
        } else {
            match self.entries.iter().rev().find(|e| e.start_ns <= time_ns).or(self.entries.first()) {
                Some(e) => e.start_ns,
                None => self.tail.as_ref().ok_or(Error::NotFound)?.start_ns,
            }
        };
        let is_tail = self.tail.as_ref().is_some_and(|c| c.start_ns == start);
        if !is_tail {
            self.fetch(start)?;
        }
        let base_ns = {
            let c = if is_tail { self.tail.as_ref().expect("is tail") } else { self.cache.iter().find(|c| c.start_ns == start).expect("fetched") };
            c.base().map(|b| b.0)
        };
        if let Some(ns) = base_ns {
            self.fetch(ns)?;
            if !is_tail && !self.cache.iter().any(|c| c.start_ns == start) {
                self.fetch(start)?;
            }
        }
        let c = if is_tail { self.tail.as_ref().expect("is tail") } else { self.cache.iter().find(|c| c.start_ns == start).expect("fetched") };
        let base = base_ns.and_then(|ns| self.cache.iter().find(|c| c.start_ns == ns));
        if time_ns < start {
            return c.slice_start(0, base);
        }
        let beat = ((time_ns - start) / BEAT_NS).min(CHUNK_BEATS - 1) as u32;
        c.seek(beat, base, notes)
    }
}
