//! Application helpers (`0xF2`, `0xF3`, `0xF5`, `0xF6`) and `0xF6` reversible
//! concealed-tail drop/restore codec for `LogicalReflowOp`.

use super::logical::{LineRecord, StyleSpan};
use super::logical_reflow_cut::{
    parse_f2, parse_f3, parse_f5, prepend_tail_spans, split_tail_spans, CanonicalTailMeta,
};
use super::{get_varint, put_varint};
use crate::{Error, Result};
use std::collections::{HashMap, HashSet};

pub(super) const OP_TAIL_META: u8 = 0xf6;

pub(super) fn encode_f6_tail(out: &mut Vec<u8>, restore: bool, line: &LineRecord) {
    out.push(OP_TAIL_META);
    out.push(u8::from(restore));
    put_varint(out, u64::from(line.cut_len));
    put_varint(out, line.canonical_tail.len() as u64);
    out.extend_from_slice(line.canonical_tail.as_bytes());
    if line.canonical_tail_spans.is_empty() {
        out.push(0);
    } else {
        out.push(1);
        LineRecord::encode_spans(&line.canonical_tail_spans, out);
    }
}

pub(super) fn parse_f6(src: &[u8], off: &mut usize) -> Result<(bool, CanonicalTailMeta)> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    if hdr > 1 {
        return Err(Error::Corrupt);
    }
    *off += 1;
    let (cl, n) = get_varint(src.get(*off..).ok_or(Error::Corrupt)?).ok_or(Error::Corrupt)?;
    *off += n;
    let cut_len = u32::try_from(cl).map_err(|_| Error::Corrupt)?;
    let (tlen, n) = get_varint(src.get(*off..).ok_or(Error::Corrupt)?).ok_or(Error::Corrupt)?;
    *off += n;
    let tlen = usize::try_from(tlen).map_err(|_| Error::Corrupt)?;
    let tail_bytes = src.get(*off..*off + tlen).ok_or(Error::Corrupt)?;
    *off += tlen;
    let tail = std::str::from_utf8(tail_bytes).map_err(|_| Error::Corrupt)?.to_owned();
    let has_sp = *src.get(*off).ok_or(Error::Corrupt)?;
    *off += 1;
    let spans = if has_sp != 0 {
        let (sp, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
        sp
    } else {
        Vec::new()
    };
    Ok((hdr != 0, CanonicalTailMeta { cut_len, tail, spans }))
}

pub(super) fn invert_f6(src: &[u8], off: &mut usize, out: &mut Vec<u8>) -> Result<()> {
    let start = *off;
    let (restore, _) = parse_f6(src, off)?;
    out.push(OP_TAIL_META);
    out.push(u8::from(!restore));
    out.extend_from_slice(&src[start + 1..*off]);
    Ok(())
}

pub(super) fn apply_f6(
    src: &[u8],
    off: &mut usize,
    out_li: usize,
    out_tails: &mut HashMap<usize, CanonicalTailMeta>,
    dropped_tails: &mut HashSet<usize>,
    reverse: bool,
) -> Result<()> {
    let (is_restore, meta) = parse_f6(src, off)?;
    if is_restore ^ reverse {
        dropped_tails.remove(&out_li);
        out_tails.insert(out_li, meta);
    } else {
        out_tails.remove(&out_li);
        dropped_tails.insert(out_li);
    }
    Ok(())
}

pub(super) struct CutCtx<'a> {
    pub src: &'a [u8],
    pub off: &'a mut usize,
    pub in_bytes: &'a [u8],
    pub in_pos: &'a mut usize,
    pub out_bytes: &'a mut Vec<u8>,
    pub out_li: &'a mut usize,
    pub out_line_start: &'a mut usize,
    pub out_tails: &'a mut HashMap<usize, CanonicalTailMeta>,
    pub reverse: bool,
}

impl CutCtx<'_> {
    #[inline]
    fn push_out(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.out_bytes.push(b);
            if b == b'\n' {
                *self.out_li += 1;
                *self.out_line_start = self.out_bytes.len();
            }
        }
    }

    pub(super) fn apply_f2(
        &mut self,
        add_span: &mut impl FnMut(u32, u32, &StyleSpan),
    ) -> Result<()> {
        let p = parse_f2(self.src, self.off)?;
        let (da, db, xbytes, o_sp, n_sp) = (p.da, p.db, p.xbytes, p.o_sp, p.n_sp);
        let (want_len, put_len, put_sp) = if self.reverse { (db, da, o_sp) } else { (da, db, n_sp) };
        let seg = self.in_bytes.get(*self.in_pos..*self.in_pos + want_len).ok_or(Error::Corrupt)?;
        let out_start = self.out_bytes.len() as u32;
        for (k, &xb) in xbytes.iter().enumerate().take(put_len) {
            let b = seg.get(k).copied().unwrap_or(0) ^ xb;
            self.out_bytes.push(b);
            if b == b'\n' {
                *self.out_li += 1;
                *self.out_line_start = self.out_bytes.len();
            }
        }
        for k in put_len..want_len {
            if (seg[k] ^ xbytes[k]) != 0 {
                return Err(Error::Corrupt);
            }
        }
        for sp in &put_sp {
            add_span(out_start + sp.offset, out_start + sp.offset + sp.byte_len, sp);
        }
        *self.in_pos += want_len;
        Ok(())
    }

    pub(super) fn apply_f3(
        &mut self,
        in_line: &LineRecord,
        in_line_spans: &[StyleSpan],
        add_span: &mut impl FnMut(u32, u32, &StyleSpan),
    ) -> Result<()> {
        let (is_reveal, old_m, new_m, delta_len) = parse_f3(self.src, self.off)?;
        let do_reveal = is_reveal ^ self.reverse;
        let (in_m, out_m) = if self.reverse { (new_m, old_m) } else { (old_m, new_m) };
        let cut_pos = (self.out_bytes.len() - *self.out_line_start) as u32;
        let cur_tail = self.out_tails.remove(self.out_li).unwrap_or_else(|| CanonicalTailMeta {
            cut_len: cut_pos,
            tail: in_line.canonical_tail.clone(),
            spans: in_line.canonical_tail_spans.clone(),
        });
        if !do_reveal {
            let seg = self.in_bytes.get(*self.in_pos..*self.in_pos + delta_len).ok_or(Error::Corrupt)?;
            let hidden = std::str::from_utf8(seg).map_err(|_| Error::Corrupt)?;
            if self.in_bytes.get(*self.in_pos + delta_len..*self.in_pos + delta_len + in_m.len()) != Some(in_m) {
                return Err(Error::Corrupt);
            }
            let mut merged = String::with_capacity(hidden.len() + cur_tail.tail.len());
            merged.push_str(hidden);
            merged.push_str(&cur_tail.tail);
            let merged_sp = prepend_tail_spans(in_line_spans, delta_len as u32, &cur_tail.spans);
            self.out_tails.insert(*self.out_li, CanonicalTailMeta { cut_len: cut_pos, tail: merged, spans: merged_sp });
            *self.in_pos += delta_len + in_m.len();
            self.push_out(out_m);
        } else {
            if self.in_bytes.get(*self.in_pos..*self.in_pos + in_m.len()) != Some(in_m) {
                return Err(Error::Corrupt);
            }
            if cur_tail.tail.len() < delta_len || !cur_tail.tail.is_char_boundary(delta_len) {
                return Err(Error::Corrupt);
            }
            let out_start = self.out_bytes.len() as u32;
            self.out_bytes.extend_from_slice(&cur_tail.tail.as_bytes()[..delta_len]);
            let (rev_sp, rem_sp) = split_tail_spans(&cur_tail.spans, delta_len);
            for sp in &rev_sp {
                add_span(out_start + sp.offset, out_start + sp.offset + sp.byte_len, sp);
            }
            if delta_len < cur_tail.tail.len() {
                self.out_tails.insert(*self.out_li, CanonicalTailMeta {
                    cut_len: cut_pos + delta_len as u32,
                    tail: cur_tail.tail[delta_len..].to_owned(),
                    spans: rem_sp,
                });
            }
            *self.in_pos += in_m.len();
            self.push_out(out_m);
        }
        Ok(())
    }

    pub(super) fn apply_f5(
        &mut self,
        in_line: &LineRecord,
        add_span: &mut impl FnMut(u32, u32, &StyleSpan),
    ) -> Result<()> {
        let p = parse_f5(self.src, self.off)?;
        let (old_m, new_m, ext_bytes, ext_spans) = (p.old_m, p.new_m, p.ext_bytes, p.ext_spans);
        let cut_pos = (self.out_bytes.len() - *self.out_line_start) as u32;
        if !self.reverse {
            if self.in_bytes.get(*self.in_pos..*self.in_pos + old_m.len()) != Some(old_m) {
                return Err(Error::Corrupt);
            }
            let out_start = self.out_bytes.len() as u32;
            self.out_bytes.extend_from_slice(ext_bytes);
            for sp in &ext_spans {
                add_span(out_start + sp.offset, out_start + sp.offset + sp.byte_len, sp);
            }
            *self.in_pos += old_m.len();
            self.push_out(new_m);
        } else {
            let seg = self.in_bytes.get(*self.in_pos..*self.in_pos + ext_bytes.len()).ok_or(Error::Corrupt)?;
            if seg != ext_bytes || self.in_bytes.get(*self.in_pos + ext_bytes.len()..*self.in_pos + ext_bytes.len() + new_m.len()) != Some(new_m) {
                return Err(Error::Corrupt);
            }
            let hidden = std::str::from_utf8(seg).map_err(|_| Error::Corrupt)?;
            let mut ext_plus_in_tail = String::with_capacity(hidden.len() + in_line.canonical_tail.len());
            ext_plus_in_tail.push_str(hidden);
            ext_plus_in_tail.push_str(&in_line.canonical_tail);
            let ext_plus_in_sp = prepend_tail_spans(&ext_spans, ext_bytes.len() as u32, &in_line.canonical_tail_spans);
            if let Some(prev) = self.out_tails.remove(self.out_li) {
                let rev_len = prev.tail.len().saturating_sub(in_line.canonical_tail.len());
                let mut full_tail = String::with_capacity(rev_len + ext_plus_in_tail.len());
                full_tail.push_str(&prev.tail[..rev_len]);
                full_tail.push_str(&ext_plus_in_tail);
                let (mut full_sp, _) = split_tail_spans(&prev.spans, rev_len);
                for sp in ext_plus_in_sp {
                    full_sp.push(StyleSpan { offset: sp.offset.saturating_add(rev_len as u32), ..sp });
                }
                self.out_tails.insert(*self.out_li, CanonicalTailMeta { cut_len: prev.cut_len, tail: full_tail, spans: full_sp });
            } else {
                self.out_tails.insert(*self.out_li, CanonicalTailMeta { cut_len: cut_pos, tail: ext_plus_in_tail, spans: ext_plus_in_sp });
            }
            *self.in_pos += ext_bytes.len() + new_m.len();
            self.push_out(old_m);
        }
        Ok(())
    }
}
