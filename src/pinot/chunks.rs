//! Recording storage. File rotation is independent of frame promotion.
//! Each record carries the PNUN and link additions belonging to that frame.
//! Logical operations carry the new text once, as they do on the live wire.
use super::{
    archive::PinotArchive,
    block::BeatRecord,
    get_varint,
    glyphs::{decode_string_list, encode_string_list},
    put_varint,
    recorder::PinotRecorder,
    BEAT_NS, BLOCK_BEATS,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
pub(crate) mod linked;
#[path = "chunks/session.rs"]
mod selection;
pub use selection::at_time;
pub(crate) use selection::path_at_time;
use crate::ffi_rec::metrics;
mod window;
pub(crate) use window::isolated;
mod recover;
pub(crate) mod tail;
pub(crate) mod relay;
use recover::{assemble, assemble_with_cancel};

const WINDOW: u64 = 3840;
const GRACE_BEAT: u64 = 3360;
const HEADER: usize = 48;
const FLAG_KF_NEWCOMERS: u8 = 1;
const FLAG_CHUNK_ZSTD: u8 = 1 << 1;
pub const MIN_ROTATE_BYTES: usize = 64 * 1024;
pub const SPLIT_BYTES: usize = 256 * 1024;

/// Split before the 4-minute (`3,840`-beat) boundary once the active chunk has
/// hit `256 KiB` while still under `3.5` minutes (`beat % 3840 < 3360`) on the
/// absolute session grid. Past `3.5` minutes, let the file ride to the `4:00`
/// multiple regardless of size.
///
/// Example: if Chunk 0 hits `256 KiB` at `3:00` (`beat 2880`), it splits at
/// `3:00`, and Chunk 1 runs for the remaining `1` minute to close on `4:00`.
pub fn split_after(beat: u64, bytes: usize) -> bool {
    beat % WINDOW < GRACE_BEAT && bytes >= SPLIT_BYTES
}

/// Rotate at an absolute 4-minute (`3,840`-beat) boundary only once the active
/// chunk has accumulated at least `64 KiB`. Under `64 KiB`, keep appending
/// across `4:00` boundaries with no spare keyframe until `>= 64 KiB` at a `4:00`
/// multiple.
pub fn rotate_before(prev_beat: u64, beat: u64, bytes: usize) -> bool {
    beat / WINDOW != prev_beat / WINDOW && bytes >= MIN_ROTATE_BYTES
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Pinot recording chunk")
}
pub(super) fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}
fn unique(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}
fn number(src: &mut &[u8]) -> io::Result<usize> {
    let (val, n) = get_varint(src).ok_or_else(invalid)?;
    *src = &src[n..];
    val.try_into().map_err(|_| invalid())
}
fn take<'a>(src: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (v, rest) = src.split_at_checked(n).ok_or_else(invalid)?;
    *src = rest;
    Ok(v)
}
fn counted<'a>(src: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let n = number(src)?;
    take(src, n)
}
fn bytes(dst: &mut Vec<u8>, data: &[u8]) {
    put_varint(dst, data.len() as u64);
    dst.extend_from_slice(data)
}

#[derive(Clone, PartialEq)]
struct Header {
    flags: u8,
    rows: u16,
    cols: u16,
    inherited: u16,
    active_thalt: u16,
    session: u64,
    ns: u64,
    window: u64,
    index: u32,
    base: u32,
}
impl Header {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(b"PNCH008")?;
        out.write_all(&[self.flags])?;
        for n in [self.rows, self.cols, self.inherited, self.active_thalt] {
            out.write_all(&n.to_le_bytes())?;
        }
        for n in [self.session, self.ns, self.window] {
            out.write_all(&n.to_le_bytes())?;
        }
        for n in [self.index, self.base] {
            out.write_all(&n.to_le_bytes())?;
        }
        Ok(())
    }
    fn read(v: &[u8]) -> io::Result<Self> {
        if v.len() >= 7 && &v[..4] == b"PNCH" && &v[..7] != b"PNCH008" {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        if v.len() < HEADER || &v[..7] != b"PNCH008" {
            return Err(invalid());
        }
        let small = |at: usize| u16::from_le_bytes(v[at..at + 2].try_into().unwrap());
        let big = |at: usize| u64::from_le_bytes(v[at..at + 8].try_into().unwrap());
        let h = Self {
            flags: v[7],
            rows: small(8),
            cols: small(10),
            inherited: small(12),
            active_thalt: small(14),
            session: big(16),
            ns: big(24),
            window: big(32),
            index: u32::from_le_bytes(v[40..44].try_into().unwrap()),
            base: u32::from_le_bytes(v[44..48].try_into().unwrap()),
        };
        if h.window != h.ns / BEAT_NS / WINDOW || h.base > h.index || h.cols == 0 || h.rows == 0 {
            return Err(invalid());
        }
        Ok(h)
    }
    fn name(&self) -> String {
        format!("{}_{:x}", self.index, self.ns)
    }
}

#[derive(Clone, Default)]
struct Footer {
    frames: usize,
    bitmap: Vec<u8>,
}
impl Footer {
    /// Mark 1 bit per recorded frame ordinal (`0` bits for silent idle spans).
    fn mark_frame(&mut self, full: bool) {
        let idx = self.frames;
        self.frames += 1;
        self.bitmap.resize(idx / 8 + 1, 0);
        if full {
            self.bitmap[idx / 8] |= 1 << (idx % 8);
        }
    }
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&[0])?;
        out.write_all(&self.bitmap)?;
        out.write_all(&(self.bitmap.len() as u16).to_le_bytes())?;
        out.write_all(b"PNBM")
    }
}

mod writer;
pub use writer::ChunkWriter;
fn lock(dir: &Path) -> io::Result<File> {
    let handle = File::open(dir)?;
    handle.try_lock().map_err(io::Error::from)?;
    Ok(handle)
}

#[derive(Clone)]
struct Frame {
    beat: u64,
    prefix: Vec<u8>,
    undo: Vec<u8>,
    links: Vec<String>,
    record: BeatRecord,
}
#[derive(Clone)]
struct Chunk {
    path: PathBuf,
    h: Header,
    prior_newcomers: Vec<String>,
    frames: Vec<Frame>,
    dirty: bool,
    complete: usize,
    footer: Footer,
}
fn record(src: &[u8], beat: u64) -> io::Result<BeatRecord> {
    let (r, n) = BeatRecord::decode(src, (beat % u64::from(BLOCK_BEATS)) as u16).map_err(|_| invalid())?;
    if n != src.len() || r.is_keyframe() == r.is_differential() {
        return Err(invalid());
    }
    Ok(r)
}
impl Frame {
 fn parse(mut payload:&[u8],h:&Header,last:Option<u64>,footer:&mut Footer)->io::Result<Self>{
            let raw = payload;
            let delta = number(&mut payload)?;
            let beat = (h.ns / BEAT_NS).checked_add(delta as u64).ok_or_else(invalid)?;
            if last.map_or(delta != 0, |b| b >= beat) {
                return Err(invalid());
            }
            let undo = counted(&mut payload)?.to_owned();
            let mut links = Vec::new();
            for _ in 0..number(&mut payload)? {
                links.push(
                    std::str::from_utf8(counted(&mut payload)?)
                        .map_err(|_| invalid())?
                        .to_owned(),
                )
            }
            let record = record(payload, beat)?;
            footer.mark_frame(record.is_keyframe());
            Ok(Frame {
                beat,
                prefix: raw[..raw.len() - payload.len()].to_vec(),
                undo,
                links,
                record,
            })
 }
}
impl Chunk {
    fn load_with_cancel(path: PathBuf, cancel: &AtomicBool) -> io::Result<Self> {
        use std::io::Read;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        metrics::read(data.len());
        metrics::allocated(data.len());
        Self::parse_with_cancel(path, &data, cancel)
    }
    fn parse(path: PathBuf, data: &[u8]) -> io::Result<Self> {
        Self::parse_with_cancel(path, data, &AtomicBool::new(false))
    }
    fn parse_with_cancel(path: PathBuf, data: &[u8], cancel: &AtomicBool) -> io::Result<Self> {
        if cancel.load(Ordering::Relaxed) { return Err(cancelled()); }
        let h = Header::read(data)?;
        if path.file_name().and_then(|s| s.to_str()) != Some(&h.name()) {
            return Err(invalid());
        }
        let mut src = &data[HEADER..];
        let mut prior_newcomers = Vec::new();
        if (h.flags & FLAG_KF_NEWCOMERS) != 0 {
            let (list, n) = decode_string_list(src).ok_or_else(invalid)?;
            src = &src[n..];
            prior_newcomers = list;
        }
        let decoded_body;
        let mut expected_footer: Option<Vec<u8>> = None;
        let is_zstd = (h.flags & FLAG_CHUNK_ZSTD) != 0;
        if is_zstd {
            // Trailing uncompressed footer: [0x00][bitmap][bitmap_len: u16 LE][b"PNBM"]
            if src.len() < 7 || &src[src.len() - 4..] != b"PNBM" {
                return Err(invalid());
            }
            let bmlen = u16::from_le_bytes([src[src.len() - 6], src[src.len() - 5]]) as usize;
            let foot_start = src.len().checked_sub(7 + bmlen).ok_or_else(invalid)?;
            if src[foot_start] != 0 {
                return Err(invalid());
            }
            expected_footer = Some(src[foot_start..].to_vec());
            decoded_body = crate::zstd_native::decompress_concatenated(&src[..foot_start], 64 << 20)
                .map_err(|_| invalid())?;
            metrics::decompressed(decoded_body.len());
            metrics::allocated(decoded_body.len());
            src = &decoded_body;
        }
        let mut frames = Vec::<Frame>::new();
        let mut footer = Footer::default();
        let mut dirty = !is_zstd;
        let mut complete = if is_zstd { data.len() } else { data.len() - src.len() };
        while !src.is_empty() {
            let Ok(payload) = counted(&mut src) else {
                if is_zstd {
                    return Err(invalid());
                }
                break;
            };
            if payload.is_empty() {
                if is_zstd {
                    return Err(invalid());
                }
                let mut expected = Vec::new();
                footer.write(&mut expected)?;
                if src != &expected[1..] && !expected[1..].starts_with(src) {
                    return Err(invalid());
                }
                dirty = src != &expected[1..];
                break;
            }
            if (frames.len() & 63) == 0 && cancel.load(Ordering::Relaxed) { return Err(cancelled()); }
            frames.push(Frame::parse(payload, &h, frames.last().map(|f| f.beat), &mut footer)?);
            if !is_zstd {
                complete = data.len() - src.len();
            }
        }
        if frames.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(exp) = expected_footer {
            let mut got = Vec::new();
            footer.write(&mut got)?;
            if exp != got {
                return Err(invalid());
            }
        }
        metrics::decoded(frames.len());
        Ok(Self {
            path,
            h,
            prior_newcomers,
            frames,
            dirty,
            complete,
            footer,
        })
    }
    fn save(&self) -> io::Result<()> {
        let mut raw_body = Vec::new();
        let mut footer = Footer::default();
        for f in &self.frames {
            let mut payload = f.prefix.clone();
            f.record.encode(&mut payload);
            put_varint(&mut raw_body, payload.len() as u64);
            raw_body.extend_from_slice(&payload);
            footer.mark_frame(f.record.is_keyframe());
        }
        let mut h = self.h.clone();
        let body = match crate::zstd_native::compress(&raw_body, crate::pinot::archive::PINOT_ZSTD_LEVEL).map_err(|_| invalid())? {
            Some(comp) => {
                h.flags |= FLAG_CHUNK_ZSTD;
                comp
            }
            None => {
                h.flags &= !FLAG_CHUNK_ZSTD;
                raw_body
            }
        };
        let temp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = unique(&temp)?;
        let result = (|| {
            h.write(&mut file)?;
            if (h.flags & FLAG_KF_NEWCOMERS) != 0 {
                let mut pfx = Vec::new();
                encode_string_list(&self.prior_newcomers, &mut pfx);
                file.write_all(&pfx)?;
            }
            file.write_all(&body)?;
            footer.write(&mut file)?;
            file.sync_all()?;
            fs::rename(&temp, &self.path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}
fn load(dir: &Path) -> io::Result<Vec<Chunk>> { load_with_cancel(dir, &AtomicBool::new(false)) }
fn load_with_cancel(dir: &Path, cancel: &AtomicBool) -> io::Result<Vec<Chunk>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        if cancel.load(Ordering::Relaxed) { return Err(cancelled()); }
        let e = entry?;
        if !e.file_type()?.is_file() { continue; }
        if e.file_name()
            .to_str()
            .and_then(|n| n.split_once('_'))
            .is_some_and(|(i, t)| i.parse::<u32>().is_ok() && u64::from_str_radix(t, 16).is_ok())
        {
            files.push(Chunk::load_with_cancel(e.path(), cancel)?);
        }
    }
    files.sort_by_key(|c| c.h.index);
    validate(&files)?;
    Ok(files)
}
fn validate(files: &[Chunk]) -> io::Result<()> {
    if files.iter().any(|c| c.frames.is_empty())
        || files.windows(2).any(|p| {
            p[0].h.index >= p[1].h.index
                || p[0].h.session != p[1].h.session
                || p[0].frames.last().unwrap().beat >= p[1].frames[0].beat
        })
    {
        return Err(invalid());
    }
    Ok(())
}
/// A process record can have multiple independent launches. Each launch
/// starts chunk numbering at zero and uses the run index's exact timestamp.
/// Standalone holder output is already a session directory.
pub fn session(dir: &Path, start: Option<u64>) -> io::Result<PathBuf> {
    if !dir.is_dir() {
        return Ok(dir.into());
    }
    let mut latest = None;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(hex) = name.to_str().filter(|s| s.len() == 16) else {
            continue;
        };
        let Ok(ns) = u64::from_str_radix(hex, 16) else { continue };
        if Some(ns) == start {
            return Ok(entry.path());
        }
        if latest.as_ref().is_none_or(|&(was, _)| ns > was) {
            latest = Some((ns, entry.path()));
        }
    }
    match (latest, start) {
        (None, _) => Ok(dir.into()),
        (Some((_, p)), None) => Ok(p),
        _ => Err(io::ErrorKind::NotFound.into()),
    }
}
pub fn read_chunks(dir: &Path) -> io::Result<PinotArchive> {
    assemble(&mut load(&session(dir, None)?)?, false)
}
/// Only for a stopped writer. Ordinary reads never modify a live recording.
pub fn repair_chunks(dir: &Path) -> io::Result<()> {
    let path = session(dir, None)?;
    let dir = path.as_path();
    let _lock = lock(dir)?;
    let mut chunks = load(dir)?;
    // Only a torn, unsealed tail needs sealing. Gap repair never
    // changes the surviving records or their dependency headers.
    if let Some(c)=chunks.last().filter(|c| c.dirty) {c.save()?;}
    assemble(&mut chunks, true)?;
    Ok(())
}

/// A standalone export may have any user-supplied extension.
pub fn is_archive(path: &Path) -> bool {
    use std::io::Read;
    let mut magic=[0u8;8];
    path.is_file() && File::open(path).and_then(|mut f|f.read_exact(&mut magic)).is_ok() && &magic==b"PINOT002"
}

/// Open the recording directory or its single-file archive export.
pub fn open(path: &Path) -> io::Result<(PinotArchive, u64)> {
    open_timed(path).map(|(a, size, _)| (a, size))
}
pub(crate) fn open_timed(path: &Path) -> io::Result<(PinotArchive, u64, u64)> {
    open_timed_with_cancel(path, &AtomicBool::new(false))
}
pub(crate) fn open_timed_with_cancel(path: &Path, cancel: &AtomicBool) -> io::Result<(PinotArchive, u64, u64)> {
    if cancel.load(Ordering::Relaxed) { return Err(cancelled()); }
    if path.is_dir() {
        let path = session(path, None)?;
        let mut files = load_with_cancel(&path, cancel)?;
        let origin = files.first().ok_or_else(invalid)?.h.session;
        let archive = assemble_with_cancel(&mut files, false, cancel)?;
        let mut size = 0;
        for e in fs::read_dir(path)? {
            let e = e?;
            if e.file_type()?.is_file() { size += e.metadata()?.len(); }
        }
        Ok((archive, size, origin))
    } else {
        let bytes = fs::read(path)?;
        if cancel.load(Ordering::Relaxed) { return Err(cancelled()); }
        if bytes.len() >= 8 && (&bytes[..8] == b"PINOT001" || &bytes[..8] == b"TH000006") {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        let archive = PinotArchive::decode(&bytes).map_err(|e| match e {
            crate::Error::Unsupported => io::Error::from(io::ErrorKind::Unsupported),
            _ => invalid(),
        })?;
        Ok((archive, bytes.len() as u64, 0))
    }
}

#[cfg(test)]
mod refresh_test;
#[cfg(test)]
mod cancel_test;
