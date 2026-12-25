//! Append-only `LOGICAL_ARENA` with sparse 64-line offset directory,
//! `OSC8_TABLE`, and exact wire-cost splice selection.

use super::logical::{LineRecord, Osc8Table, LINE_HEAD_LEN_ESC, SPARSE_STRIDE};
use super::{get_varint, put_varint};
use crate::{Error, Result};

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

    pub fn extend_tail(&mut self, utf8: &str, spans: &[super::logical::StyleSpan], hard_newline: bool) {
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
    /// sparse 64-line offset directory, and pure compact lines (`1 B`/line <= 30 B).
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
pub(super) fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Longest UTF-8 char-boundary common prefix/suffix splice when cheaper than
/// `LOGICAL_PATCH` in exact PNK2 + PNUN wire bytes.
/// Returns `None` whenever either line holds a concealed canonical tail so
/// `LOGICAL_PATCH` preserves the concealed tail in `PNUN` for exact rewind.
pub(crate) fn compact_splice<'a>(
    line_id: u64,
    next_undo_off: u64,
    orig: &'a LineRecord,
    curr: &'a LineRecord,
) -> Option<(usize, &'a str, &'a str)> {
    if orig.is_concealed() || curr.is_concealed() {
        return None;
    }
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
