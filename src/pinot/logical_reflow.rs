//! Self-inverse line reflow codec (`BeatOp::LogicalReflow`, opcode `0x08`) for
//! non-destructive `ED 3` scrollback walks. Matching lines cost 0 B; moved
//! user-space word-wraps encode as 2 B `Join`/`Split` ops without re-sending words.

use super::logical::{LineRecord, StyleSpan};
use super::{get_varint, put_varint};
use crate::{Error, Result};
use std::collections::HashMap;

pub mod edit_tag {
    pub const SKIP: u8 = 0;
    pub const JOIN: u8 = 1;
    pub const SPLIT: u8 = 2;
    pub const SPLICE: u8 = 3;
}

/// One self-inverse edit over the `'\n'`-joined UTF-8 text of a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReflowEdit {
    Skip(u32),
    Join { indent: u8 },
    Split { indent: u8 },
    Splice { old_bytes: Vec<u8>, new_bytes: Vec<u8> },
}

/// One contiguous hunk rewriting `old_lines` lines at `start_line` into `new_lines`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalReflowOp {
    pub start_line: u64,
    pub old_lines: u32,
    pub new_lines: u32,
    pub edits: Vec<ReflowEdit>,
    pub old_tail_hard: bool,
    pub new_tail_hard: bool,
    pub old_spans: Vec<(u32, Vec<StyleSpan>)>,
    pub new_spans: Vec<(u32, Vec<StyleSpan>)>,
}

impl LogicalReflowOp {
    pub fn inverted(&self) -> Self {
        let edits = self.edits.iter().map(|e| match e {
            ReflowEdit::Skip(n) => ReflowEdit::Skip(*n),
            ReflowEdit::Join { indent } => ReflowEdit::Split { indent: *indent },
            ReflowEdit::Split { indent } => ReflowEdit::Join { indent: *indent },
            ReflowEdit::Splice { old_bytes, new_bytes } => ReflowEdit::Splice {
                old_bytes: new_bytes.clone(), new_bytes: old_bytes.clone(),
            },
        }).collect();
        Self {
            start_line: self.start_line, old_lines: self.new_lines, new_lines: self.old_lines,
            edits, old_tail_hard: self.new_tail_hard, new_tail_hard: self.old_tail_hard,
            old_spans: self.new_spans.clone(), new_spans: self.old_spans.clone(),
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.start_line);
        put_varint(out, u64::from(self.old_lines));
        put_varint(out, u64::from(self.new_lines));
        let flags = u8::from(self.old_tail_hard) | (u8::from(self.new_tail_hard) << 1)
            | (u8::from(!self.old_spans.is_empty()) << 2) | (u8::from(!self.new_spans.is_empty()) << 3);
        out.push(flags);
        put_varint(out, self.edits.len() as u64);
        for edit in &self.edits {
            match edit {
                ReflowEdit::Skip(n) => { out.push(edit_tag::SKIP); put_varint(out, u64::from(*n)); }
                ReflowEdit::Join { indent } => { out.push(edit_tag::JOIN); out.push(*indent); }
                ReflowEdit::Split { indent } => { out.push(edit_tag::SPLIT); out.push(*indent); }
                ReflowEdit::Splice { old_bytes, new_bytes } => {
                    out.push(edit_tag::SPLICE);
                    put_varint(out, old_bytes.len() as u64); out.extend_from_slice(old_bytes);
                    put_varint(out, new_bytes.len() as u64); out.extend_from_slice(new_bytes);
                }
            }
        }
        if !self.old_spans.is_empty() { encode_span_map(&self.old_spans, out); }
        if !self.new_spans.is_empty() { encode_span_map(&self.new_spans, out); }
    }

    pub fn decode(src: &[u8]) -> Result<(Self, usize)> {
        let mut off = 0usize;
        let (start_line, n) = get_varint(src).ok_or(Error::Corrupt)?; off += n;
        let (old_lines, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let (new_lines, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let flags = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
        let (ecnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let ecnt = usize::try_from(ecnt).map_err(|_| Error::Corrupt)?;
        let mut edits = Vec::with_capacity(ecnt.min(1024));
        for _ in 0..ecnt {
            let tag = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
            match tag {
                edit_tag::SKIP => {
                    let (len, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                    edits.push(ReflowEdit::Skip(u32::try_from(len).map_err(|_| Error::Corrupt)?));
                }
                edit_tag::JOIN => { edits.push(ReflowEdit::Join { indent: *src.get(off).ok_or(Error::Corrupt)? }); off += 1; }
                edit_tag::SPLIT => { edits.push(ReflowEdit::Split { indent: *src.get(off).ok_or(Error::Corrupt)? }); off += 1; }
                edit_tag::SPLICE => {
                    let (ol, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                    let ol = usize::try_from(ol).map_err(|_| Error::Corrupt)?;
                    let old_bytes = src.get(off..off + ol).ok_or(Error::Corrupt)?.to_vec(); off += ol;
                    let (nl, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += m;
                    let nl = usize::try_from(nl).map_err(|_| Error::Corrupt)?;
                    let new_bytes = src.get(off..off + nl).ok_or(Error::Corrupt)?.to_vec(); off += nl;
                    edits.push(ReflowEdit::Splice { old_bytes, new_bytes });
                }
                _ => return Err(Error::Corrupt),
            }
        }
        let old_spans = if (flags & 4) != 0 { let (m, u) = decode_span_map(&src[off..])?; off += u; m } else { Vec::new() };
        let new_spans = if (flags & 8) != 0 { let (m, u) = decode_span_map(&src[off..])?; off += u; m } else { Vec::new() };
        Ok((Self {
            start_line,
            old_lines: u32::try_from(old_lines).map_err(|_| Error::Corrupt)?,
            new_lines: u32::try_from(new_lines).map_err(|_| Error::Corrupt)?,
            edits, old_tail_hard: (flags & 1) != 0, new_tail_hard: (flags & 2) != 0,
            old_spans, new_spans,
        }, off))
    }

    pub fn apply(&self, old: &[LineRecord], reverse: bool) -> Result<Vec<LineRecord>> {
        let expect = if reverse { self.new_lines } else { self.old_lines } as usize;
        if old.len() != expect { return Err(Error::Corrupt); }
        if expect == 0 && self.edits.is_empty() { return Ok(Vec::new()); }
        let mut flat = Vec::new();
        for (i, line) in old.iter().enumerate() {
            if i > 0 { flat.push(b'\n'); }
            flat.extend_from_slice(line.text.as_bytes());
        }
        let mut pos = 0usize;
        let mut out_bytes = Vec::with_capacity(flat.len());
        for edit in &self.edits {
            match (edit, reverse) {
                (ReflowEdit::Skip(n), _) => {
                    let end = pos.checked_add(*n as usize).ok_or(Error::Corrupt)?;
                    out_bytes.extend_from_slice(flat.get(pos..end).ok_or(Error::Corrupt)?);
                    pos = end;
                }
                (ReflowEdit::Join { indent }, false) | (ReflowEdit::Split { indent }, true) => {
                    let need = 1usize + usize::from(*indent);
                    let seg = flat.get(pos..pos + need).ok_or(Error::Corrupt)?;
                    if seg[0] != b'\n' || seg[1..].iter().any(|&b| b != b' ') { return Err(Error::Corrupt); }
                    out_bytes.push(b' ');
                    pos += need;
                }
                (ReflowEdit::Split { indent }, false) | (ReflowEdit::Join { indent }, true) => {
                    if flat.get(pos).copied() != Some(b' ') { return Err(Error::Corrupt); }
                    out_bytes.push(b'\n');
                    out_bytes.extend(std::iter::repeat_n(b' ', usize::from(*indent)));
                    pos += 1;
                }
                (ReflowEdit::Splice { old_bytes, new_bytes }, rev) => {
                    let (want, put) = if rev { (new_bytes, old_bytes) } else { (old_bytes, new_bytes) };
                    if flat.get(pos..pos + want.len()) != Some(want.as_slice()) { return Err(Error::Corrupt); }
                    out_bytes.extend_from_slice(put);
                    pos += want.len();
                }
            }
        }
        if pos != flat.len() { return Err(Error::Corrupt); }
        let target_count = if reverse { self.old_lines } else { self.new_lines } as usize;
        if target_count == 0 {
            return if out_bytes.is_empty() { Ok(Vec::new()) } else { Err(Error::Corrupt) };
        }
        let text = std::str::from_utf8(&out_bytes).map_err(|_| Error::Corrupt)?;
        let parts: Vec<&str> = text.split('\n').collect();
        if parts.len() != target_count { return Err(Error::Corrupt); }
        let tail_hard = if reverse { self.old_tail_hard } else { self.new_tail_hard };
        let span_list = if reverse { &self.old_spans } else { &self.new_spans };
        let mut lines: Vec<LineRecord> = parts.into_iter().enumerate()
            .map(|(i, s)| LineRecord::plain(s, i + 1 < target_count || tail_hard))
            .collect();
        for (idx, spans) in span_list {
            if let Some(l) = lines.get_mut(*idx as usize) { l.spans = spans.clone(); }
        }
        Ok(lines)
    }
}

fn encode_span_map(items: &[(u32, Vec<StyleSpan>)], out: &mut Vec<u8>) {
    put_varint(out, items.len() as u64);
    for (idx, spans) in items {
        put_varint(out, u64::from(*idx));
        LineRecord::encode_spans(spans, out);
    }
}

type SpanMap = Vec<(u32, Vec<StyleSpan>)>;

fn decode_span_map(src: &[u8]) -> Result<(SpanMap, usize)> {
    let (cnt, mut off) = get_varint(src).ok_or(Error::Corrupt)?;
    let cnt = usize::try_from(cnt).map_err(|_| Error::Corrupt)?;
    let mut out = Vec::with_capacity(cnt.min(1024));
    for _ in 0..cnt {
        let (idx, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let (spans, m) = LineRecord::decode_spans(&src[off..])?; off += m;
        out.push((u32::try_from(idx).map_err(|_| Error::Corrupt)?, spans));
    }
    Ok((out, off))
}

#[inline]
fn lines_equal(a: &LineRecord, b: &LineRecord) -> bool {
    a.text == b.text && a.spans == b.spans && a.hard_newline == b.hard_newline
}

fn count_spaces(slice: &[u8]) -> usize {
    slice.iter().take_while(|&&b| b == b' ').count().min(255)
}

fn push_skip(edits: &mut Vec<ReflowEdit>, n: u32) {
    if n == 0 { return; }
    if let Some(ReflowEdit::Skip(prev)) = edits.last_mut() { *prev = prev.saturating_add(n); }
    else { edits.push(ReflowEdit::Skip(n)); }
}

fn push_splice(edits: &mut Vec<ReflowEdit>, old_b: &[u8], new_b: &[u8]) {
    if old_b.is_empty() && new_b.is_empty() { return; }
    if let Some(ReflowEdit::Splice { old_bytes, new_bytes }) = edits.last_mut() {
        old_bytes.extend_from_slice(old_b);
        new_bytes.extend_from_slice(new_b);
    } else {
        edits.push(ReflowEdit::Splice { old_bytes: old_b.to_vec(), new_bytes: new_b.to_vec() });
    }
}

fn diff_bytes(a: &[u8], b: &[u8]) -> Vec<ReflowEdit> {
    let mut edits = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() || j < b.len() {
        let mut run = 0u32;
        while i < a.len() && j < b.len() && a[i] == b[j] { i += 1; j += 1; run += 1; }
        push_skip(&mut edits, run);
        if i == a.len() && j == b.len() { break; }
        if a.get(i) == Some(&b'\n') && b.get(j) == Some(&b' ') {
            let ind = count_spaces(&a[i + 1..]);
            if i + 1 + ind < a.len() && a.get(i + 1 + ind) == b.get(j + 1) {
                edits.push(ReflowEdit::Join { indent: ind as u8 });
                i += 1 + ind; j += 1; continue;
            }
        }
        if a.get(i) == Some(&b' ') && b.get(j) == Some(&b'\n') {
            let ind = count_spaces(&b[j + 1..]);
            if j + 1 + ind < b.len() && b.get(j + 1 + ind) == a.get(i + 1) {
                edits.push(ReflowEdit::Split { indent: ind as u8 });
                i += 1; j += 1 + ind; continue;
            }
        }
        let mut found = None;
        'search: for d in 1..=256usize {
            for ai in 0..=d {
                let bj = d - ai;
                if i + ai + 4 <= a.len() && j + bj + 4 <= b.len()
                    && a[i + ai..i + ai + 4] == b[j + bj..j + bj + 4]
                { found = Some((ai, bj)); break 'search; }
            }
        }
        let (ai, bj) = found.unwrap_or(((a.len() - i).min(1), (b.len() - j).min(1)));
        push_splice(&mut edits, &a[i..i + ai], &b[j..j + bj]);
        i += ai; j += bj;
    }
    edits
}

fn flatten(lines: &[LineRecord]) -> (Vec<u8>, Vec<(u32, Vec<StyleSpan>)>) {
    let mut flat = Vec::new();
    let mut spans = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 { flat.push(b'\n'); }
        flat.extend_from_slice(l.text.as_bytes());
        if !l.spans.is_empty() { spans.push((i as u32, l.spans.clone())); }
    }
    (flat, spans)
}

fn build_hunk(start_line: u64, old: &[LineRecord], new: &[LineRecord]) -> LogicalReflowOp {
    let (flat_a, old_spans) = flatten(old);
    let (flat_b, new_spans) = flatten(new);
    let edits = if old.is_empty() && new.is_empty() { Vec::new() } else { diff_bytes(&flat_a, &flat_b) };
    LogicalReflowOp {
        start_line, old_lines: old.len() as u32, new_lines: new.len() as u32, edits,
        old_tail_hard: old.last().is_none_or(|l| l.hard_newline),
        new_tail_hard: new.last().is_none_or(|l| l.hard_newline),
        old_spans, new_spans,
    }
}

/// Diff `old` against `new`, returning `(reflow_hunks, trailing_appends)`.
/// Unchanged lines (leading, interior anchors, trailing) cost `0 B`.
pub fn diff_lines(old: &[LineRecord], new: &[LineRecord]) -> (Vec<LogicalReflowOp>, Vec<LineRecord>) {
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && lines_equal(&old[prefix], &new[prefix]) { prefix += 1; }
    if prefix == old.len() { return (Vec::new(), new[prefix..].to_vec()); }
    let mut suffix = 0usize;
    while suffix < old.len() - prefix && suffix < new.len() - prefix
        && lines_equal(&old[old.len() - 1 - suffix], &new[new.len() - 1 - suffix]) { suffix += 1; }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut new_pos: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, l) in new_mid.iter().enumerate() {
        if !l.text.is_empty() { new_pos.entry(l.text.as_str()).or_default().push(j); }
    }
    let mut hunks = Vec::new();
    let (mut oi, mut nj) = (0usize, 0usize);
    let mut cur_line = prefix as u64;
    while oi < old_mid.len() && nj < new_mid.len() {
        if lines_equal(&old_mid[oi], &new_mid[nj]) { oi += 1; nj += 1; cur_line += 1; continue; }
        let mut sync = None;
        'find: for k in 0..old_mid.len().saturating_sub(oi).min(64) {
            let line = &old_mid[oi + k];
            if line.text.is_empty() { continue; }
            if let Some(cands) = new_pos.get(line.text.as_str()) {
                for &cj in cands {
                    if cj >= nj && cj - nj <= 64 && lines_equal(line, &new_mid[cj]) {
                        sync = Some((oi + k, cj)); break 'find;
                    }
                }
            }
        }
        let (end_o, end_n) = sync.unwrap_or((old_mid.len(), new_mid.len()));
        hunks.push(build_hunk(cur_line, &old_mid[oi..end_o], &new_mid[nj..end_n]));
        cur_line += (end_n - nj) as u64;
        oi = end_o; nj = end_n;
    }
    if oi < old_mid.len() || nj < new_mid.len() {
        hunks.push(build_hunk(cur_line, &old_mid[oi..], &new_mid[nj..]));
    }
    (hunks, Vec::new())
}
