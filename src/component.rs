//! §11 and §12.3: a component is one piece of content (a full capture, the
//! journals of a group of seconds, text, a slab of metadata), cut into
//! pages, each compressed on its own.
//!
//! Why pages: a reader takes one page without the rest, and a damaged page
//! costs that page. Pages are 64 KiB, except a journal group's, which are
//! 4 MiB: journals are read a group at a time, and seconds of journals
//! compressed together take a fraction of the bytes they take apart.

use std::collections::HashMap;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use crate::zstd_native::{compress, decompress};
#[cfg(target_arch = "wasm32")]
use crate::zstd_web::decompress;

use crate::crc::crc32c;
use crate::io::Storage;
use crate::record::{read_record, FILE_HEADER_LEN, KIND_COMPONENT, KIND_PAGE};
#[cfg(not(target_arch = "wasm32"))]
use crate::record::RecordWriter;
use crate::wire::Reader;
#[cfg(not(target_arch = "wasm32"))]
use crate::wire::{put_u16, put_u32, put_u64};
use crate::{Error, Result};

pub const STATE_ANCHOR: u16 = 1;
/// Kind 2 is retired: version 2 stored a patch for each beat.
pub const BEAT_GROUP: u16 = 3;
pub const TEXT_BYTES: u16 = 4;
pub const THEME: u16 = 5;
pub const SIDECAR_SLAB: u16 = 6;

pub const PAGE_SIZE: usize = 65_536;
/// §11.1: the page size of a `BEAT_GROUP` component.
pub const GROUP_PAGE_SIZE: usize = 4 << 20;
pub const CODEC_STORED: u16 = 0;
pub const CODEC_ZSTD: u16 = 1;
/// §11.2 and §16.5: no frame may ask for a window above 8 MiB.
pub const WINDOW_LOG_MAX: u32 = 23;

#[cfg(not(target_arch = "wasm32"))]
pub fn page_payload(index: u32, codec: u16, uncompressed: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + data.len());
    put_u32(&mut out, index);
    put_u16(&mut out, codec);
    put_u16(&mut out, 0);
    put_u32(&mut out, uncompressed.len() as u32);
    put_u32(&mut out, crc32c(uncompressed));
    out.extend_from_slice(data);
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub fn component_payload(kind: u16, length: u64, left: u64, right: u64, pages: &[u64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + 8 * pages.len());
    put_u16(&mut out, kind);
    put_u16(&mut out, 0);
    put_u64(&mut out, length);
    put_u64(&mut out, left);
    put_u64(&mut out, right);
    put_u32(&mut out, pages.len() as u32);
    pages.iter().for_each(|p| put_u64(&mut out, *p));
    out
}

/// Writes `payload` as pages and a component record; returns the
/// component's offset, which is how everything else names it. `level` is the
/// zstd level, 1 to 22.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_component(io: &mut dyn Storage, records: &mut RecordWriter, kind: u16, payload: &[u8], level: i32) -> Result<u64> {
    let one_page = kind == THEME || kind == SIDECAR_SLAB;
    if !known_kind(kind) || (one_page && payload.len() > PAGE_SIZE) {
        return Err(Error::InvalidArg);
    }
    let mut pages = Vec::new();
    for (index, page) in payload.chunks(page_size(kind)).enumerate() {
        let body = match compress(page, level)? {
            Some(frame) => page_payload(index as u32, CODEC_ZSTD, page, &frame),
            None => page_payload(index as u32, CODEC_STORED, page, page),
        };
        pages.push(records.append(io, KIND_PAGE, &body)?);
    }
    records.append(io, KIND_COMPONENT, &component_payload(kind, payload.len() as u64, 0, 0, &pages))
}

fn known_kind(kind: u16) -> bool {
    matches!(kind, STATE_ANCHOR | BEAT_GROUP | TEXT_BYTES | THEME | SIDECAR_SLAB)
}

/// §11.1: the most uncompressed bytes a page of `kind` holds.
pub fn page_size(kind: u16) -> usize {
    if kind == BEAT_GROUP { GROUP_PAGE_SIZE } else { PAGE_SIZE }
}

/// One page of a component (§11.1), checked.
fn decode_page(io: &dyn Storage, at: u64, named_by: u64, index: u32) -> Result<Vec<u8>> {
    let (page_header, page) = read_record(io, at, named_by)?;
    let mut p = Reader::new(&page);
    let (page_index, codec, reserved, size, crc) = (p.u32()?, p.u16()?, p.u16()?, p.u32()? as usize, p.u32()?);
    let data = p.bytes(p.remaining())?;
    if page_header.kind != KIND_PAGE || page_index != index || reserved != 0 || !(1..=PAGE_SIZE).contains(&size) {
        return Err(Error::Corrupt);
    }
    let bytes = match codec {
        CODEC_STORED if data.len() == size => data.to_vec(),
        CODEC_ZSTD => decompress(data, size)?,
        _ => return Err(Error::Corrupt),
    };
    if crc32c(&bytes) != crc {
        return Err(Error::Corrupt);
    }
    Ok(bytes)
}

/// Reads components, keeping the captures and journal groups it has
/// decoded: seeking near a checkpoint reads its capture again and again, and
/// playing a group of seconds reads its journals beat by beat.
#[derive(Default)]
pub struct ComponentReader {
    logical: HashMap<u64, Vec<crate::text::Entry>>,
    anchors: HashMap<u64, Arc<Vec<u8>>>,
    groups: HashMap<u64, Arc<Vec<u8>>>,
    /// Slabs and pages of text decoded lately. Why: a screen of lines reads
    /// the same few slabs and pages again and again while it scrolls.
    recent: HashMap<Recent, Arc<Vec<u8>>>,
    text_indexes: HashMap<u64, Arc<TextIndex>>,
}

#[derive(Hash, PartialEq, Eq)]
enum Recent {
    Slab(u64),
    TextPage { component: u64, index: u32 },
}

struct TextIndex {
    end: u64,
    length: u64,
    pages: Vec<u64>,
}

/// How many slabs and text pages are kept decoded: a few screens' worth.
const RECENT_MAX: usize = 512;
/// How many full captures are kept decoded at once so long playback stays bounded.
const ANCHORS_MAX: usize = 16;
/// How many journal groups are kept decoded: up to 4 MiB each, and playback
/// moves between neighbors.
const GROUPS_MAX: usize = 4;

impl ComponentReader {
    pub(crate) fn entry(&mut self, io: &dyn Storage, reference: u64, bound: u64) -> Result<crate::text::Entry> {
        let at = reference >> 16;
        if !(FILE_HEADER_LEN..bound).contains(&at) { return Err(Error::Corrupt); }
        if !self.logical.contains_key(&at) {
            let bytes = self.read(io, at, bound, SIDECAR_SLAB)?;
            let entries = crate::logical::decode(&bytes, at)?;
            if self.logical.len() >= 32 { self.logical.clear(); }
            self.logical.insert(at, entries);
        }
        self.logical[&at].get((reference & 0xffff) as usize).cloned().ok_or(Error::Corrupt)
    }

    /// The component at `offset`, which must be of kind `want`. `end` is
    /// where trusted bytes stop: the committed end, or the offset of the
    /// record that named this component.
    pub fn read(&mut self, io: &dyn Storage, offset: u64, end: u64, want: u16) -> Result<Arc<Vec<u8>>> {
        if !(FILE_HEADER_LEN..end).contains(&offset) {
            return Err(Error::Corrupt);
        }
        if want == STATE_ANCHOR {
            if let Some(known) = self.anchors.get(&offset) {
                return Ok(known.clone());
            }
        }
        if want == BEAT_GROUP {
            if let Some(known) = self.groups.get(&offset) {
                return Ok(known.clone());
            }
        }
        if want == SIDECAR_SLAB {
            if let Some(known) = self.recent.get(&Recent::Slab(offset)) {
                return Ok(known.clone());
            }
        }
        let (header, payload) = read_record(io, offset, end)?;
        let mut r = Reader::new(&payload);
        let (kind, flags, length, left, right, page_count) = (r.u16()?, r.u16()?, r.u64()?, r.u64()?, r.u64()?, r.u32()?);
        let one_page = kind == THEME || kind == SIDECAR_SLAB;
        // §16.1: everything a record names lies before it.
        let behind = |o: u64| (FILE_HEADER_LEN..offset).contains(&o);
        // §11.2: every page is compressed on its own; no component names a
        // capture to be read with.
        if header.kind != KIND_COMPONENT || !known_kind(kind) || kind != want || flags != 0 || left != 0 || right != 0
            || r.remaining() != 8 * page_count as usize || (one_page && page_count != 1) {
            return Err(Error::Corrupt);
        }
        // Grown page by page: the length the record claims is not trusted
        // with an allocation until the pages have borne it out.
        let mut out = Vec::new();
        for index in 0..page_count {
            let at = r.u64()?;
            if !behind(at) {
                return Err(Error::Corrupt);
            }
            let (page_header, page) = read_record(io, at, offset)?;
            let mut p = Reader::new(&page);
            let (page_index, codec, reserved, size, crc) = (p.u32()?, p.u16()?, p.u16()?, p.u32()? as usize, p.u32()?);
            let data = p.bytes(p.remaining())?;
            if page_header.kind != KIND_PAGE || page_index != index || reserved != 0 || !(1..=page_size(kind)).contains(&size) {
                return Err(Error::Corrupt);
            }
            let bytes = match codec {
                CODEC_STORED if data.len() == size => data.to_vec(),
                CODEC_ZSTD => decompress(data, size)?,
                _ => return Err(Error::Corrupt),
            };
            if crc32c(&bytes) != crc {
                return Err(Error::Corrupt);
            }
            out.extend_from_slice(&bytes);
        }
        if out.len() as u64 != length {
            return Err(Error::Corrupt);
        }
        let out = Arc::new(out);
        if kind == STATE_ANCHOR {
            if self.anchors.len() >= ANCHORS_MAX {
                self.anchors.clear();
            }
            self.anchors.insert(offset, out.clone());
        }
        if kind == SIDECAR_SLAB {
            self.remember(Recent::Slab(offset), out.clone());
        }
        if kind == BEAT_GROUP {
            if self.groups.len() >= GROUPS_MAX {
                self.groups.clear();
            }
            self.groups.insert(offset, out.clone());
        }
        Ok(out)
    }

    fn remember(&mut self, key: Recent, bytes: Arc<Vec<u8>>) {
        if self.recent.len() >= RECENT_MAX {
            self.recent.clear();
        }
        self.recent.insert(key, bytes);
    }

    // Neighboring lines usually share a text component. Keep its page
    // offsets with the decoded pages, checking every caller's read bound.
    fn text_index(&mut self, io: &dyn Storage, offset: u64, end: u64) -> Result<Arc<TextIndex>> {
        if let Some(index) = self.text_indexes.get(&offset) {
            return if index.end <= end { Ok(index.clone()) } else { Err(Error::Corrupt) };
        }
        let (header, payload) = read_record(io, offset, end)?;
        let mut r = Reader::new(&payload);
        let (kind, flags, length, left, right, page_count) = (r.u16()?, r.u16()?, r.u64()?, r.u64()?, r.u64()?, r.u32()?);
        if header.kind != KIND_COMPONENT || kind != TEXT_BYTES || flags != 0 || left != 0 || right != 0 || r.remaining() != 8 * page_count as usize {
            return Err(Error::Corrupt);
        }
        if length.div_ceil(PAGE_SIZE as u64) != page_count as u64 {
            return Err(Error::Corrupt);
        }
        let index = Arc::new(TextIndex {
            end: offset + crate::record::RECORD_HEADER_LEN + header.payload_length,
            length,
            pages: (0..page_count).map(|_| r.u64()).collect::<Result<_>>()?,
        });
        if page_count <= 512 {
            if self.text_indexes.len() >= 8 {
                self.text_indexes.clear();
            }
            self.text_indexes.insert(offset, index.clone());
        }
        Ok(index)
    }

    /// Bytes `from..from + len` of a `TEXT_BYTES` component, decoding only
    /// the pages that hold them. Why: a line's text is a small part of a
    /// component that can be megabytes, and a reader shows a screenful.
    pub fn read_range(&mut self, io: &dyn Storage, offset: u64, end: u64, from: u64, len: u64) -> Result<Vec<u8>> {
        let text = self.text_index(io, offset, end)?;
        let stop = from.checked_add(len).ok_or(Error::Corrupt)?;
        if stop > text.length {
            return Err(Error::Corrupt);
        }
        let mut out = Vec::with_capacity(len as usize);
        let mut at = from;
        while at < stop {
            let index = (at / PAGE_SIZE as u64) as usize;
            let page_at = text.pages[index];
            if !(FILE_HEADER_LEN..offset).contains(&page_at) {
                return Err(Error::Corrupt);
            }
            let key = Recent::TextPage { component: offset, index: index as u32 };
            let page = match self.recent.get(&key) {
                Some(p) => p.clone(),
                None => {
                    let p = Arc::new(decode_page(io, page_at, offset, index as u32)?);
                    // Every page but the last is full: that is how a
                    // component is split (§11.1).
                    let want = if index + 1 < text.pages.len() { PAGE_SIZE as u64 } else { text.length - index as u64 * PAGE_SIZE as u64 };
                    if p.len() as u64 != want {
                        return Err(Error::Corrupt);
                    }
                    self.remember(key, p.clone());
                    p
                }
            };
            let lo = (at % PAGE_SIZE as u64) as usize;
            let hi = ((stop - index as u64 * PAGE_SIZE as u64) as usize).min(page.len());
            out.extend_from_slice(&page[lo..hi]);
            at = index as u64 * PAGE_SIZE as u64 + hi as u64;
        }
        Ok(out)
    }

    /// Lets go of the captures kept, when the reader has moved on.
    pub fn forget(&mut self) {
        self.logical.clear();
        self.anchors.clear();
        self.groups.clear();
        self.recent.clear();
        self.text_indexes.clear();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::io::MemStorage;

    #[test]
    fn cached_text_index_respects_each_reference_bound() {
        let mut io = MemStorage::default();
        crate::record::write_file_header(&mut io, &[0;16]).unwrap();
        let payload = vec![b'A'; PAGE_SIZE + 7];
        let at = write_component(&mut io, &mut RecordWriter::new(1), TEXT_BYTES, &payload, 1).unwrap();
        let end = io.size().unwrap();
        let mut reader = ComponentReader::default();
        let boundary = PAGE_SIZE as u64;
        assert_eq!(reader.read_range(&io,at,end,boundary-2,4).unwrap(), b"AAAA");
        assert_eq!(reader.read_range(&io,at,end-1,0,2), Err(Error::Corrupt));
        assert_eq!(reader.read_range(&io,at,end,boundary+6,2), Err(Error::Corrupt));
        reader.forget();
        assert!(reader.text_indexes.is_empty());
        assert_eq!(reader.read_range(&io,at,end,0,1).unwrap(), b"A");
    }
}
