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
use std::fs::{self, File};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Seek, SeekFrom};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

use super::chunk::{Chunk, LeadIn, LEAD_IN};
use super::frame::Frame;
use super::play::Note;
use super::CHUNK_BEATS;
use crate::{Error, Result, BEAT_NS};

pub(crate) const FILE_MAGIC: &[u8; 8] = b"THREC005";
pub(crate) const HEADER: u64 = 16;
pub(crate) const TAIL_MAGIC: &[u8; 4] = b"THT5";
pub(crate) const TAIL_HEADER: usize = 4 + 8 + 8 + 1;
const INDEX_MAGIC: &[u8; 4] = b"THIX";
const INDEX_ENTRY: usize = 8 + 8 + 2;
/// After the entries: the end time, the count, the magic again.
const INDEX_END: usize = 8 + 4 + 4;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|_| Error::Io)
}

/// Calls that read a recording's files in place of the files: for a
/// recording on another machine (`th_play_open_io`). File 0 is `NAME`,
/// 1 `NAME.closing`, and 2 `NAME.tail`. `size` gives 0 and the file's size,
/// or -1 when the file is not there; `read_at` gives 0 with all `len`
/// bytes at `offset`, or -1.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Calls {
    pub ctx: *mut std::ffi::c_void,
    pub size: unsafe extern "C" fn(*mut std::ffi::c_void, std::ffi::c_int, *mut u64) -> std::ffi::c_int,
    pub read_at:
        unsafe extern "C" fn(*mut std::ffi::c_void, std::ffi::c_int, u64, *mut std::ffi::c_void, usize) -> std::ffi::c_int,
}

#[cfg(not(target_arch = "wasm32"))]
impl Calls {
    fn len(&self, file: i32) -> Option<u64> {
        let mut n = 0u64;
        // SAFETY: the caller of th_play_open_io gave calls that take these arguments.
        (unsafe { (self.size)(self.ctx, file, &mut n) } == 0).then_some(n)
    }

    fn read_at(&self, file: i32, pos: u64, buf: &mut [u8]) -> Result<()> {
        // SAFETY: buf is valid for buf.len() bytes, as read_at may write.
        let r = unsafe { (self.read_at)(self.ctx, file, pos, buf.as_mut_ptr().cast(), buf.len()) };
        if r == 0 { Ok(()) } else { Err(Error::Io) }
    }

    /// A whole file beside `NAME`, or None.
    fn whole(&self, file: i32) -> Option<Vec<u8>> {
        let mut bytes = vec![0; usize::try_from(self.len(file)?).ok()?];
        self.read_at(file, 0, &mut bytes).ok()?;
        Some(bytes)
    }
}

/// Where a recording's bytes are: a file, calls, or memory.
pub(crate) enum Src {
    #[cfg(not(target_arch = "wasm32"))]
    File(File),
    #[cfg(not(target_arch = "wasm32"))]
    Calls(Calls),
    Bytes(Vec<u8>),
}

impl Src {
    pub(crate) fn len(&mut self) -> Result<u64> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Src::File(f) => Ok(io(f.metadata())?.len()),
            #[cfg(not(target_arch = "wasm32"))]
            Src::Calls(c) => c.len(0).ok_or(Error::Io),
            Src::Bytes(b) => Ok(b.len() as u64),
        }
    }

    pub(crate) fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> Result<()> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Src::File(f) => {
                io(f.seek(SeekFrom::Start(pos)))?;
                io(f.read_exact(buf))
            }
            #[cfg(not(target_arch = "wasm32"))]
            Src::Calls(c) => c.read_at(0, pos, buf),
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
pub(crate) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    len: u64,
    mtime: Option<SystemTime>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileStamp {
    fn of(path: &Path) -> FileStamp {
        match fs::metadata(path) {
            Ok(m) => FileStamp { exists: true, len: m.len(), mtime: m.modified().ok() },
            Err(_) => FileStamp { exists: false, len: 0, mtime: None },
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn stat_all(path: &Path) -> [FileStamp; 3] {
    [FileStamp::of(path), FileStamp::of(&beside(path, ".closing")), FileStamp::of(&beside(path, ".tail"))]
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
    for e in raw[4..].as_chunks::<INDEX_ENTRY>().0 {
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

pub(crate) struct Scan {
    pub(crate) origin_ns: u64,
    pub(crate) entries: Vec<Entry>,
    /// Where the last whole record ends.
    pub(crate) end: u64,
    /// The end time, when the file finished cleanly.
    pub(crate) end_ns: Option<u64>,
}

pub(crate) fn scan(src: &mut Src) -> Result<Scan> {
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

pub(crate) fn load(src: &mut Src, e: &Entry) -> Result<Chunk> {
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
pub(crate) fn live(src: &mut Src, entries: &[Entry], closing: Option<&[u8]>, tail: Option<&[u8]>) -> Vec<Chunk> {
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

/// A recording, opened to play. It may still be growing.
pub struct Recording {
    src: Src,
    /// Where the file's last whole chunk ends: the bytes before it never
    /// change (an append or a recovery cuts the file back to here).
    kept: u64,
    origin_ns: u64,
    end_ns: Option<u64>,
    entries: Vec<Entry>,
    /// The chunks not in the file yet.
    live: Vec<Chunk>,
    /// The chunks read last: the one played, and the one it leans on.
    cache: Vec<Chunk>,
    /// The chunk of the last seek: its code page gives the screen its text.
    shown: Option<u64>,
    /// The file's name, to read it again when it has grown.
    #[cfg(not(target_arch = "wasm32"))]
    path: Option<PathBuf>,
    /// Stat snapshots of `NAME`, `NAME.closing`, and `NAME.tail` at open.
    #[cfg(not(target_arch = "wasm32"))]
    stamps: Option<[FileStamp; 3]>,
    /// The calls it is read through, to read it again the same way.
    #[cfg(not(target_arch = "wasm32"))]
    calls: Option<Calls>,
}

impl Recording {
    /// Opens a file. Files beside it, if there are any, hold the chunks
    /// still being compressed and recorded.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(path: &Path) -> Result<Recording> {
        let stamps = stat_all(path);
        let (closing, tail) = (fs::read(beside(path, ".closing")).ok(), fs::read(beside(path, ".tail")).ok());
        let mut r = Recording::new(Src::File(io(File::open(path))?), closing.as_deref(), tail.as_deref())?;
        r.path = Some(path.to_owned());
        r.stamps = Some(stamps);
        Ok(r)
    }

    /// Opens a recording read through calls in place of its files.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_calls(calls: Calls) -> Result<Recording> {
        let (closing, tail) = (calls.whole(1), calls.whole(2));
        let mut r = Recording::new(Src::Calls(calls), closing.as_deref(), tail.as_deref())?;
        r.calls = Some(calls);
        Ok(r)
    }

    /// Reads the file again if `NAME`, `NAME.closing`, or `NAME.tail` changed.
    /// Returns `true` when reloaded, `false` when unchanged (keeping `cache`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn refresh_changed(&mut self) -> Result<bool> {
        if let Some(path) = self.path.clone() {
            if self.stamps == Some(stat_all(&path)) {
                return Ok(false);
            }
            *self = Recording::open(&path)?;
            return Ok(true);
        }
        if let Some(calls) = self.calls {
            *self = Recording::from_calls(calls)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Reads the file again when it has grown.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn refresh(&mut self) -> Result<()> {
        self.refresh_changed().map(|_| ())
    }

    /// Opens a finished recording held in memory.
    pub fn from_bytes(file: Vec<u8>) -> Result<Recording> {
        Recording::new(Src::Bytes(file), None, None)
    }

    fn new(mut src: Src, closing: Option<&[u8]>, tail: Option<&[u8]>) -> Result<Recording> {
        let Scan { origin_ns, entries, end, end_ns } = scan(&mut src)?;
        let live = live(&mut src, &entries, closing, tail);
        Ok(Recording {
            src,
            kept: end,
            origin_ns,
            end_ns,
            entries,
            live,
            cache: Vec::new(),
            shown: None,
            #[cfg(not(target_arch = "wasm32"))]
            path: None,
            #[cfg(not(target_arch = "wasm32"))]
            stamps: None,
            #[cfg(not(target_arch = "wasm32"))]
            calls: None,
        })
    }

    /// The bytes of the file before this offset never change, and may be
    /// kept by a reader that reads them from far away.
    pub fn kept_end(&self) -> u64 {
        self.kept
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

    /// The UTF-8 text of a character number on the screen that the last
    /// `seek` gave. Numbers belong to a chunk, so ask before the next seek.
    pub fn text(&self, glyph: u32) -> Option<&[u8]> {
        self.chunk(self.shown?)?.glyphs().text(glyph)
    }

    /// The chunk of the last seek, by its time. Character numbers on that
    /// seek's screen belong to this chunk.
    pub fn shown(&self) -> Option<u64> {
        self.shown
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

    /// Number of decompressed closed chunks currently held in memory.
    pub fn cached_chunks(&self) -> usize {
        self.cache.len()
    }

    pub(crate) fn chunk(&self, start_ns: u64) -> Option<&Chunk> {
        self.live.iter().chain(&self.cache).find(|c| c.start_ns == start_ns)
    }

    pub(crate) fn chunk_for_time(&self, time_ns: u64) -> Option<&Chunk> {
        self.live
            .iter()
            .chain(&self.cache)
            .filter(|c| c.start_ns <= time_ns)
            .max_by_key(|c| c.start_ns)
            .or_else(|| self.live.first().or_else(|| self.cache.first()))
    }

    /// Returns the code page (`Glyphs`) for the chunk covering `time_ns`.
    pub fn glyphs_at(&mut self, time_ns: u64) -> Result<&super::moves::Glyphs> {
        let start = self.prepare_chunk(time_ns)?;
        Ok(self.chunk(start).ok_or(Error::NotFound)?.glyphs())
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

    pub(crate) fn prepare_chunk(&mut self, time_ns: u64) -> Result<u64> {
        let starts = || self.entries.iter().map(|e| e.start_ns).chain(self.live.iter().map(|c| c.start_ns));
        let start = starts().rfind(|&s| s <= time_ns).or_else(|| starts().next()).ok_or(Error::NotFound)?;
        self.fetch(start)?;
        if let Some((ns, _)) = self.chunk(start).expect("fetched").base() {
            self.fetch(ns)?;
            // Fetching the base may have pushed the chunk out.
            self.fetch(start)?;
        }
        self.shown = Some(start);
        Ok(start)
    }

    /// The screen at a time. Before the first change it is the screen the
    /// recording began with; after the last, the last. With `notes`, also
    /// what the moves since the keyframe replaced, to step backward.
    pub fn seek(&mut self, time_ns: u64, notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        self.seek_at(time_ns, false, notes)
    }

    /// The screen a player shows at a time while it plays: `seek` with the
    /// moves of the time's beat spread across the beat in the order they
    /// were made, as many as the time has reached (SPEC.md A19).
    pub fn seek_spread(&mut self, time_ns: u64, notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        self.seek_at(time_ns, true, notes)
    }

    fn seek_at(&mut self, time_ns: u64, spread: bool, notes: Option<&mut Vec<Note>>) -> Result<Frame> {
        let start = self.prepare_chunk(time_ns)?;
        let c = self.chunk(start).expect("fetched");
        let base = c.base().and_then(|(ns, _)| self.chunk(ns));
        if time_ns < start {
            return c.slice_start(0, base);
        }
        let beats = (time_ns - start) / BEAT_NS;
        let part = if spread && beats < CHUNK_BEATS { ((time_ns - start) % BEAT_NS) as f64 / BEAT_NS as f64 } else { 1.0 };
        c.seek_part(beats.min(CHUNK_BEATS - 1) as u32, part, base, notes)
    }
}
