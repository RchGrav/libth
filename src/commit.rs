//! §14: how an archive commits, and how it is opened after a crash.
//!
//! Everything written is unreachable until a commit names it. A commit is a
//! record holding the roots of the four indexes, followed at once by a
//! 32-byte locator that says where the commit is. To open an archive is to
//! find the last locator that checks out; whatever lies after it was never
//! committed and is ignored. Seeks validate the records they use and can
//! fall back if a complete locator points to damaged data.

use crate::crc::crc32c;
use crate::io::Storage;
use crate::record::{read_record, RecordWriter, FILE_HEADER_LEN, KIND_COMMIT, RECORD_HEADER_LEN};
use crate::wire::{put_u64, Reader};
use crate::{Error, Result};

pub const LOCATOR_MAGIC: &[u8; 8] = b"THEND001";
pub const LOCATOR_LEN: u64 = 32;
pub const COMMIT_PAYLOAD_LEN: u64 = 56;
/// A commit record whole: its header and its payload.
pub const COMMIT_RECORD_LEN: u64 = RECORD_HEADER_LEN + COMMIT_PAYLOAD_LEN;
const SCAN_WINDOW: u64 = 64 * 1024;

/// §14.1. An offset of 0 means "none": an index with nothing in it yet.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Commit {
    pub previous_commit_offset: u64,
    pub catalog_root: u64,
    pub spatial_timeline_root: u64,
    pub logical_line_root: u64,
    pub text_timeline_root: u64,
    pub committed_through_ns: u64,
    pub last_observation_ordinal: u64,
}

impl Commit {
    fn fields(&self) -> [u64; 7] {
        [
            self.previous_commit_offset,
            self.catalog_root,
            self.spatial_timeline_root,
            self.logical_line_root,
            self.text_timeline_root,
            self.committed_through_ns,
            self.last_observation_ordinal,
        ]
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(COMMIT_PAYLOAD_LEN as usize);
        self.fields().iter().for_each(|f| put_u64(&mut out, *f));
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Commit> {
        let mut r = Reader::new(payload);
        let c = Commit {
            previous_commit_offset: r.u64()?,
            catalog_root: r.u64()?,
            spatial_timeline_root: r.u64()?,
            logical_line_root: r.u64()?,
            text_timeline_root: r.u64()?,
            committed_through_ns: r.u64()?,
            last_observation_ordinal: r.u64()?,
        };
        r.finish()?;
        Ok(c)
    }
}

fn locator(commit_offset: u64, committed_end: u64) -> [u8; LOCATOR_LEN as usize] {
    let mut l = [0u8; LOCATOR_LEN as usize];
    l[0..8].copy_from_slice(LOCATOR_MAGIC);
    l[8..16].copy_from_slice(&commit_offset.to_le_bytes());
    l[16..24].copy_from_slice(&committed_end.to_le_bytes());
    // The checksum is over the locator with its own field zero (§14.2).
    let crc = crc32c(&l);
    l[24..28].copy_from_slice(&crc.to_le_bytes());
    l
}

/// Appends the commit record and its locator; returns the commit's offset
/// and the committed end of the file.
pub fn write_commit(io: &mut dyn Storage, records: &mut RecordWriter, commit: &Commit) -> Result<(u64, u64)> {
    let commit_offset = records.append(io, KIND_COMMIT, &commit.encode())?;
    let locator_offset = commit_offset + COMMIT_RECORD_LEN;
    let committed_end = locator_offset + LOCATOR_LEN;
    if io.append(&locator(commit_offset, committed_end))? != locator_offset {
        return Err(Error::Io);
    }
    Ok((commit_offset, committed_end))
}

/// What opening an archive finds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Recovered {
    pub commit: Commit,
    pub commit_offset: u64,
    /// Bytes past this were never committed.
    pub committed_end: u64,
    /// The sequence number the next record takes.
    pub next_sequence: u64,
}

/// The four conditions of §14.3 for a locator found at `at`.
fn check_locator(io: &dyn Storage, at: u64) -> Option<Recovered> {
    let mut l = [0u8; LOCATOR_LEN as usize];
    io.read_at(at, &mut l).ok()?;
    let commit_offset = u64::from_le_bytes(l[8..16].try_into().unwrap());
    let committed_end = u64::from_le_bytes(l[16..24].try_into().unwrap());
    let stored_crc = u32::from_le_bytes(l[24..28].try_into().unwrap());
    let reserved = u32::from_le_bytes(l[28..32].try_into().unwrap());
    let mut zeroed = l;
    zeroed[24..28].fill(0);
    let sound = &l[0..8] == LOCATOR_MAGIC
        && reserved == 0
        && crc32c(&zeroed) == stored_crc
        && at.checked_add(LOCATOR_LEN) == Some(committed_end)
        && commit_offset >= FILE_HEADER_LEN
        && commit_offset.checked_add(COMMIT_RECORD_LEN) == Some(at);
    if !sound {
        return None;
    }
    let (header, payload) = read_record(io, commit_offset, at).ok()?;
    if header.kind != KIND_COMMIT || header.payload_length != COMMIT_PAYLOAD_LEN {
        return None;
    }
    let commit = Commit::decode(&payload).ok()?;
    // Every root lies before the commit that names it (§12.4).
    let roots = [commit.previous_commit_offset, commit.catalog_root, commit.spatial_timeline_root, commit.logical_line_root, commit.text_timeline_root];
    if roots.iter().any(|r| *r != 0 && (*r < FILE_HEADER_LEN || *r >= commit_offset)) {
        return None;
    }
    Some(Recovered { commit, commit_offset, committed_end, next_sequence: header.sequence + 1 })
}

/// §14.3. `Ok(None)` is an archive with a header and no commit yet: an empty
/// session. Looks at the last 32 bytes first, which is where the locator is
/// unless the writer died mid-write; only then does it search backward.
pub fn recover(io: &dyn Storage) -> Result<Option<Recovered>> {
    let size = io.size()?;
    match recover_up_to(io, size) {
        Err(Error::Io) => {
            let current = io.size()?;
            if current < size { recover_up_to(io, current) } else { Err(Error::Io) }
        }
        found => found,
    }
}

pub(crate) fn recover_earlier(io: &dyn Storage, offset: u64, previous: u64) -> Result<Option<Recovered>> {
    if let Some(found) = previous.checked_add(COMMIT_RECORD_LEN)
        .filter(|&locator| previous != 0 && locator <= offset.saturating_sub(LOCATOR_LEN))
        .and_then(|locator| check_locator(io, locator))
    {
        return Ok(Some(found));
    }
    recover_up_to(io, offset)
}

fn recover_up_to(io: &dyn Storage, size: u64) -> Result<Option<Recovered>> {
    if size < FILE_HEADER_LEN {
        return Err(Error::Corrupt);
    }
    if size >= FILE_HEADER_LEN + COMMIT_RECORD_LEN + LOCATOR_LEN {
        if let Some(found) = check_locator(io, size - LOCATOR_LEN) {
            return Ok(Some(found));
        }
    }
    // Backward in windows, each overlapping the next by the magic's length
    // less one so a magic across a window edge is not missed. The first
    // sound locator met is the highest in the file.
    let mut hi = size;
    while hi > FILE_HEADER_LEN {
        let lo = hi.saturating_sub(SCAN_WINDOW).max(FILE_HEADER_LEN);
        let reach = (hi + LOCATOR_MAGIC.len() as u64 - 1).min(size);
        let mut window = vec![0u8; (reach - lo) as usize];
        io.read_at(lo, &mut window)?;
        let starts = (0..window.len().saturating_sub(LOCATOR_MAGIC.len() - 1)).rev();
        for i in starts.filter(|i| &window[*i..*i + LOCATOR_MAGIC.len()] == LOCATOR_MAGIC) {
            if let Some(found) = check_locator(io, lo + i as u64).filter(|f| f.committed_end <= size) {
                return Ok(Some(found));
            }
        }
        hi = lo;
    }
    Ok(None)
}
