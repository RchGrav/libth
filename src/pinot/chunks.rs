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
    time::{SystemTime, UNIX_EPOCH},
};
pub(crate) mod linked;
#[path = "chunks/session.rs"]
mod selection;
pub use selection::at_time;
mod recover;
pub(crate) mod sidecar;
pub(crate) mod tail;
pub(crate) mod relay;
use recover::assemble;

const WINDOW: u64 = 3840;
const HEADER: usize = 48;
const FLAG_KF_NEWCOMERS: u8 = 1;
pub const MIN_ROTATE_BYTES: usize = 64 * 1024;

pub fn split_after(beat: u64, bytes: usize) -> bool {
    if beat % WINDOW < 3360 {
        bytes >= 256 * 1024
    } else {
        bytes > 288 * 1024
    }
}

/// Rotate at a 4-minute (`3,840`-beat) boundary only once the active file has
/// accumulated at least `64 KiB`, allowing multiple quiet 4-minute windows to
/// share one file while keeping rotations aligned to the 4-minute grid.
pub fn rotate_before(prev_beat: u64, beat: u64, bytes: usize) -> bool {
    beat / WINDOW != prev_beat / WINDOW && bytes >= MIN_ROTATE_BYTES
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Pinot recording chunk")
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

#[derive(Clone)]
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
        out.write_all(b"PNCH007")?;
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
        if v.len() < HEADER || &v[..7] != b"PNCH007" {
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

#[derive(Default)]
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

struct Frame {
    beat: u64,
    prefix: Vec<u8>,
    undo: Vec<u8>,
    links: Vec<String>,
    record: BeatRecord,
}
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
    fn load(path: PathBuf) -> io::Result<Self> {
        use std::io::Read;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Self::parse(path, &data)
    }
    fn parse(path: PathBuf, data: &[u8]) -> io::Result<Self> {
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
        let mut frames = Vec::<Frame>::new();
        let mut footer = Footer::default();
        let mut dirty = true;
        let mut complete = data.len() - src.len();
        while !src.is_empty() {
            let Ok(payload) = counted(&mut src) else { break };
            if payload.is_empty() {
                let mut expected = Vec::new();
                footer.write(&mut expected)?;
                if src != &expected[1..] && !expected[1..].starts_with(src) {
                    return Err(invalid());
                }
                dirty = src != &expected[1..];
                break;
            }
            frames.push(Frame::parse(payload,&h,frames.last().map(|f|f.beat),&mut footer)?);
            complete=data.len()-src.len();
        }
        if frames.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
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
        let temp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = unique(&temp)?;
        let result = (|| {
            self.h.write(&mut file)?;
            if (self.h.flags & FLAG_KF_NEWCOMERS) != 0 {
                let mut pfx = Vec::new();
                encode_string_list(&self.prior_newcomers, &mut pfx);
                file.write_all(&pfx)?;
            }
            let mut footer = Footer::default();
            for f in &self.frames {
                let mut payload = f.prefix.clone();
                f.record.encode(&mut payload);
                let mut length = Vec::new();
                put_varint(&mut length, payload.len() as u64);
                file.write_all(&length)?;
                file.write_all(&payload)?;
                footer.mark_frame(f.record.is_keyframe());
            }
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
fn load(dir: &Path) -> io::Result<Vec<Chunk>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        if !e.file_type()?.is_file() {
            continue;
        }
        if e.file_name()
            .to_str()
            .and_then(|n| n.split_once('_'))
            .is_some_and(|(i, t)| i.parse::<u32>().is_ok() && u64::from_str_radix(t, 16).is_ok())
        {
            files.push(Chunk::load(e.path())?);
        }
    }
    files.sort_by_key(|c| c.h.index);
    validate(&files)?;
    Ok(files)
}
fn validate(files: &[Chunk]) -> io::Result<()> {
    if files.windows(2).any(|p| {
        p[0].h.index >= p[1].h.index
            || p[0].h.session != p[1].h.session
            || p[0].frames.last().unwrap().beat >= p[1].frames[0].beat
    }) {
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
    if path.is_dir() {
        let path = session(path, None)?;
        let mut files = load(&path)?;
        let origin = files.first().ok_or_else(invalid)?.h.session;
        let archive = assemble(&mut files, false)?;
        let mut size = 0;
        for e in fs::read_dir(path)? {
            let e = e?;
            if e.file_type()?.is_file() {
                size += e.metadata()?.len();
            }
        }
        Ok((archive, size, origin))
    } else {
        let bytes = fs::read(path)?;
        Ok((
            PinotArchive::decode(&bytes).map_err(|_| invalid())?,
            bytes.len() as u64,
            0,
        ))
    }
}

#[cfg(test)]
mod refresh_test;
