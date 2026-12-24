//! Self-inverse 1D styled scrollback stream codec (`BeatOp::LogicalReflow`,
//! opcode `0x08`). Reuses the `0x80..=0xBF` short skip (`1..=64` B) and `0xF1`
//! `u16` extended skip (`3` B up to `65,535` B) opcodes so unchanged text and
//! its `StyleSpan`s carry forward at zero span overhead, while moved wraps,
//! repeated borders/padding, and text splices invert in a single byte pass.

pub(super) use super::logical_reflow_anchor::find_scrollback_anchor;
pub(super) use super::logical_reflow_diff::diff_lines;
use super::logical_reflow_cut::{
    invert_f2, invert_f3, invert_f5, CanonicalTailMeta, OP_CANONICAL_CUT,
    OP_CANONICAL_EXTEND, OP_INLINE_XOR,
};
use super::logical_reflow_cut_apply::CutCtx;
use super::logical::{LineRecord, StyleSpan};
use super::{get_varint, put_varint};
use crate::{Error, Result};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StyleKey {
    pub fg: u32,
    pub bg: u32,
    pub attrs: u16,
    pub ul_color: u32,
    pub link_id: u32,
}

impl StyleKey {
    #[inline]
    pub fn from_span(sp: &StyleSpan) -> Self {
        Self {
            fg: sp.fg,
            bg: sp.bg,
            attrs: sp.attrs,
            ul_color: sp.ul_color,
            link_id: sp.link_id,
        }
    }

    #[inline]
    pub fn is_default(self) -> bool {
        self.fg == 0 && self.bg == 0 && self.attrs == 0 && self.ul_color == 0 && self.link_id == 0
    }

    #[inline]
    pub fn to_span(self, offset: u32, byte_len: u32) -> StyleSpan {
        StyleSpan {
            offset,
            byte_len,
            fg: self.fg,
            bg: self.bg,
            attrs: self.attrs,
            ul_color: self.ul_color,
            link_id: self.link_id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FlatSpan {
    pub start: u32,
    pub end: u32,
    pub key: StyleKey,
}

pub(super) fn flatten_styled(lines: &[LineRecord]) -> (Vec<u8>, Vec<FlatSpan>) {
    let total_b: usize = lines.iter().map(|l| l.text.len()).sum::<usize>() + lines.len();
    let mut flat = Vec::with_capacity(total_b);
    let mut spans = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            flat.push(b'\n');
        }
        let base = flat.len() as u32;
        let line_len = line.text.len() as u32;
        flat.extend_from_slice(line.text.as_bytes());
        for sp in &line.spans {
            let key = StyleKey::from_span(sp);
            if key.is_default() || sp.byte_len == 0 || sp.offset >= line_len {
                continue;
            }
            let end = sp.offset.saturating_add(sp.byte_len).min(line_len);
            spans.push(FlatSpan {
                start: base + sp.offset,
                end: base + end,
                key,
            });
        }
    }
    (flat, spans)
}

#[inline]
fn push_flat_span(out: &mut Vec<FlatSpan>, start: u32, end: u32, key: StyleKey) {
    if start >= end || key.is_default() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.end == start && last.key == key {
            last.end = end;
            return;
        }
    }
    out.push(FlatSpan { start, end, key });
}

fn copy_spans_window(
    src: &[FlatSpan],
    cursor: &mut usize,
    in_start: u32,
    in_end: u32,
    out_start: u32,
    dst: &mut Vec<FlatSpan>,
) {
    while *cursor < src.len() && src[*cursor].end <= in_start {
        *cursor += 1;
    }
    let mut k = *cursor;
    while k < src.len() && src[k].start < in_end {
        let s = src[k].start.max(in_start);
        let e = src[k].end.min(in_end);
        if e > s {
            push_flat_span(dst, out_start + (s - in_start), out_start + (e - in_start), src[k].key);
        }
        if src[k].end <= in_end {
            *cursor = k + 1;
        }
        k += 1;
    }
}

fn unflatten_styled(
    bytes: &[u8],
    spans: &[FlatSpan],
    target_count: usize,
    tail_hard: bool,
    tails: &HashMap<usize, CanonicalTailMeta>,
) -> Result<Vec<LineRecord>> {
    if target_count == 0 {
        return if bytes.is_empty() { Ok(Vec::new()) } else { Err(Error::Corrupt) };
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Corrupt)?;
    let mut lines = Vec::with_capacity(target_count);
    let mut si = 0usize;
    let mut line_start = 0u32;
    for (idx, part) in text.split('\n').enumerate() {
        let line_end = line_start + part.len() as u32;
        while si < spans.len() && spans[si].end <= line_start { si += 1; }
        let mut line_spans = Vec::new();
        let mut k = si;
        while k < spans.len() && spans[k].start < line_end {
            let s = spans[k].start.max(line_start) - line_start;
            let e = spans[k].end.min(line_end) - line_start;
            if e > s {
                let sp = spans[k].key.to_span(s, e - s);
                if let Some(last) = line_spans.last_mut() {
                    let prev: &mut StyleSpan = last;
                    if prev.offset + prev.byte_len == sp.offset && prev.same_style(&sp) {
                        prev.byte_len += sp.byte_len;
                        k += 1;
                        continue;
                    }
                }
                line_spans.push(sp);
            }
            if spans[k].end <= line_end { si = k + 1; }
            k += 1;
        }
        let (cut_len, canonical_tail, canonical_tail_spans) = match tails.get(&idx) {
            Some(m) => (m.cut_len, m.tail.clone(), m.spans.clone()),
            None => (0, String::new(), Vec::new()),
        };
        lines.push(LineRecord {
            hard_newline: idx + 1 < target_count || tail_hard,
            truncated: false, version: 0, prev_undo_off: 0,
            text: part.to_owned(), spans: line_spans,
            cut_len, canonical_tail, canonical_tail_spans,
        });
        line_start = line_end.saturating_add(1);
    }
    if lines.len() != target_count { return Err(Error::Corrupt); }
    Ok(lines)
}

/// One self-inverse 1D stream delta rewriting `old_lines` at `start_line` into `new_lines`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalReflowOp {
    pub start_line: u64,
    pub old_lines: u32,
    pub new_lines: u32,
    pub old_tail_hard: bool,
    pub new_tail_hard: bool,
    pub stream: Vec<u8>,
}

fn read_u16(src: &[u8], off: &mut usize) -> Result<u16> {
    let pair = src.get(*off..*off + 2).ok_or(Error::Corrupt)?;
    *off += 2;
    Ok(u16::from_le_bytes([pair[0], pair[1]]))
}

fn read_var_usize(src: &[u8], off: &mut usize) -> Result<usize> {
    let (v, n) = get_varint(src.get(*off..).ok_or(Error::Corrupt)?).ok_or(Error::Corrupt)?;
    *off += n;
    usize::try_from(v).map_err(|_| Error::Corrupt)
}

fn parse_splice_half<'a>(
    src: &'a [u8],
    off: &mut usize,
    has_spans: bool,
) -> Result<(usize, &'a [u8], Vec<StyleSpan>, usize)> {
    let raw_start = *off;
    let blen = read_var_usize(src, off)?;
    let bytes = src.get(*off..*off + blen).ok_or(Error::Corrupt)?;
    *off += blen;
    let spans = if has_spans {
        let (sp, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
        sp
    } else {
        Vec::new()
    };
    Ok((raw_start, bytes, spans, *off))
}

fn invert_stream(src: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len());
    let mut off = 0usize;
    while off < src.len() {
        let op = src[off];
        off += 1;
        match op {
            0x00..=0x7f => out.push(op ^ 0x40),
            0x80..=0xbf => out.push(op),
            0xc0..=0xdf => out.push(op ^ 0x10),
            0xf1 => {
                let slice = src.get(off..off + 2).ok_or(Error::Corrupt)?;
                out.push(0xf1);
                out.extend_from_slice(slice);
                off += 2;
            }
            0xf4 => {
                let hdr = *src.get(off).ok_or(Error::Corrupt)?;
                if (hdr & 0xf0) != 0 {
                    return Err(Error::Corrupt);
                }
                off += 1;
                let tail_start = off;
                let _count = read_var_usize(src, &mut off)?;
                let ch_len = usize::from((hdr >> 2) & 3) + 1;
                if off + ch_len > src.len() {
                    return Err(Error::Corrupt);
                }
                off += ch_len;
                if (hdr & 2) != 0 {
                    let (_, m) = StyleSpan::decode_delta(0, &src[off..])?;
                    off += m;
                }
                out.push(0xf4);
                out.push(hdr ^ 1);
                out.extend_from_slice(&src[tail_start..off]);
            }
            OP_INLINE_XOR => invert_f2(src, &mut off, &mut out)?,
            OP_CANONICAL_CUT => invert_f3(src, &mut off, &mut out)?,
            OP_CANONICAL_EXTEND => invert_f5(src, &mut off, &mut out)?,
            0xf0 => {
                let hdr = *src.get(off).ok_or(Error::Corrupt)?;
                if (hdr & !3) != 0 {
                    return Err(Error::Corrupt);
                }
                off += 1;
                let (o_s, _, _, o_e) = parse_splice_half(src, &mut off, (hdr & 1) != 0)?;
                let (n_s, _, _, n_e) = parse_splice_half(src, &mut off, (hdr & 2) != 0)?;
                out.push(0xf0);
                out.push(((hdr & 1) << 1) | ((hdr & 2) >> 1));
                out.extend_from_slice(&src[n_s..n_e]);
                out.extend_from_slice(&src[o_s..o_e]);
            }
            0xff if off == src.len() => {
                out.push(0xff);
                return Ok(out);
            }
            _ => return Err(Error::Corrupt),
        }
    }
    Err(Error::Corrupt)
}

impl LogicalReflowOp {
    pub fn inverted(&self) -> Self {
        let stream = invert_stream(&self.stream).unwrap_or_else(|_| vec![0xff]);
        Self {
            start_line: self.start_line,
            old_lines: self.new_lines,
            new_lines: self.old_lines,
            old_tail_hard: self.new_tail_hard,
            new_tail_hard: self.old_tail_hard,
            stream,
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.start_line);
        put_varint(out, u64::from(self.old_lines));
        put_varint(out, u64::from(self.new_lines));
        let flags = u8::from(self.old_tail_hard) | (u8::from(self.new_tail_hard) << 1);
        out.push(flags);
        put_varint(out, self.stream.len() as u64);
        out.extend_from_slice(&self.stream);
    }

    pub fn decode(src: &[u8]) -> Result<(Self, usize)> {
        let mut off = 0usize;
        let (start_line, n) = get_varint(src).ok_or(Error::Corrupt)?;
        off += n;
        let old_lines = u32::try_from(read_var_usize(src, &mut off)?).map_err(|_| Error::Corrupt)?;
        let new_lines = u32::try_from(read_var_usize(src, &mut off)?).map_err(|_| Error::Corrupt)?;
        let flags = *src.get(off).ok_or(Error::Corrupt)?;
        if (flags & !3) != 0 {
            return Err(Error::Corrupt);
        }
        off += 1;
        let slen = read_var_usize(src, &mut off)?;
        let stream = src.get(off..off + slen).ok_or(Error::Corrupt)?.to_vec();
        off += slen;
        let _ = invert_stream(&stream)?;
        Ok((
            Self {
                start_line,
                old_lines,
                new_lines,
                old_tail_hard: (flags & 1) != 0,
                new_tail_hard: (flags & 2) != 0,
                stream,
            },
            off,
        ))
    }

    pub fn apply(&self, old: &[LineRecord], reverse: bool) -> Result<Vec<LineRecord>> {
        let expect = if reverse { self.new_lines } else { self.old_lines } as usize;
        let target_count = if reverse { self.old_lines } else { self.new_lines } as usize;
        if old.len() != expect {
            return Err(Error::Corrupt);
        }
        let (in_bytes, in_spans) = flatten_styled(old);
        let mut in_bounds = Vec::with_capacity(old.len());
        let mut cur_s = 0usize;
        for l in old { in_bounds.push((cur_s, cur_s + l.text.len())); cur_s += l.text.len() + 1; }
        let (mut in_li, mut out_li, mut out_line_start) = (0usize, 0usize, 0usize);
        let mut out_tails: HashMap<usize, CanonicalTailMeta> = HashMap::new();
        let mut out_bytes = Vec::with_capacity(in_bytes.len());
        let mut out_spans = Vec::with_capacity(in_spans.len());
        let (mut in_pos, mut sp_cur, mut off) = (0usize, 0usize, 0usize);
        let src = &self.stream;
        let sync_in_li = |pos: usize, li: &mut usize| {
            while *li + 1 < in_bounds.len() && pos > in_bounds[*li].1 { *li += 1; }
        };
        let push_out = |dst: &mut Vec<u8>, bytes: &[u8], li: &mut usize, lstart: &mut usize| {
            for &b in bytes { dst.push(b); if b == b'\n' { *li += 1; *lstart = dst.len(); } }
        };
        while off < src.len() {
            sync_in_li(in_pos, &mut in_li);
            let raw_op = src[off]; off += 1;
            let op = match raw_op {
                0x00..=0x7f if reverse => raw_op ^ 0x40,
                0xc0..=0xdf if reverse => raw_op ^ 0x10,
                other => other,
            };
            match op {
                0x00..=0x3f => {
                    let need = 1 + usize::from(op & 0x1f);
                    let seg = in_bytes.get(in_pos..in_pos + need).ok_or(Error::Corrupt)?;
                    if seg[0] != b'\n' || seg[1..].iter().any(|&b| b != b' ') { return Err(Error::Corrupt); }
                    if op < 0x20 { out_bytes.push(b' '); }
                    in_pos += need;
                }
                0x40..=0x7f => {
                    let indent = usize::from(op & 0x1f);
                    if op < 0x60 {
                        if in_bytes.get(in_pos).copied() != Some(b' ') { return Err(Error::Corrupt); }
                        in_pos += 1;
                    }
                    out_bytes.push(b'\n'); out_li += 1; out_line_start = out_bytes.len();
                    out_bytes.extend(std::iter::repeat_n(b' ', indent));
                }
                0x80..=0xbf | 0xf1 => {
                    let n = if op == 0xf1 {
                        let w = usize::from(read_u16(src, &mut off)?);
                        if w == 0 { return Err(Error::Corrupt); }
                        w
                    } else { usize::from(op & 0x3f) + 1 };
                    let end = in_pos.checked_add(n).ok_or(Error::Corrupt)?;
                    let slice = in_bytes.get(in_pos..end).ok_or(Error::Corrupt)?;
                    let out_start = out_bytes.len() as u32;
                    copy_spans_window(&in_spans, &mut sp_cur, in_pos as u32, end as u32, out_start, &mut out_spans);
                    let (mut scan, mut o_cur) = (in_pos, out_li);
                    for (idx, &b) in slice.iter().enumerate() {
                        if b == b'\n' { o_cur += 1; out_line_start = out_bytes.len() + idx + 1; }
                        else if idx + 1 == slice.len() || slice[idx + 1] == b'\n' {
                            sync_in_li(scan, &mut in_li);
                            if let Some(sl) = old.get(in_li).filter(|l| l.is_concealed()) {
                                if scan + 1 >= in_bounds[in_li].1 && !out_tails.contains_key(&o_cur) {
                                    out_tails.insert(o_cur, CanonicalTailMeta {
                                        cut_len: sl.cut_len, tail: sl.canonical_tail.clone(), spans: sl.canonical_tail_spans.clone(),
                                    });
                                }
                            }
                        }
                        scan += 1;
                    }
                    out_bytes.extend_from_slice(slice); out_li = o_cur; in_pos = end;
                }
                0xc0..=0xcf => out_bytes.extend(std::iter::repeat_n(b' ', usize::from(op & 0x0f) + 1)),
                0xd0..=0xdf => {
                    let n = usize::from(op & 0x0f) + 1;
                    let seg = in_bytes.get(in_pos..in_pos + n).ok_or(Error::Corrupt)?;
                    if seg.iter().any(|&b| b != b' ') { return Err(Error::Corrupt); }
                    in_pos += n;
                }
                0xf4 => {
                    let hdr = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
                    let count = read_var_usize(src, &mut off)?;
                    let ch_len = usize::from((hdr >> 2) & 3) + 1;
                    let ch = src.get(off..off + ch_len).ok_or(Error::Corrupt)?; off += ch_len;
                    let key = if (hdr & 2) != 0 {
                        let (sp, m) = StyleSpan::decode_delta(0, src.get(off..).ok_or(Error::Corrupt)?)?;
                        off += m; StyleKey::from_span(&sp)
                    } else { StyleKey::default() };
                    if count == 0 { return Err(Error::Corrupt); }
                    let total = count.checked_mul(ch_len).ok_or(Error::Corrupt)?;
                    if ((hdr & 1) != 0) ^ reverse {
                        let seg = in_bytes.get(in_pos..in_pos + total).ok_or(Error::Corrupt)?;
                        if seg.chunks_exact(ch_len).any(|c| c != ch) { return Err(Error::Corrupt); }
                        in_pos += total;
                    } else {
                        let out_start = out_bytes.len() as u32;
                        out_bytes.reserve(total);
                        for _ in 0..count { out_bytes.extend_from_slice(ch); }
                        push_flat_span(&mut out_spans, out_start, out_bytes.len() as u32, key);
                    }
                }
                OP_INLINE_XOR => {
                    let mut ctx = CutCtx { src, off: &mut off, in_bytes: &in_bytes, in_pos: &mut in_pos,
                        out_bytes: &mut out_bytes, out_li: &mut out_li, out_line_start: &mut out_line_start,
                        out_tails: &mut out_tails, reverse };
                    ctx.apply_f2(&mut |s, e, sp| push_flat_span(&mut out_spans, s, e, StyleKey::from_span(sp)))?;
                }
                OP_CANONICAL_CUT => {
                    let in_line = old.get(in_li).ok_or(Error::Corrupt)?;
                    let (mut h_sp, mut sc) = (Vec::new(), sp_cur);
                    let peek_len = if !reverse && (src.get(off).copied().unwrap_or(0) & 1) == 0 {
                        let mut po = off + 1;
                        let hdr = src.get(off).copied().unwrap_or(0);
                        for code in [(hdr >> 1) & 7, (hdr >> 4) & 7] {
                            if code == 7 { if let Ok(n) = read_var_usize(src, &mut po) { po = po.saturating_add(n); } }
                        }
                        read_var_usize(src, &mut po).unwrap_or(0)
                    } else { 0 };
                    if peek_len > 0 {
                        copy_spans_window(&in_spans, &mut sc, in_pos as u32, (in_pos + peek_len) as u32, 0, &mut h_sp);
                    }
                    let conv_sp: Vec<StyleSpan> = h_sp.into_iter().map(|s| s.key.to_span(s.start, s.end - s.start)).collect();
                    let mut ctx = CutCtx { src, off: &mut off, in_bytes: &in_bytes, in_pos: &mut in_pos,
                        out_bytes: &mut out_bytes, out_li: &mut out_li, out_line_start: &mut out_line_start,
                        out_tails: &mut out_tails, reverse };
                    ctx.apply_f3(in_line, &conv_sp, &mut |s, e, sp| push_flat_span(&mut out_spans, s, e, StyleKey::from_span(sp)))?;
                }
                OP_CANONICAL_EXTEND => {
                    let mut ctx = CutCtx { src, off: &mut off, in_bytes: &in_bytes, in_pos: &mut in_pos,
                        out_bytes: &mut out_bytes, out_li: &mut out_li, out_line_start: &mut out_line_start,
                        out_tails: &mut out_tails, reverse };
                    ctx.apply_f5(&mut |s, e, sp| push_flat_span(&mut out_spans, s, e, StyleKey::from_span(sp)))?;
                }
                0xf0 => {
                    let hdr = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
                    let (_, o_b, o_sp, _) = parse_splice_half(src, &mut off, (hdr & 1) != 0)?;
                    let (_, n_b, n_sp, _) = parse_splice_half(src, &mut off, (hdr & 2) != 0)?;
                    let (want, put, put_sp) = if reverse { (n_b, o_b, o_sp) } else { (o_b, n_b, n_sp) };
                    if in_bytes.get(in_pos..in_pos + want.len()) != Some(want) { return Err(Error::Corrupt); }
                    in_pos += want.len();
                    let out_start = out_bytes.len() as u32;
                    push_out(&mut out_bytes, put, &mut out_li, &mut out_line_start);
                    for sp in &put_sp { let s = out_start + sp.offset; push_flat_span(&mut out_spans, s, s + sp.byte_len, StyleKey::from_span(sp)); }
                }
                0xff if off == src.len() => {
                    if in_pos != in_bytes.len() { return Err(Error::Corrupt); }
                    let tail_hard = if reverse { self.old_tail_hard } else { self.new_tail_hard };
                    return unflatten_styled(&out_bytes, &out_spans, target_count, tail_hard, &out_tails);
                }
                _ => return Err(Error::Corrupt),
            }
        }
        Err(Error::Corrupt)
    }
}
