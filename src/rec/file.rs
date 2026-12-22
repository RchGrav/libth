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
use std::fs::File;
#[cfg(not(target_arch = "wasm32"))]
use std::io::{Read, Seek, SeekFrom};
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use super::chunk::{Chunk, LeadIn, LEAD_IN, MAX_RAW};
pub(crate) use super::file_refresh::RefreshState;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use super::file_refresh::beside;
#[cfg(not(target_arch = "wasm32"))]
pub(super) use super::file_refresh::sidecar;
#[cfg(not(target_arch = "wasm32"))]
use super::file_refresh::{stat_all, try_refresh_incremental, FileStamp};
use super::frame::Frame;
use super::play::Note;
use super::CHUNK_BEATS;
mod idle;
use crate::{Error, Result, BEAT_NS};

pub(crate) const FILE_MAGIC: &[u8; 8] = b"THREC006";
pub(crate) const HEADER: u64 = 16;
pub(crate) const TAIL_MAGIC: &[u8; 4] = b"THT6";
pub(crate) const TAIL_HEADER: usize = 4 + 8 + 8 + 1;
pub use super::file_index::Entry;
pub(crate) use super::file_index::{index_bytes, scan, Scan};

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
    fn whole(&self, file: i32) -> Result<Option<Vec<u8>>> {
        let Some(len) = self.len(file) else { return Ok(None) };
        if len > (MAX_RAW + LEAD_IN) as u64 { return Err(Error::BudgetExceeded); }
        let mut bytes = vec![0; len as usize];
        Ok(self.read_at(file, 0, &mut bytes).ok().map(|_| bytes))
    }
}

pub(crate) fn load_with_seed(src: &mut Src, e: &Entry, seed: &mut Option<Vec<u8>>) -> Result<Chunk> {
    let mut lead = [0u8; LEAD_IN];
    src.read_at(e.offset, &mut lead)?;
    let l = LeadIn::parse(&lead)?;
    if src.len()?.saturating_sub(e.offset) < l.len() as u64 { return Err(Error::Corrupt); }
    let mut rec = vec![0u8; l.len()];
    src.read_at(e.offset, &mut rec)?;
    if l.codec == super::seed::SEEDED {
        if seed.is_none() {
            *seed = Some(super::seed::first(src)?);
        }
        rec = super::seed::expand(&rec, seed.as_deref().expect("seed loaded"))?;
    }
    Ok(Chunk::parse(&rec)?.0)
}

pub(crate) fn load(src: &mut Src, e: &Entry) -> Result<Chunk> {
    let mut seed = None;
    load_with_seed(src, e, &mut seed)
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
    pub(crate) window: Option<crate::run::RunWindow>,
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
    /// Cached 32 KiB Zstd seed dictionary from chunk 0 for codec 2 (`SEEDED`).
    seed: Option<Vec<u8>>,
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
        let (closing, tail) = (sidecar(&beside(path, ".closing"))?, sidecar(&beside(path, ".tail"))?);
        let mut r = Recording::new(Src::File(io(File::open(path))?), closing.as_deref(), tail.as_deref())?;
        r.path = Some(path.to_owned());
        r.stamps = Some(stamps);
        Ok(r)
    }

    /// Read a snapshot from a file opened by the application. The sidecar
    /// buffers are borrowed only for this call. Reopen to observe later writes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_file(file: File, closing: Option<&[u8]>, tail: Option<&[u8]>) -> Result<Recording> {
        Self::new(Src::File(file), closing, tail)
    }

    /// Opens a recording read through calls in place of its files.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_calls(calls: Calls) -> Result<Recording> {
        let (closing, tail) = (calls.whole(1)?, calls.whole(2)?);
        let mut r = Recording::new(Src::Calls(calls), closing.as_deref(), tail.as_deref())?;
        r.calls = Some(calls);
        Ok(r)
    }

    /// Reads the file again if `NAME`, `NAME.closing`, or `NAME.tail` changed.
    /// Returns a `RefreshState` distinguishing unchanged, tail/append-only, and full reload.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn refresh_state(&mut self) -> Result<RefreshState> {
        if let Some(path) = self.path.clone() {
            let new_stamps = stat_all(&path);
            if self.stamps == Some(new_stamps) {
                return Ok(RefreshState::Unchanged);
            }
            if let Some(old_stamps) = self.stamps {
                if let Some(sealed_chunks) = try_refresh_incremental(
                    &path,
                    old_stamps,
                    new_stamps,
                    self.end_ns,
                    &mut self.src,
                    &mut self.entries,
                    &mut self.kept,
                    &mut self.live,
                    &mut self.cache,
                )? {
                    self.stamps = Some(new_stamps);
                    return Ok(RefreshState::TailOnly { sealed_chunks });
                }
            }
            let window = self.window;
            *self = Recording::open(&path)?;
            self.window = window;
            return Ok(RefreshState::Reloaded);
        }
        if let Some(calls) = self.calls {
            let window = self.window;
            *self = Recording::from_calls(calls)?;
            self.window = window;
            return Ok(RefreshState::Reloaded);
        }
        Ok(RefreshState::Unchanged)
    }

    /// Reads the file again if `NAME`, `NAME.closing`, or `NAME.tail` changed.
    /// Returns `true` when reloaded, `false` when unchanged (keeping `cache`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn refresh_changed(&mut self) -> Result<bool> {
        Ok(!matches!(self.refresh_state()?, RefreshState::Unchanged))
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
            window: None,
            src,
            kept: end,
            origin_ns,
            end_ns,
            entries,
            live,
            cache: Vec::new(),
            seed: None,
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

    fn selected(&self, start: u64) -> bool {
        self.window.is_none_or(|w| w.contains(start))
    }

    /// The selected chunk times, including live chunks beside the file.
    pub(crate) fn starts(&self) -> Vec<u64> {
        self.entries.iter().map(|e| e.start_ns).chain(self.live.iter().map(|c| c.start_ns))
            .filter(|&s| self.selected(s)).collect()
    }

    /// A standalone record. Expand any reference to the file dictionary.
    pub fn record(&mut self, start_ns: u64) -> Result<Vec<u8>> {
        if !self.selected(start_ns) { return Err(Error::NotFound); }
        if let Some(c) = self.live.iter().find(|c| c.start_ns == start_ns) {
            return c.record();
        }
        let e = *self.entries.iter().find(|e| e.start_ns == start_ns).ok_or(Error::NotFound)?;
        let mut lead = [0u8; LEAD_IN];
        self.src.read_at(e.offset, &mut lead)?;
        let l = LeadIn::parse(&lead)?;
        if self.src.len()?.saturating_sub(e.offset) < l.len() as u64 { return Err(Error::Corrupt); }
        let mut record = vec![0u8; l.len()];
        self.src.read_at(e.offset, &mut record)?;
        if l.codec == super::seed::SEEDED {
            if self.seed.is_none() {
                self.seed = Some(super::seed::first(&mut self.src)?);
            }
            return super::seed::expand(&record, self.seed.as_deref().expect("seed loaded"));
        }
        Ok(record)
    }

    /// Number of decompressed closed chunks currently held in memory.
    pub fn cached_chunks(&self) -> usize {
        self.cache.len()
    }

    pub(crate) fn chunk(&self, start_ns: u64) -> Option<&Chunk> {
        self.live.iter().chain(&self.cache).find(|c| c.start_ns == start_ns)
    }


    /// Returns the code page (`Glyphs`) for the chunk covering `time_ns`.
    pub fn glyphs_at(&mut self, time_ns: u64) -> Result<&super::moves::Glyphs> {
        let start = self.prepare_chunk(time_ns)?;
        Ok(self.chunk(start).ok_or(Error::NotFound)?.glyphs())
    }

    pub(super) fn fetch(&mut self, start_ns: u64) -> Result<()> {
        if self.chunk(start_ns).is_some() {
            return Ok(());
        }
        let e = *self.entries.iter().find(|e| e.start_ns == start_ns).ok_or(Error::NotFound)?;
        let c = load_with_seed(&mut self.src, &e, &mut self.seed)?;
        if self.cache.len() >= 32 {
            self.cache.remove(0);
        }
        self.cache.push(c);
        Ok(())
    }

    pub(crate) fn prepare_chunk(&mut self, time_ns: u64) -> Result<u64> {
        let starts = || self.entries.iter().map(|e| e.start_ns).chain(self.live.iter().map(|c| c.start_ns))
            .filter(|&s| self.selected(s));
        let start = starts().rfind(|&s| s <= time_ns).or_else(|| starts().next()).ok_or(Error::NotFound)?;
        self.fetch(start)?;
        if let Some((ns, _)) = self.chunk(start).expect("fetched").base() {
            if !self.selected(ns) { return Err(Error::NotFound); }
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

    // A closed run may end partway through the last beat. The next chunk
    // bounds an earlier launch even if the file has since been appended.
    pub(super) fn beat_fraction(&self, start: u64, time: u64) -> f64 {
        let elapsed = (time - start) % BEAT_NS;
        let beat = time - elapsed;
        let end = self.beat_end(start, beat);
        if time >= end { 1.0 } else { elapsed as f64 / (end - beat) as f64 }
    }

    pub(crate) fn beat_end(&self, start: u64, beat: u64) -> u64 {
        let mut end = beat.saturating_add(BEAT_NS);
        if let Some(limit) = self.window.map(|w| w.end_ns).or(self.end_ns) {
            end = end.min(limit);
        }
        let next = self.entries.partition_point(|e| e.start_ns <= start);
        if let Some(t) = self.entries.get(next).map(|e| e.start_ns)
            .or_else(|| self.live.iter().find(|c| c.start_ns > start).map(|c| c.start_ns))
        {
            end = end.min(t);
        }
        end
    }

    /// The screen a player shows at a time while it plays: `seek` with the
    /// moves of the time's beat spread across the beat in the order they
    /// were made, as many as the time has reached.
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
        let part = if spread && beats < CHUNK_BEATS { self.beat_fraction(start, time_ns) } else { 1.0 };
        c.seek_part(beats.min(CHUNK_BEATS - 1) as u32, part, base, notes)
    }
}
