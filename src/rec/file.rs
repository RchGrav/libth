//! A recording on disk.
//!
//! The file `NAME` is a header and then chunk records, one after another,
//! each compressed once. Beside it, while the recording runs:
//!
//! - `NAME.tail`: the chunk being recorded, uncompressed, growing as
//!   changes happen. A crash loses nothing that reached the file system.
//! - `NAME.closing`: a chunk that has closed and is being compressed on
//!   another thread. The recording thread never waits for the compressor,
//!   except when a second chunk closes before the first is done.
//!
//! A clean finish ends the file with a list of its chunks, which of them
//! hold a full keyframe, and the time the recording ended. Without the
//! list a reader finds the same by reading each chunk's lead-in.

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{channel, Receiver, Sender};

#[cfg(not(target_arch = "wasm32"))]
use super::chunk::{pack, Recorder};
use super::chunk::{Chunk, LeadIn, LEAD_IN};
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
/// After the entries: the end time, the count, the magic again.
const INDEX_END: usize = 8 + 4 + 4;

#[cfg(not(target_arch = "wasm32"))]
fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|_| Error::Io)
}

/// Where a recording's bytes are: a file, or memory.
enum Src {
    #[cfg(not(target_arch = "wasm32"))]
    File(File),
    Bytes(Vec<u8>),
}

impl Src {
    fn len(&mut self) -> Result<u64> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Src::File(f) => Ok(io(f.metadata())?.len()),
            Src::Bytes(b) => Ok(b.len() as u64),
        }
    }

    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> Result<()> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Src::File(f) => {
                io(f.seek(SeekFrom::Start(pos)))?;
                io(f.read_exact(buf))
            }
            Src::Bytes(b) => {
                let from = usize::try_from(pos).map_err(|_| Error::Corrupt)?;
                let part = from.checked_add(buf.len()).and_then(|to| b.get(from..to)).ok_or(Error::Corrupt)?;
                buf.copy_from_slice(part);
                Ok(())
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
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

/// The list that ends a finished file.
pub(crate) fn index_bytes(entries: &[Entry], end_ns: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + entries.len() * INDEX_ENTRY + INDEX_END);
    out.extend_from_slice(INDEX_MAGIC);
    for e in entries {
        out.extend_from_slice(&e.start_ns.to_le_bytes());
        out.extend_from_slice(&e.offset.to_le_bytes());
        out.extend_from_slice(&e.map.to_le_bytes());
    }
    out.extend_from_slice(&end_ns.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    out.extend_from_slice(INDEX_MAGIC);
    out
}

/// The list at the end of a file that finished cleanly: the chunks, where
/// they end, and the time the recording ended.
fn read_index(src: &mut Src, len: u64) -> Option<(Vec<Entry>, u64, u64)> {
    let mut end = [0u8; INDEX_END];
    src.read_at(len.checked_sub(INDEX_END as u64)?, &mut end).ok()?;
    if &end[12..] != INDEX_MAGIC {
        return None;
    }
    let end_ns = u64::from_le_bytes(end[..8].try_into().expect("8 bytes"));
    let n = u32::from_le_bytes(end[8..12].try_into().expect("4 bytes")) as u64;
    let at = len.checked_sub(4 + n * INDEX_ENTRY as u64 + INDEX_END as u64).filter(|&at| at >= HEADER)?;
    let mut raw = vec![0u8; 4 + n as usize * INDEX_ENTRY];
    src.read_at(at, &mut raw).ok()?;
    if &raw[..4] != INDEX_MAGIC {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::with_capacity(n as usize);
    for e in raw[4..].chunks_exact(INDEX_ENTRY) {
        let start_ns = u64::from_le_bytes(e[..8].try_into().expect("8 bytes"));
        let offset = u64::from_le_bytes(e[8..16].try_into().expect("8 bytes"));
        let ordered = entries.last().is_none_or(|p| p.start_ns < start_ns && p.offset < offset);
        if !ordered || offset < HEADER || offset >= at {
            return None;
        }
        entries.push(Entry { start_ns, offset, map: u16::from_le_bytes([e[16], e[17]]) });
    }
    Some((entries, at, end_ns))
}

struct Scan {
    origin_ns: u64,
    entries: Vec<Entry>,
    /// Where the last whole record ends.
    end: u64,
    /// The end time, when the file finished cleanly.
    end_ns: Option<u64>,
}

fn scan(src: &mut Src) -> Result<Scan> {
    let len = src.len()?;
    let mut head = [0u8; HEADER as usize];
    src.read_at(0, &mut head)?;
    if &head[..8] != FILE_MAGIC {
        return Err(Error::Corrupt);
    }
    let origin_ns = u64::from_le_bytes(head[8..].try_into().expect("8 bytes"));
    if let Some((entries, end, end_ns)) = read_index(src, len) {
        return Ok(Scan { origin_ns, entries, end, end_ns: Some(end_ns) });
    }
    let (mut entries, mut pos) = (Vec::new(), HEADER);
    let mut lead = [0u8; LEAD_IN];
    while pos + LEAD_IN as u64 <= len {
        src.read_at(pos, &mut lead)?;
        let Ok(l) = LeadIn::parse(&lead) else { break };
        if pos + l.len() as u64 > len || entries.last().is_some_and(|e: &Entry| e.start_ns >= l.start_ns) {
            break;
        }
        entries.push(Entry { start_ns: l.start_ns, offset: pos, map: l.map });
        pos += l.len() as u64;
    }
    Ok(Scan { origin_ns, entries, end: pos, end_ns: None })
}

fn load(src: &mut Src, e: &Entry) -> Result<Chunk> {
    let mut lead = [0u8; LEAD_IN];
    src.read_at(e.offset, &mut lead)?;
    let l = LeadIn::parse(&lead)?;
    let mut rec = vec![0u8; l.len()];
    src.read_at(e.offset, &mut rec)?;
    Ok(Chunk::parse(&rec)?.0)
}

/// Reads a tail file's bytes. `find`: the chunk it leans on, by its time.
fn read_tail(bytes: &[u8], find: &mut dyn FnMut(u64) -> Result<Chunk>) -> Result<Chunk> {
    if bytes.len() < TAIL_HEADER || &bytes[..4] != TAIL_MAGIC {
        return Err(Error::Corrupt);
    }
    let start_ns = u64::from_le_bytes(bytes[4..12].try_into().expect("8 bytes"));
    let base_ns = u64::from_le_bytes(bytes[12..20].try_into().expect("8 bytes"));
    let leans = (bytes[20] != 0xff).then_some((base_ns, bytes[20]));
    let base = match leans {
        Some((ns, _)) => Some(find(ns)?),
        None => None,
    };
    Chunk::from_tail(start_ns, leans, bytes[TAIL_HEADER..].to_vec(), base.as_ref())
}

/// The chunks that are not in the file yet: the one being compressed, then
/// the one being recorded. Each must be later than what came before it.
fn live(src: &mut Src, entries: &[Entry], closing: Option<&[u8]>, tail: Option<&[u8]>) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::new();
    let mut last = entries.last().map(|e| e.start_ns);
    if let Some(c) = closing.and_then(|b| Chunk::parse(b).ok()).map(|p| p.0) {
        if last.is_none_or(|l| l < c.start_ns) {
            last = Some(c.start_ns);
            out.push(c);
        }
    }
    if let Some(bytes) = tail {
        let c = read_tail(bytes, &mut |ns| match out.iter().find(|c| c.start_ns == ns) {
            Some(c) => Chunk::parse(&c.record()?).map(|p| p.0),
            None => load(src, entries.iter().find(|e| e.start_ns == ns).ok_or(Error::NotFound)?),
        });
        if let Ok(c) = c {
            if last.is_none_or(|l| l < c.start_ns) {
                out.push(c);
            }
        }
    }
    out
}

/// Records one terminal into a file.
#[cfg(not(target_arch = "wasm32"))]
pub struct FileRecorder {
    rec: Recorder,
    main: File,
    path: PathBuf,
    /// The tail file: the time of its chunk, and how much of the chunk it holds.
    tail: Option<(u64, File, usize)>,
    entries: Vec<Entry>,
    pos: u64,
    /// The compressor thread: records go in uncompressed and come back
    /// compressed, in order.
    jobs: Option<Sender<Vec<u8>>>,
    done: Receiver<Result<Vec<u8>>>,
    /// A chunk is with the compressor, and in `NAME.closing`.
    busy: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileRecorder {
    /// Starts a new recording. `level`: the Zstandard level for a closed
    /// chunk. A chunk closes once in four minutes and is compressed on
    /// its own thread, so a high level costs the recording nothing.
    pub fn create(path: &Path, rows: u16, cols: u16, origin_ns: u64, level: i32) -> Result<FileRecorder> {
        let mut main = io(OpenOptions::new().write(true).create(true).truncate(true).open(path))?;
        io(main.write_all(FILE_MAGIC))?;
        io(main.write_all(&origin_ns.to_le_bytes()))?;
        let _ = fs::remove_file(beside(path, ".tail"));
        let _ = fs::remove_file(beside(path, ".closing"));
        let (jobs, work) = channel::<Vec<u8>>();
        let (out, done) = channel();
        io(std::thread::Builder::new().name("th-compress".into()).spawn(move || {
            for record in work {
                if out.send(pack(&record, level)).is_err() {
                    break;
                }
            }
        }))?;
        Ok(FileRecorder { rec: Recorder::new(rows, cols, origin_ns), main, path: path.to_owned(), tail: None, entries: Vec::new(), pos: HEADER, jobs: Some(jobs), done, busy: false })
    }

    /// The recorder: report each change to it, then call `flush`.
    pub fn recorder(&mut self) -> &mut Recorder {
        &mut self.rec
    }

    /// Takes a compressed chunk from the compressor, if one is ready, or
    /// waits for it, and puts it in the file.
    fn collect(&mut self, wait: bool) -> Result<()> {
        if !self.busy {
            return Ok(());
        }
        let record = if wait {
            self.done.recv().map_err(|_| Error::Io)??
        } else {
            match self.done.try_recv() {
                Ok(r) => r?,
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(()),
                Err(_) => return Err(Error::Io),
            }
        };
        let l = LeadIn::parse(&record)?;
        io(self.main.write_all(&record))?;
        self.entries.push(Entry { start_ns: l.start_ns, offset: self.pos, map: l.map });
        self.pos += record.len() as u64;
        self.busy = false;
        let _ = fs::remove_file(beside(&self.path, ".closing"));
        Ok(())
    }

    /// Hands what was recorded to the file system: the new bytes of the
    /// open chunk to the tail, a chunk that closed to the compressor, and
    /// a chunk the compressor finished to the file. It does not force the
    /// disk; `sync` does.
    pub fn flush(&mut self) -> Result<()> {
        self.collect(false)?;
        for record in self.rec.take_chunks() {
            self.collect(true)?;
            // The whole chunk goes to disk before its tail is removed.
            io(fs::write(beside(&self.path, ".closing"), &record))?;
            if self.tail.take().is_some() {
                let _ = fs::remove_file(beside(&self.path, ".tail"));
            }
            self.jobs.as_ref().expect("open until finish").send(record).map_err(|_| Error::Io)?;
            self.busy = true;
        }
        if let Some(t) = self.rec.tail() {
            if self.tail.as_ref().map(|x| x.0) != Some(t.start_ns) {
                let mut f = io(OpenOptions::new().write(true).create(true).truncate(true).open(beside(&self.path, ".tail")))?;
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

    /// Ends the recording at `now_ns`: closes the open chunk, waits for
    /// the compressor, and ends the file with the list of its chunks.
    pub fn finish(mut self, now_ns: u64) -> Result<()> {
        self.rec.finish()?;
        self.flush()?;
        self.collect(true)?;
        self.jobs = None; // the compressor thread ends
        let last = self.entries.last().map_or(0, |e| e.start_ns);
        io(self.main.write_all(&index_bytes(&self.entries, now_ns.max(last))))?;
        io(self.main.sync_data())
    }
}

/// After a crash: puts the chunks the recorder left beside the file into
/// it, compressed, and ends the file as a clean finish would. A move cut
/// short at the very end is dropped. True when there was something to do.
#[cfg(not(target_arch = "wasm32"))]
pub fn recover(path: &Path, level: i32) -> Result<bool> {
    let (closing_path, tail_path) = (beside(path, ".closing"), beside(path, ".tail"));
    let (closing, tail) = (fs::read(&closing_path).ok(), fs::read(&tail_path).ok());
    if closing.is_none() && tail.is_none() {
        return Ok(false);
    }
    let mut src = Src::File(io(OpenOptions::new().read(true).write(true).open(path))?);
    let Scan { mut entries, end, .. } = scan(&mut src)?;
    let chunks = live(&mut src, &entries, closing.as_deref(), tail.as_deref());
    let Src::File(mut main) = src else { unreachable!("opened as a file") };
    io(main.set_len(end))?;
    io(main.seek(SeekFrom::Start(end)))?;
    let (mut pos, mut end_ns) = (end, entries.last().map_or(0, |e| e.start_ns));
    for c in &chunks {
        let record = pack(&c.record()?, level)?;
        io(main.write_all(&record))?;
        entries.push(Entry { start_ns: c.start_ns, offset: pos, map: c.map() });
        pos += record.len() as u64;
        end_ns = c.start_ns + u64::from(c.beats()?) * BEAT_NS;
    }
    if chunks.is_empty() {
        // Nothing beside the file could be read: the file ends where its
        // last chunk's changes end.
        if let Some(e) = entries.last().copied() {
            let mut src = Src::File(main);
            end_ns = e.start_ns + u64::from(load(&mut src, &e)?.beats()?) * BEAT_NS;
            let Src::File(f) = src else { unreachable!("made as a file") };
            main = f;
            io(main.seek(SeekFrom::Start(end)))?;
        }
    }
    io(main.write_all(&index_bytes(&entries, end_ns)))?;
    io(main.sync_data())?;
    let _ = fs::remove_file(&closing_path);
    let _ = fs::remove_file(&tail_path);
    Ok(true)
}

/// A recording, opened to play. It may still be growing.
pub struct Recording {
    src: Src,
    origin_ns: u64,
    end_ns: Option<u64>,
    entries: Vec<Entry>,
    /// The chunks not in the file yet.
    live: Vec<Chunk>,
    /// The chunks read last: the one played, and the one it leans on.
    cache: Vec<Chunk>,
}

impl Recording {
    /// Opens a file. Files beside it, if there are any, hold the chunks
    /// still being compressed and recorded.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(path: &Path) -> Result<Recording> {
        let (closing, tail) = (fs::read(beside(path, ".closing")).ok(), fs::read(beside(path, ".tail")).ok());
        Recording::new(Src::File(io(File::open(path))?), closing.as_deref(), tail.as_deref())
    }

    /// Opens a finished recording held in memory.
    pub fn from_bytes(file: Vec<u8>) -> Result<Recording> {
        Recording::new(Src::Bytes(file), None, None)
    }

    fn new(mut src: Src, closing: Option<&[u8]>, tail: Option<&[u8]>) -> Result<Recording> {
        let Scan { origin_ns, entries, end_ns, .. } = scan(&mut src)?;
        let live = live(&mut src, &entries, closing, tail);
        Ok(Recording { src, origin_ns, end_ns, entries, live, cache: Vec::new() })
    }

    /// When the recording began.
    pub fn origin_ns(&self) -> u64 {
        self.origin_ns
    }

    /// The chunks in the file, oldest first.
    pub fn chunks(&self) -> &[Entry] {
        &self.entries
    }

    /// The chunks that hold a full keyframe. A chunk not listed leans on
    /// one that is, so a listed chunk must be kept while a later chunk
    /// leans on it.
    pub fn full_chunks(&self) -> Vec<u64> {
        self.entries.iter().filter(|e| e.map != 0).map(|e| e.start_ns).collect()
    }

    /// When the recording ended: the time a clean finish wrote, or else
    /// the end of the last beat in which something changed.
    pub fn end_ns(&mut self) -> Result<u64> {
        if let Some(ns) = self.end_ns {
            return Ok(ns);
        }
        if let Some(c) = self.live.last() {
            return Ok(c.start_ns + u64::from(c.beats()?) * BEAT_NS);
        }
        let Some(start) = self.entries.last().map(|e| e.start_ns) else { return Ok(self.origin_ns) };
        self.fetch(start)?;
        Ok(start + u64::from(self.chunk(start).expect("fetched").beats()?) * BEAT_NS)
    }

    /// The times of all chunks: those in the file, then those beside it.
    pub(crate) fn starts(&self) -> Vec<u64> {
        self.entries.iter().map(|e| e.start_ns).chain(self.live.iter().map(|c| c.start_ns)).collect()
    }

    /// The record of one chunk, as the file has it.
    pub(crate) fn record(&mut self, start_ns: u64) -> Result<Vec<u8>> {
        if let Some(c) = self.live.iter().find(|c| c.start_ns == start_ns) {
            return c.record();
        }
        let e = *self.entries.iter().find(|e| e.start_ns == start_ns).ok_or(Error::NotFound)?;
        let mut lead = [0u8; LEAD_IN];
        self.src.read_at(e.offset, &mut lead)?;
        let mut record = vec![0u8; LeadIn::parse(&lead)?.len()];
        self.src.read_at(e.offset, &mut record)?;
        Ok(record)
    }

    fn chunk(&self, start_ns: u64) -> Option<&Chunk> {
        self.live.iter().chain(&self.cache).find(|c| c.start_ns == start_ns)
    }

    fn fetch(&mut self, start_ns: u64) -> Result<()> {
        if self.chunk(start_ns).is_some() {
            return Ok(());
        }
        let e = *self.entries.iter().find(|e| e.start_ns == start_ns).ok_or(Error::NotFound)?;
        let c = load(&mut self.src, &e)?;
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
        let starts = || self.entries.iter().map(|e| e.start_ns).chain(self.live.iter().map(|c| c.start_ns));
        let start = starts().filter(|&s| s <= time_ns).last().or_else(|| starts().next()).ok_or(Error::NotFound)?;
        self.fetch(start)?;
        if let Some((ns, _)) = self.chunk(start).expect("fetched").base() {
            self.fetch(ns)?;
            // Fetching the base may have pushed the chunk out.
            self.fetch(start)?;
        }
        let c = self.chunk(start).expect("fetched");
        let base = c.base().and_then(|(ns, _)| self.chunk(ns));
        if time_ns < start {
            return c.slice_start(0, base);
        }
        let beat = ((time_ns - start) / BEAT_NS).min(CHUNK_BEATS - 1) as u32;
        c.seek(beat, base, notes)
    }
}
