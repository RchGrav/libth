//! Locate closed chunks by the final index or by scanning complete records.
use super::chunk::{LeadIn, LEAD_IN};
use super::file::{Src, HEADER, FILE_MAGIC};
use crate::{Error, Result};

const INDEX_MAGIC: &[u8; 4] = b"THIX";
const INDEX_ENTRY: usize = 8 + 8 + 2;
/// After the entries: the end time, the count, the magic again.
const INDEX_END: usize = 8 + 4 + 4;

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
    if len >= HEADER + 4 {
        let mut magic = [0; 4];
        src.read_at(HEADER, &mut magic)?;
        check_chunk(&magic)?;
    }
    let origin_ns = u64::from_le_bytes(head[8..].try_into().expect("8 bytes"));
    if let Some((entries, end, end_ns)) = read_index(src, len) {
        return Ok(Scan { origin_ns, entries, end, end_ns: Some(end_ns) });
    }
    let (mut entries, mut pos) = (Vec::new(), HEADER);
    let mut lead = [0u8; LEAD_IN];
    while pos + LEAD_IN as u64 <= len {
        src.read_at(pos, &mut lead)?;
        check_chunk(&lead)?;
        if &lead[..4] != super::chunk::MAGIC_V6 { break; }
        let l = LeadIn::parse(&lead)?;
        if pos + l.len() as u64 > len || entries.last().is_some_and(|e: &Entry| e.start_ns >= l.start_ns) {
            break;
        }
        entries.push(Entry { start_ns: l.start_ns, offset: pos, map: l.map });
        pos += l.len() as u64;
    }
    Ok(Scan { origin_ns, entries, end: pos, end_ns: None })
}

/// Scan only newly appended `THK6` chunks starting at `from`.
/// Returns `None` if a `THIX` footer or non-monotonic chunk is encountered,
/// signaling the caller to fall back to a full scan.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn scan_appended(
    src: &mut Src,
    from: u64,
    last_start_ns: Option<u64>,
) -> Option<(Vec<Entry>, u64)> {
    let len = src.len().ok()?;
    if len < from {
        return None;
    }
    let mut entries = Vec::new();
    let mut pos = from;
    let mut prev = last_start_ns;
    let mut lead = [0u8; LEAD_IN];
    while pos + LEAD_IN as u64 <= len {
        src.read_at(pos, &mut lead).ok()?;
        if &lead[..4] == INDEX_MAGIC {
            return None;
        }
        if &lead[..4] != super::chunk::MAGIC_V6 {
            break;
        }
        let l = LeadIn::parse(&lead).ok()?;
        if pos.checked_add(l.len() as u64)? > len || prev.is_some_and(|p| p >= l.start_ns) {
            return None;
        }
        entries.push(Entry { start_ns: l.start_ns, offset: pos, map: l.map });
        prev = Some(l.start_ns);
        pos += l.len() as u64;
    }
    Some((entries, pos))
}

pub(crate) fn check_chunk(bytes: &[u8]) -> Result<()> {
    if bytes.len() >= 4 && bytes.starts_with(b"THK") && !bytes.starts_with(super::chunk::MAGIC_V6) {
        return Err(Error::Unsupported);
    }
    Ok(())
}

/// Check indexed chunks too before dropping the old footer for append.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn scan_for_append(src: &mut Src) -> Result<Scan> {
    let found = scan(src)?;
    if found.end_ns.is_some() {
        let mut pos = HEADER;
        for entry in &found.entries {
            if entry.offset != pos { return Err(Error::Corrupt); }
            let mut lead = [0; LEAD_IN];
            src.read_at(entry.offset, &mut lead)?;
            let parsed = LeadIn::parse(&lead)?;
            if parsed.start_ns != entry.start_ns || parsed.map != entry.map { return Err(Error::Corrupt); }
            pos = pos.checked_add(parsed.len() as u64).ok_or(Error::Corrupt)?;
        }
        if pos != found.end { return Err(Error::Corrupt); }
    }
    Ok(found)
}
