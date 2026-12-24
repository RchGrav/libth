//! Stream 1 (`LOGICAL_ARENA`): non-XOR unwrapped UTF-8 lines with 1-byte
//! compact headers, 3–4 byte `StyleSpan`s, `OSC8_TABLE` hyperlink interning,
//! and a sparse 64-line `u32` byte-offset directory for `O(1)` lookup.

pub use super::logical_span::StyleSpan;
use super::{get_varint, put_varint};
use crate::{Error, Result};
use std::collections::HashMap;

pub const LINE_HEAD_HARD_NL: u8 = 1 << 0;
pub const LINE_HEAD_HAS_SPANS: u8 = 1 << 1;
pub const LINE_HEAD_LEN_ESC: u8 = 63;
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

    /// Compact wire encoding (1-byte header for plain lines <= 62 B).
    pub fn encode_compact(&self, out: &mut Vec<u8>) {
        let len = self.text.len();
        let len_hi = len.min(usize::from(LINE_HEAD_LEN_ESC)) as u8;
        let mut head = len_hi << 2;
        if self.hard_newline {
            head |= LINE_HEAD_HARD_NL;
        }
        if !self.spans.is_empty() {
            head |= LINE_HEAD_HAS_SPANS;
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
    }

    /// Decode one compact `LineRecord`, returning `(record, bytes_consumed)`.
    pub fn decode_compact(src: &[u8]) -> Result<(Self, usize)> {
        let head = *src.first().ok_or(Error::Corrupt)?;
        let mut off = 1usize;
        let hard_newline = (head & LINE_HEAD_HARD_NL) != 0;
        let has_spans = (head & LINE_HEAD_HAS_SPANS) != 0;
        let len_hi = head >> 2;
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
        Ok((
            Self {
                hard_newline,
                truncated: false,
                version: 0,
                prev_undo_off: 0,
                text,
                spans,
                cut_len: 0,
                canonical_tail: String::new(),
                canonical_tail_spans: Vec::new(),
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

/// Append-only `LOGICAL_ARENA` with sparse 64-line offset directory and `OSC8_TABLE`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogicalArena {
    pub lines: Vec<LineRecord>,
    pub inherited_rows: u16,
    pub sparse_offsets: Vec<u32>,
    pub osc8: Osc8Table,
}

impl LogicalArena {
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn append(&mut self, line: LineRecord) -> u64 {
        let id = self.lines.len() as u64;
        self.lines.push(line);
        id
    }

    pub fn extend_tail(&mut self, utf8: &str, spans: &[StyleSpan], hard_newline: bool) {
        if let Some(tail) = self.lines.last_mut() {
            let base = tail.text.len() as u32;
            tail.text.push_str(utf8);
            tail.append_spans(spans, base);
            if hard_newline {
                tail.hard_newline = true;
            }
        }
    }

    /// Replace `line_id` in place and return the superseded `LineRecord`.
    pub fn patch(&mut self, line_id: u64, new_line: LineRecord) -> Option<LineRecord> {
        let slot = self.lines.get_mut(line_id as usize)?;
        Some(std::mem::replace(slot, new_line))
    }

    pub fn truncate_from(&mut self, new_count: u64) -> u64 {
        let old = self.lines.len() as u64;
        let start = (new_count as usize).min(self.lines.len());
        for line in &mut self.lines[start..] {
            line.truncated = true;
        }
        old
    }

    pub fn untruncate_range(&mut self, new_count: u64, old_count: u64) {
        let start = (new_count as usize).min(self.lines.len());
        let end = (old_count as usize).min(self.lines.len());
        for line in &mut self.lines[start..end] {
            line.truncated = false;
        }
    }

    pub fn scoped_count(&self) -> usize {
        let skip = usize::from(self.inherited_rows).min(self.lines.len());
        self.lines[skip..].iter().filter(|l| !l.truncated).count()
    }

    /// Serialize `inherited_rows`, `OSC8_TABLE`, sparse `meta_overrides`,
    /// sparse 64-line offset directory, and pure compact lines (`1 B`/line <= 62 B).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.inherited_rows.to_le_bytes());
        self.osc8.encode(&mut out);
        put_varint(&mut out, self.lines.len() as u64);
        let overrides: Vec<(usize, &LineRecord)> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.truncated || l.version > 0)
            .collect();
        put_varint(&mut out, overrides.len() as u64);
        for (id, l) in overrides {
            put_varint(&mut out, id as u64);
            out.push(u8::from(l.truncated));
            put_varint(&mut out, u64::from(l.version));
            if l.version > 0 {
                put_varint(&mut out, l.prev_undo_off);
            }
        }
        let mut sparse = Vec::with_capacity(self.lines.len().div_ceil(SPARSE_STRIDE));
        let mut body = Vec::new();
        for (idx, line) in self.lines.iter().enumerate() {
            if idx % SPARSE_STRIDE == 0 {
                sparse.push(body.len() as u32);
            }
            line.encode_compact(&mut body);
        }
        put_varint(&mut out, sparse.len() as u64);
        for off in &sparse {
            out.extend_from_slice(&off.to_le_bytes());
        }
        put_varint(&mut out, body.len() as u64);
        out.extend_from_slice(&body);
        out
    }

    pub fn decode(src: &[u8]) -> Result<Self> {
        if src.len() < 3 {
            return Err(Error::Corrupt);
        }
        let inherited_rows = u16::from_le_bytes([src[0], src[1]]);
        let (osc8, mut off) = Osc8Table::decode(&src[2..])?;
        off += 2;
        let (line_count, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let line_count = usize::try_from(line_count).map_err(|_| Error::Corrupt)?;
        let (ocnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let ocnt = usize::try_from(ocnt).map_err(|_| Error::Corrupt)?;
        let mut overrides = Vec::with_capacity(ocnt);
        for _ in 0..ocnt {
            let (id, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
            let tr = *src.get(off).ok_or(Error::Corrupt)? != 0; off += 1;
            let (ver, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
            let prev_u = if ver > 0 {
                let (u, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                u
            } else {
                0
            };
            overrides.push((id as usize, tr, ver as u32, prev_u));
        }
        let (scnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let scnt = usize::try_from(scnt).map_err(|_| Error::Corrupt)?;
        let mut sparse_offsets = Vec::with_capacity(scnt);
        for _ in 0..scnt {
            if off + 4 > src.len() { return Err(Error::Corrupt); }
            sparse_offsets.push(u32::from_le_bytes(src[off..off + 4].try_into().unwrap()));
            off += 4;
        }
        let (blen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let blen = usize::try_from(blen).map_err(|_| Error::Corrupt)?;
        if off + blen > src.len() {
            return Err(Error::Corrupt);
        }
        let body = &src[off..off + blen];
        let mut bpos = 0usize;
        let mut lines = Vec::with_capacity(line_count);
        for _ in 0..line_count {
            let (line, k) = LineRecord::decode_compact(&body[bpos..])?;
            bpos += k;
            lines.push(line);
        }
        for (id, tr, ver, prev_u) in overrides {
            if let Some(l) = lines.get_mut(id) {
                l.truncated = tr;
                l.version = ver;
                l.prev_undo_off = prev_u;
            }
        }
        Ok(Self { lines, inherited_rows, sparse_offsets, osc8 })
    }
}

#[inline]
fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Longest UTF-8 char-boundary common prefix/suffix splice when cheaper than
/// `LOGICAL_PATCH` in exact PNK2 + PNUN wire bytes.
pub(crate) fn compact_splice<'a>(
    line_id: u64,
    next_undo_off: u64,
    orig: &'a LineRecord,
    curr: &'a LineRecord,
) -> Option<(usize, &'a str, &'a str)> {
    let (ob, cb) = (orig.text.as_bytes(), curr.text.as_bytes());
    let min_len = ob.len().min(cb.len());
    let mut p = 0usize;
    while p < min_len && ob[p] == cb[p] { p += 1; }
    while p > 0 && (!orig.text.is_char_boundary(p) || !curr.text.is_char_boundary(p)) { p -= 1; }
    let mut s = 0usize;
    while s < (min_len - p) && ob[ob.len() - 1 - s] == cb[cb.len() - 1 - s] { s += 1; }
    while s > 0 && (!orig.text.is_char_boundary(ob.len() - s) || !curr.text.is_char_boundary(cb.len() - s)) { s -= 1; }
    let (old_mid, new_mid) = (&orig.text[p..ob.len() - s], &curr.text[p..cb.len() - s]);

    let id_v = varint_len(line_id);
    let uo_v = varint_len(next_undo_off);
    let p_v = varint_len(p as u64);
    let old_v = varint_len(old_mid.len() as u64);
    let new_v = varint_len(new_mid.len() as u64);
    let splice_undo = 1 + id_v + p_v + old_v + old_mid.len() + new_v;
    let splice_op = 1 + id_v + uo_v + p_v + old_v + old_mid.len() + new_v + new_mid.len();

    let spans_len = if orig.spans.is_empty() {
        0
    } else {
        let mut buf = Vec::new();
        LineRecord::encode_spans(&orig.spans, &mut buf);
        buf.len()
    };
    let compact_len = |tlen: usize| {
        1 + if tlen >= usize::from(LINE_HEAD_LEN_ESC) {
            varint_len((tlen - usize::from(LINE_HEAD_LEN_ESC)) as u64)
        } else {
            0
        } + tlen + spans_len
    };
    let patch_undo = 1 + id_v + varint_len(u64::from(orig.version)) + varint_len(orig.prev_undo_off) + compact_len(ob.len());
    let patch_op = 1 + id_v + uo_v + varint_len(u64::from(curr.version.saturating_add(1))) + compact_len(cb.len());

    (splice_undo + splice_op < patch_undo + patch_op).then_some((p, old_mid, new_mid))
}
