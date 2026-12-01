//! §11 and §12.3: a component is one piece of content (a full capture, a
//! beat's patch or journal, text, a slab of metadata), cut into pages of at
//! most 64 KiB, each compressed on its own.
//!
//! Why pages: a reader takes one page without the rest, and a damaged page
//! costs that page.
//!
//! Older patches and journals can use two captures as a compression prefix.
//! New ones compress independently so decoding a patch needs only its pages.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use zstd_safe::{CCtx, CParameter, DCtx, DParameter, ResetDirective};

use crate::crc::crc32c;
use crate::io::Storage;
use crate::record::{read_record, RecordWriter, FILE_HEADER_LEN, KIND_COMPONENT, KIND_PAGE};
use crate::wire::{put_u16, put_u32, put_u64, Reader};
use crate::{Error, Result};

pub const STATE_ANCHOR: u16 = 1;
pub const BEAT_PATCH: u16 = 2;
pub const BEAT_JOURNAL: u16 = 3;
pub const TEXT_BYTES: u16 = 4;
pub const THEME: u16 = 5;
pub const SIDECAR_SLAB: u16 = 6;

pub const PAGE_SIZE: usize = 65_536;
pub const CODEC_STORED: u16 = 0;
pub const CODEC_ZSTD: u16 = 1;
const INDEPENDENT_BEAT: u16 = 1;
/// §11.2: each capture gives at most this much to the reference.
pub const PREFIX_CLAMP: usize = 2 * 1024 * 1024;
/// §11.2 and §16.5: no frame may ask for a window above 8 MiB.
pub const WINDOW_LOG_MAX: u32 = 23;

/// The two captures a patch or journal is compressed against: where each is
/// in the file, and its bytes.
pub struct Anchors<'a> {
    pub left_offset: u64,
    pub left: &'a [u8],
    pub right_offset: u64,
    pub right: &'a [u8],
}

/// §11.2: the first 2 MiB of the left capture, then of the right.
fn prefix(left: &[u8], right: &[u8]) -> Vec<u8> {
    let (l, r) = (&left[..left.len().min(PREFIX_CLAMP)], &right[..right.len().min(PREFIX_CLAMP)]);
    [l, r].concat()
}

/// Which kinds are compressed against captures, and which may not be.
fn takes_anchors(kind: u16) -> bool {
    kind == BEAT_PATCH || kind == BEAT_JOURNAL
}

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

thread_local! {
    static TLS_CCTX: RefCell<CCtx<'static>> = RefCell::new(CCtx::create());
    static TLS_DCTX: RefCell<DCtx<'static>> = RefCell::new(DCtx::create());
}

/// One page as a zstd frame, or `None` when the frame would be no smaller:
/// §11.1 says such a page MUST be stored as it is.
fn compress(page: &[u8], prefix: &[u8], level: i32) -> Result<Option<Vec<u8>>> {
    if prefix.is_empty() {
        TLS_CCTX.with(|cell| compress_page(&mut cell.borrow_mut(), page, &[], level))
    } else {
        // The context borrows the prefix and must be dropped before it.
        compress_page(&mut CCtx::create(), page, prefix, level)
    }
}

fn compress_page<'a>(ctx: &mut CCtx<'a>, page: &[u8], prefix: &'a [u8], level: i32) -> Result<Option<Vec<u8>>> {
    let io = |_| Error::Io;
    ctx.reset(ResetDirective::SessionAndParameters).map_err(io)?;
    ctx.set_parameter(CParameter::CompressionLevel(level)).map_err(io)?;
    ctx.set_parameter(CParameter::ContentSizeFlag(true)).map_err(io)?;
    ctx.set_parameter(CParameter::ChecksumFlag(false)).map_err(io)?;
    if !prefix.is_empty() {
        let need = (prefix.len() + page.len()).next_power_of_two().trailing_zeros();
        ctx.set_parameter(CParameter::WindowLog(need.clamp(10, WINDOW_LOG_MAX))).map_err(io)?;
        ctx.ref_prefix(prefix).map_err(io)?;
    }
    let mut out = Vec::with_capacity(zstd_safe::compress_bound(page.len()));
    ctx.compress2(&mut out, page).map_err(io)?;
    Ok((out.len() < page.len()).then_some(out))
}

/// §16.5: one frame, a window of at most 8 MiB, and exactly `length` bytes.
fn decompress(frame: &[u8], prefix: &[u8], length: usize) -> Result<Vec<u8>> {
    if zstd_safe::find_frame_compressed_size(frame).map_err(|_| Error::Corrupt)? != frame.len() {
        return Err(Error::Corrupt);
    }
    if prefix.is_empty() {
        TLS_DCTX.with(|cell| decompress_page(&mut cell.borrow_mut(), frame, &[], length))
    } else {
        decompress_page(&mut DCtx::create(), frame, prefix, length)
    }
}

fn decompress_page<'a>(ctx: &mut DCtx<'a>, frame: &[u8], prefix: &'a [u8], length: usize) -> Result<Vec<u8>> {
    let bad = |_| Error::Corrupt;
    ctx.reset(ResetDirective::SessionAndParameters).map_err(bad)?;
    ctx.set_parameter(DParameter::WindowLogMax(WINDOW_LOG_MAX)).map_err(bad)?;
    if !prefix.is_empty() {
        ctx.ref_prefix(prefix).map_err(bad)?;
    }
    let mut out = Vec::with_capacity(length);
    if ctx.decompress(&mut out, frame).map_err(bad)? != length {
        return Err(Error::Corrupt);
    }
    Ok(out)
}

/// Writes `payload` as pages and a component record; returns the
/// component's offset, which is how everything else names it. `level` is the
/// zstd level, 1 to 22.
pub fn write_component(io: &mut dyn Storage, records: &mut RecordWriter, kind: u16, payload: &[u8], anchors: Option<&Anchors>, level: i32) -> Result<u64> {
    if anchors.is_some() != takes_anchors(kind) {
        return Err(Error::InvalidArg);
    }
    write_component_pages(io, records, kind, payload, anchors, level)
}

pub(crate) fn write_beat_component(io: &mut dyn Storage, records: &mut RecordWriter, kind: u16, payload: &[u8], level: i32) -> Result<u64> {
    if !takes_anchors(kind) {
        return Err(Error::InvalidArg);
    }
    write_component_pages(io, records, kind, payload, None, level)
}

fn write_component_pages(io: &mut dyn Storage, records: &mut RecordWriter, kind: u16, payload: &[u8], anchors: Option<&Anchors>, level: i32) -> Result<u64> {
    let one_page = kind == THEME || kind == SIDECAR_SLAB;
    if !(STATE_ANCHOR..=SIDECAR_SLAB).contains(&kind) || (one_page && payload.len() > PAGE_SIZE) {
        return Err(Error::InvalidArg);
    }
    let reference = anchors.map(|a| prefix(a.left, a.right)).unwrap_or_default();
    let mut pages = Vec::new();
    for (index, page) in payload.chunks(PAGE_SIZE).enumerate() {
        let body = match compress(page, &reference, level)? {
            Some(frame) => page_payload(index as u32, CODEC_ZSTD, page, &frame),
            None => page_payload(index as u32, CODEC_STORED, page, page),
        };
        pages.push(records.append(io, KIND_PAGE, &body)?);
    }
    let (left, right) = anchors.map(|a| (a.left_offset, a.right_offset)).unwrap_or((0, 0));
    let mut body = component_payload(kind, payload.len() as u64, left, right, &pages);
    if takes_anchors(kind) && anchors.is_none() {
        body[2..4].copy_from_slice(&INDEPENDENT_BEAT.to_le_bytes());
    }
    records.append(io, KIND_COMPONENT, &body)
}

/// One page of a component with no prefix (§11.1), checked.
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
        CODEC_ZSTD => decompress(data, &[], size)?,
        _ => return Err(Error::Corrupt),
    };
    if crc32c(&bytes) != crc {
        return Err(Error::Corrupt);
    }
    Ok(bytes)
}

/// Reads components, keeping the captures it has decoded: every patch and
/// journal of a second needs the same two.
#[derive(Default)]
pub struct ComponentReader {
    anchors: HashMap<u64, Arc<Vec<u8>>>,
    /// Slabs and pages of text decoded lately. Why: a screen of lines reads
    /// the same few slabs and pages again and again while it scrolls.
    recent: HashMap<u64, Arc<Vec<u8>>>,
}

/// How many slabs and text pages are kept decoded: a few screens' worth.
const RECENT_MAX: usize = 512;
/// How many full captures are kept decoded at once so long playback stays bounded.
const ANCHORS_MAX: usize = 16;

impl ComponentReader {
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
        if want == SIDECAR_SLAB {
            if let Some(known) = self.recent.get(&offset) {
                return Ok(known.clone());
            }
        }
        let (header, payload) = read_record(io, offset, end)?;
        let mut r = Reader::new(&payload);
        let (kind, flags, length, left, right, page_count) = (r.u16()?, r.u16()?, r.u64()?, r.u64()?, r.u64()?, r.u32()?);
        let one_page = kind == THEME || kind == SIDECAR_SLAB;
        // §16.1: everything a record names lies before it.
        let behind = |o: u64| (FILE_HEADER_LEN..offset).contains(&o);
        let anchors_ok = match (flags, takes_anchors(kind)) {
            (0, true) => behind(left) && behind(right),
            (0, false) | (INDEPENDENT_BEAT, true) => left == 0 && right == 0,
            _ => false,
        };
        let known = (STATE_ANCHOR..=SIDECAR_SLAB).contains(&kind);
        if header.kind != KIND_COMPONENT || !known || kind != want || !anchors_ok || r.remaining() != 8 * page_count as usize || (one_page && page_count != 1) {
            return Err(Error::Corrupt);
        }
        let reference = if left != 0 {
            let (l, r) = (self.read(io, left, offset, STATE_ANCHOR)?, self.read(io, right, offset, STATE_ANCHOR)?);
            prefix(&l, &r)
        } else {
            Vec::new()
        };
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
            if page_header.kind != KIND_PAGE || page_index != index || reserved != 0 || !(1..=PAGE_SIZE).contains(&size) {
                return Err(Error::Corrupt);
            }
            let bytes = match codec {
                CODEC_STORED if data.len() == size => data.to_vec(),
                CODEC_ZSTD => decompress(data, &reference, size)?,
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
            self.remember(offset, out.clone());
        }
        Ok(out)
    }

    fn remember(&mut self, key: u64, bytes: Arc<Vec<u8>>) {
        if self.recent.len() >= RECENT_MAX {
            self.recent.clear();
        }
        self.recent.insert(key, bytes);
    }

    /// Bytes `from..from + len` of a `TEXT_BYTES` component, decoding only
    /// the pages that hold them. Why: a line's text is a small part of a
    /// component that can be megabytes, and a reader shows a screenful.
    pub fn read_range(&mut self, io: &dyn Storage, offset: u64, end: u64, from: u64, len: u64) -> Result<Vec<u8>> {
        let (header, payload) = read_record(io, offset, end)?;
        let mut r = Reader::new(&payload);
        let (kind, flags, length, left, right, page_count) = (r.u16()?, r.u16()?, r.u64()?, r.u64()?, r.u64()?, r.u32()?);
        if header.kind != KIND_COMPONENT || kind != TEXT_BYTES || flags != 0 || left != 0 || right != 0 || r.remaining() != 8 * page_count as usize {
            return Err(Error::Corrupt);
        }
        let stop = from.checked_add(len).ok_or(Error::Corrupt)?;
        if stop > length || length.div_ceil(PAGE_SIZE as u64) != page_count as u64 {
            return Err(Error::Corrupt);
        }
        let pages: Vec<u64> = (0..page_count).map(|_| r.u64()).collect::<Result<_>>()?;
        let mut out = Vec::with_capacity(len as usize);
        let mut at = from;
        while at < stop {
            let index = (at / PAGE_SIZE as u64) as usize;
            let page_at = pages[index];
            if !(FILE_HEADER_LEN..offset).contains(&page_at) {
                return Err(Error::Corrupt);
            }
            let page = match self.recent.get(&page_at) {
                Some(p) => p.clone(),
                None => {
                    let p = Arc::new(decode_page(io, page_at, offset, index as u32)?);
                    // Every page but the last is full: that is how a
                    // component is split (§11.1).
                    let want = if index + 1 < pages.len() { PAGE_SIZE as u64 } else { length - index as u64 * PAGE_SIZE as u64 };
                    if p.len() as u64 != want {
                        return Err(Error::Corrupt);
                    }
                    self.remember(page_at, p.clone());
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
        self.anchors.clear();
        self.recent.clear();
    }
}
