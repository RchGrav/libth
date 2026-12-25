//! Stream 1 (`LOGICAL_ARENA`): non-XOR unwrapped UTF-8 lines with 1-byte
//! compact headers, 3–4 byte `StyleSpan`s, `OSC8_TABLE` hyperlink interning,
//! and a sparse 64-line `u32` byte-offset directory for `O(1)` lookup.

pub use super::logical_arena::LogicalArena;
pub(crate) use super::logical_arena::compact_splice;
pub(super) use super::logical_arena::varint_len;
pub use super::logical_span::StyleSpan;
use super::{get_varint, put_varint};
use crate::{Error, Result};
use std::collections::HashMap;

pub const LINE_HEAD_HARD_NL: u8 = 1 << 0;
pub const LINE_HEAD_HAS_SPANS: u8 = 1 << 1;
pub const LINE_HEAD_HAS_TAIL: u8 = 1 << 2;
pub const LINE_HEAD_LEN_ESC: u8 = 31;
pub const SPARSE_STRIDE: usize = 64;

/// Interned OSC 8 hyperlink URI table (`0` = no link, `1..=N` = URI index + 1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Osc8Table {
    uris: Vec<String>,
    index: HashMap<String, u32>,
}

impl Osc8Table {
    pub fn intern(&mut self, uri: &str) -> u32 {
        if uri.is_empty() {
            return 0;
        }
        if let Some(&id) = self.index.get(uri) {
            return id;
        }
        let id = (self.uris.len() as u32).saturating_add(1);
        let owned = uri.to_owned();
        self.index.insert(owned.clone(), id);
        self.uris.push(owned);
        id
    }

    pub fn resolve(&self, id: u32) -> &str {
        if id == 0 {
            return "";
        }
        self.uris
            .get((id - 1) as usize)
            .map_or("", String::as_str)
    }

    pub fn len(&self) -> usize {
        self.uris.len()
    }

    pub fn is_empty(&self) -> bool {
        self.uris.is_empty()
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.uris.len() as u64);
        for u in &self.uris {
            put_varint(out, u.len() as u64);
            out.extend_from_slice(u.as_bytes());
        }
    }

    pub fn decode(src: &[u8]) -> Result<(Self, usize)> {
        let (cnt, mut off) = get_varint(src).ok_or(Error::Corrupt)?;
        let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
        let mut table = Self::default();
        for _ in 0..cnt {
            let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let len = usize::try_from(len).map_err(|_| Error::Corrupt)?;
            if off + len > src.len() {
                return Err(Error::Corrupt);
            }
            let s = std::str::from_utf8(&src[off..off + len]).map_err(|_| Error::Corrupt)?;
            table.intern(s);
            off += len;
        }
        Ok((table, off))
    }
}

/// One unwrapped logical output line stored in `LOGICAL_ARENA`.
#[derive(Clone, Debug, Default)]
pub struct LineRecord {
    pub hard_newline: bool,
    pub truncated: bool,
    pub version: u32,
    pub prev_undo_off: u64,
    pub text: String,
    pub spans: Vec<StyleSpan>,
    /// Visible canonical prefix length when `canonical_tail` holds a concealed suffix.
    pub cut_len: u32,
    /// Concealed canonical UTF-8 suffix retained for zero-retransmission `0xF3` reveal.
    pub canonical_tail: String,
    /// `StyleSpan`s for `canonical_tail` with 0-based offsets relative to `canonical_tail`.
    pub canonical_tail_spans: Vec<StyleSpan>,
}

impl PartialEq for LineRecord {
    fn eq(&self, other: &Self) -> bool {
        self.hard_newline == other.hard_newline
            && self.truncated == other.truncated
            && self.version == other.version
            && self.prev_undo_off == other.prev_undo_off
            && self.text == other.text
            && self.spans == other.spans
    }
}

impl Eq for LineRecord {}

impl LineRecord {
    pub fn plain(text: impl Into<String>, hard_newline: bool) -> Self {
        Self { hard_newline, text: text.into(), ..Self::default() }
    }

    #[inline]
    pub fn is_concealed(&self) -> bool { !self.canonical_tail.is_empty() }

    pub fn canonical_text(&self) -> std::borrow::Cow<'_, str> {
        if !self.is_concealed() { return std::borrow::Cow::Borrowed(&self.text); }
        let prefix = self.text.get(..self.cut_len as usize).unwrap_or(&self.text);
        let mut s = String::with_capacity(prefix.len() + self.canonical_tail.len());
        s.push_str(prefix);
        s.push_str(&self.canonical_tail);
        std::borrow::Cow::Owned(s)
    }

    pub fn clear_canonical_tail(&mut self) {
        self.cut_len = 0;
        self.canonical_tail.clear();
        self.canonical_tail_spans.clear();
    }

    /// Append UTF-8 text and style, coalescing adjacent matching `StyleSpan`s.
    pub fn push_styled(&mut self, s: &str, style: StyleSpan) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len() as u32;
        self.text.push_str(s);
        let len = s.len() as u32;
        if style.is_default_style() {
            return;
        }
        if let Some(last) = self.spans.last_mut() {
            if last.offset + last.byte_len == start && last.same_style(&style) {
                last.byte_len = last.byte_len.saturating_add(len);
                return;
            }
        }
        self.spans.push(StyleSpan {
            offset: start,
            byte_len: len,
            ..style
        });
    }

    /// Append pre-shifted style spans starting at `base_offset`.
    pub fn append_spans(&mut self, spans: &[StyleSpan], base_offset: u32) {
        for &sp in spans {
            if sp.is_default_style() || sp.byte_len == 0 {
                continue;
            }
            let shifted = StyleSpan {
                offset: base_offset.saturating_add(sp.offset),
                ..sp
            };
            if let Some(last) = self.spans.last_mut() {
                if last.offset + last.byte_len == shifted.offset && last.same_style(&shifted) {
                    last.byte_len = last.byte_len.saturating_add(shifted.byte_len);
                    continue;
                }
            }
            self.spans.push(shifted);
        }
    }

    /// Compact wire encoding (1-byte header for plain lines <= 30 B; bit 2
    /// carries any concealed canonical suffix and its spans).
    pub fn encode_compact(&self, out: &mut Vec<u8>) {
        let len = self.text.len();
        let len_hi = len.min(usize::from(LINE_HEAD_LEN_ESC)) as u8;
        let mut head = len_hi << 3;
        if self.hard_newline {
            head |= LINE_HEAD_HARD_NL;
        }
        if !self.spans.is_empty() {
            head |= LINE_HEAD_HAS_SPANS;
        }
        if self.is_concealed() {
            head |= LINE_HEAD_HAS_TAIL;
        }
        out.push(head);
        if len >= usize::from(LINE_HEAD_LEN_ESC) {
            put_varint(out, (len - usize::from(LINE_HEAD_LEN_ESC)) as u64);
        }
        out.extend_from_slice(self.text.as_bytes());
        if !self.spans.is_empty() {
            put_varint(out, self.spans.len() as u64);
            let mut prev_end = 0u32;
            for sp in &self.spans {
                sp.encode_delta(prev_end, out);
                prev_end = sp.offset.saturating_add(sp.byte_len);
            }
        }
        if self.is_concealed() {
            put_varint(out, u64::from(self.cut_len));
            put_varint(out, self.canonical_tail.len() as u64);
            out.extend_from_slice(self.canonical_tail.as_bytes());
            if self.canonical_tail_spans.is_empty() {
                out.push(0);
            } else {
                out.push(1);
                Self::encode_spans(&self.canonical_tail_spans, out);
            }
        }
    }

    /// Decode one compact `LineRecord`, returning `(record, bytes_consumed)`.
    pub fn decode_compact(src: &[u8]) -> Result<(Self, usize)> {
        let head = *src.first().ok_or(Error::Corrupt)?;
        let mut off = 1usize;
        let hard_newline = (head & LINE_HEAD_HARD_NL) != 0;
        let has_spans = (head & LINE_HEAD_HAS_SPANS) != 0;
        let has_tail = (head & LINE_HEAD_HAS_TAIL) != 0;
        let len_hi = head >> 3;
        let byte_len = if len_hi == LINE_HEAD_LEN_ESC {
            let (extra, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            usize::from(LINE_HEAD_LEN_ESC)
                .checked_add(usize::try_from(extra).map_err(|_| Error::Corrupt)?)
                .ok_or(Error::Corrupt)?
        } else {
            usize::from(len_hi)
        };
        if off + byte_len > src.len() {
            return Err(Error::Corrupt);
        }
        let text = std::str::from_utf8(&src[off..off + byte_len])
            .map_err(|_| Error::Corrupt)?
            .to_owned();
        off += byte_len;
        let mut spans = Vec::new();
        if has_spans {
            let (cnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
            spans.reserve(cnt);
            let mut prev_end = 0u32;
            for _ in 0..cnt {
                let (sp, m) = StyleSpan::decode_delta(prev_end, &src[off..])?;
                off += m;
                prev_end = sp.offset.saturating_add(sp.byte_len);
                spans.push(sp);
            }
        }
        let (cut_len, canonical_tail, canonical_tail_spans) = if has_tail {
            let (cl, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let cut_len = u32::try_from(cl).map_err(|_| Error::Corrupt)?;
            let (tlen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
            off += n;
            let tlen = usize::try_from(tlen).map_err(|_| Error::Corrupt)?;
            if off + tlen > src.len() {
                return Err(Error::Corrupt);
            }
            let tail = std::str::from_utf8(&src[off..off + tlen])
                .map_err(|_| Error::Corrupt)?
                .to_owned();
            off += tlen;
            let has_tsp = *src.get(off).ok_or(Error::Corrupt)?;
            off += 1;
            let tsp = if has_tsp != 0 {
                let (sp, m) = Self::decode_spans(&src[off..])?;
                off += m;
                sp
            } else {
                Vec::new()
            };
            (cut_len, tail, tsp)
        } else {
            (0, String::new(), Vec::new())
        };
        Ok((
            Self {
                hard_newline,
                truncated: false,
                version: 0,
                prev_undo_off: 0,
                text,
                spans,
                cut_len,
                canonical_tail,
                canonical_tail_spans,
            },
            off,
        ))
    }

    /// Encode a list of spans standalone (used by `0x02 LOGICAL_EXTEND`).
    pub fn encode_spans(spans: &[StyleSpan], out: &mut Vec<u8>) {
        put_varint(out, spans.len() as u64);
        let mut prev_end = 0u32;
        for sp in spans {
            sp.encode_delta(prev_end, out);
            prev_end = sp.offset.saturating_add(sp.byte_len);
        }
    }

    pub fn decode_spans(src: &[u8]) -> Result<(Vec<StyleSpan>, usize)> {
        let (cnt, mut off) = get_varint(src).ok_or(Error::Corrupt)?;
        let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
        let mut spans = Vec::with_capacity(cnt);
        let mut prev_end = 0u32;
        for _ in 0..cnt {
            let (sp, m) = StyleSpan::decode_delta(prev_end, &src[off..])?;
            off += m;
            prev_end = sp.offset.saturating_add(sp.byte_len);
            spans.push(sp);
        }
        Ok((spans, off))
    }
}
