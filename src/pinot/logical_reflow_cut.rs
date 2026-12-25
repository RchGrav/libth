//! Zero-retransmission canonical tail conceal/reveal (`0xF3` / `0xF5`) and
//! inline byte-XOR (`0xF2`) helpers for `LogicalReflowOp` (`0x08`).
//!
//! - `0xF3 CANONICAL_CUT`: locally conceals or reveals `delta_canon_len` bytes
//!   of a resident line's canonical longest text (`0` text bytes transmitted).
//! - `0xF5 CANONICAL_EXTEND`: sends newly discovered suffix bytes once when a
//!   line first widens past its longest seen length; inverts in `PNUN` directly
//!   to `0xF3 CONCEAL` (`0` duplicated text bytes).
//! - `0xF2 INLINE_XOR`: non-truncation middle edit storing `old_padded ^ new_padded`
//!   (`max(da, db)` bytes) instead of legacy `0xF0`'s `da + db`.

use super::logical::{LineRecord, StyleSpan};
use super::{get_varint, put_varint};
use crate::{Error, Result};

pub(super) const OP_INLINE_XOR: u8 = 0xf2;
pub(super) const OP_CANONICAL_CUT: u8 = 0xf3;
pub(super) const OP_CANONICAL_EXTEND: u8 = 0xf5;

pub(super) const ELLIPSIS_CUSTOM: u8 = 7;

#[inline]
pub(super) fn marker_bytes(code: u8) -> &'static [u8] {
    match code {
        0 => b"",
        1 => b"...",
        2 => "\u{2026}".as_bytes(),
        3 => b"...)",
        4 => "\u{2026})".as_bytes(),
        _ => b"",
    }
}

/// Detect a known trailing ellipsis marker on `s`, returning `(prefix_len, code)`.
pub(super) fn detect_ellipsis(s: &[u8]) -> (usize, u8) {
    for &(code, pat) in &[(3u8, b"...)" as &[u8]), (4, "\u{2026})".as_bytes()), (1, b"..."), (2, "\u{2026}".as_bytes())] {
        if s.ends_with(pat) {
            return (s.len() - pat.len(), code);
        }
    }
    (s.len(), 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CanonicalTailMeta {
    pub cut_len: u32,
    pub tail: String,
    pub spans: Vec<StyleSpan>,
}

fn read_var_usize(src: &[u8], off: &mut usize) -> Result<usize> {
    let (v, n) = get_varint(src.get(*off..).ok_or(Error::Corrupt)?).ok_or(Error::Corrupt)?;
    *off += n;
    usize::try_from(v).map_err(|_| Error::Corrupt)
}

fn read_marker<'a>(src: &'a [u8], off: &mut usize, code: u8) -> Result<&'a [u8]> {
    if code == ELLIPSIS_CUSTOM {
        let len = read_var_usize(src, off)?;
        if len > 32 {
            return Err(Error::Corrupt);
        }
        let s = src.get(*off..*off + len).ok_or(Error::Corrupt)?;
        *off += len;
        Ok(s)
    } else if code <= 4 {
        Ok(marker_bytes(code))
    } else {
        Err(Error::Corrupt)
    }
}

fn write_marker(out: &mut Vec<u8>, code: u8, custom: &[u8]) {
    if code == ELLIPSIS_CUSTOM {
        put_varint(out, custom.len() as u64);
        out.extend_from_slice(custom);
    }
}

pub(super) fn invert_f2(src: &[u8], off: &mut usize, out: &mut Vec<u8>) -> Result<()> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    if (hdr & !3) != 0 {
        return Err(Error::Corrupt);
    }
    *off += 1;
    let da = read_var_usize(src, off)?;
    let db = read_var_usize(src, off)?;
    let xlen = da.max(db);
    let xbytes = src.get(*off..*off + xlen).ok_or(Error::Corrupt)?;
    *off += xlen;
    let o_sp_s = *off;
    if (hdr & 1) != 0 {
        let (_, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
    }
    let o_sp_e = *off;
    let n_sp_s = *off;
    if (hdr & 2) != 0 {
        let (_, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
    }
    let n_sp_e = *off;
    out.push(OP_INLINE_XOR);
    out.push(((hdr & 1) << 1) | ((hdr & 2) >> 1));
    put_varint(out, db as u64);
    put_varint(out, da as u64);
    out.extend_from_slice(xbytes);
    out.extend_from_slice(&src[n_sp_s..n_sp_e]);
    out.extend_from_slice(&src[o_sp_s..o_sp_e]);
    Ok(())
}

pub(super) fn invert_f3(src: &[u8], off: &mut usize, out: &mut Vec<u8>) -> Result<()> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    if (hdr & 0x80) != 0 {
        return Err(Error::Corrupt);
    }
    *off += 1;
    let is_reveal = (hdr & 1) != 0;
    let old_code = (hdr >> 1) & 7;
    let new_code = (hdr >> 4) & 7;
    let old_m = read_marker(src, off, old_code)?;
    let new_m = read_marker(src, off, new_code)?;
    let delta_len = read_var_usize(src, off)?;
    if delta_len == 0 {
        return Err(Error::Corrupt);
    }
    if is_reveal && new_code == 0 && src.get(*off) == Some(&OP_CANONICAL_EXTEND) {
        let hdr5 = *src.get(*off + 1).ok_or(Error::Corrupt)?;
        if (hdr5 & 1) == 0 && ((hdr5 >> 1) & 7) == 0 {
            *off += 2;
            let new_code5 = (hdr5 >> 4) & 7;
            let has_spans = (hdr5 & 0x80) != 0;
            let new_m5 = read_marker(src, off, new_code5)?;
            let ext_len = read_var_usize(src, off)?;
            if ext_len == 0 {
                return Err(Error::Corrupt);
            }
            let _ = src.get(*off..*off + ext_len).ok_or(Error::Corrupt)?;
            *off += ext_len;
            if has_spans {
                let (_, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
                *off += m;
            }
            out.push(OP_CANONICAL_CUT);
            out.push((new_code5 << 1) | (old_code << 4));
            write_marker(out, new_code5, new_m5);
            write_marker(out, old_code, old_m);
            put_varint(out, (delta_len + ext_len) as u64);
            return Ok(());
        }
    }
    out.push(OP_CANONICAL_CUT);
    out.push(u8::from(!is_reveal) | (new_code << 1) | (old_code << 4));
    write_marker(out, new_code, new_m);
    write_marker(out, old_code, old_m);
    put_varint(out, delta_len as u64);
    Ok(())
}

/// Invert `0xF5 CANONICAL_EXTEND` directly into `0xF3 CONCEAL` (`0` duplicated text bytes!).
pub(super) fn invert_f5(src: &[u8], off: &mut usize, out: &mut Vec<u8>) -> Result<()> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    if (hdr & 1) != 0 {
        return Err(Error::Corrupt);
    }
    *off += 1;
    let old_code = (hdr >> 1) & 7;
    let new_code = (hdr >> 4) & 7;
    let has_spans = (hdr & 0x80) != 0;
    let old_m = read_marker(src, off, old_code)?;
    let new_m = read_marker(src, off, new_code)?;
    let ext_len = read_var_usize(src, off)?;
    if ext_len == 0 {
        return Err(Error::Corrupt);
    }
    let _ = src.get(*off..*off + ext_len).ok_or(Error::Corrupt)?;
    *off += ext_len;
    if has_spans {
        let (_, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
    }
    out.push(OP_CANONICAL_CUT);
    out.push((new_code << 1) | (old_code << 4));
    write_marker(out, new_code, new_m);
    write_marker(out, old_code, old_m);
    put_varint(out, ext_len as u64);
    Ok(())
}

pub(super) fn encode_f2_xor(
    out: &mut Vec<u8>,
    old_bytes: &[u8],
    new_bytes: &[u8],
    old_spans: &[StyleSpan],
    new_spans: &[StyleSpan],
) {
    let hdr = u8::from(!old_spans.is_empty()) | (u8::from(!new_spans.is_empty()) << 1);
    out.push(OP_INLINE_XOR);
    out.push(hdr);
    put_varint(out, old_bytes.len() as u64);
    put_varint(out, new_bytes.len() as u64);
    let xlen = old_bytes.len().max(new_bytes.len());
    out.reserve(xlen);
    for k in 0..xlen {
        let a = old_bytes.get(k).copied().unwrap_or(0);
        let b = new_bytes.get(k).copied().unwrap_or(0);
        out.push(a ^ b);
    }
    if !old_spans.is_empty() {
        LineRecord::encode_spans(old_spans, out);
    }
    if !new_spans.is_empty() {
        LineRecord::encode_spans(new_spans, out);
    }
}

pub(super) fn encode_f3_cut(
    out: &mut Vec<u8>,
    is_reveal: bool,
    old_code: u8,
    old_custom: &[u8],
    new_code: u8,
    new_custom: &[u8],
    delta_len: usize,
) {
    out.push(OP_CANONICAL_CUT);
    out.push(u8::from(is_reveal) | (old_code << 1) | (new_code << 4));
    write_marker(out, old_code, old_custom);
    write_marker(out, new_code, new_custom);
    put_varint(out, delta_len as u64);
}

pub(super) fn encode_f5_extend(
    out: &mut Vec<u8>,
    old_code: u8,
    old_custom: &[u8],
    new_code: u8,
    new_custom: &[u8],
    ext_bytes: &[u8],
    ext_spans: &[StyleSpan],
) {
    let hdr = (old_code << 1) | (new_code << 4) | (u8::from(!ext_spans.is_empty()) << 7);
    out.push(OP_CANONICAL_EXTEND);
    out.push(hdr);
    write_marker(out, old_code, old_custom);
    write_marker(out, new_code, new_custom);
    put_varint(out, ext_bytes.len() as u64);
    out.extend_from_slice(ext_bytes);
    if !ext_spans.is_empty() {
        LineRecord::encode_spans(ext_spans, out);
    }
}

pub(super) struct ParsedF2 {
    pub da: usize,
    pub db: usize,
    pub xbytes: Vec<u8>,
    pub o_sp: Vec<StyleSpan>,
    pub n_sp: Vec<StyleSpan>,
}

pub(super) struct ParsedF5<'a> {
    pub old_m: &'a [u8],
    pub new_m: &'a [u8],
    pub ext_bytes: &'a [u8],
    pub ext_spans: Vec<StyleSpan>,
}

pub(super) fn parse_f2(src: &[u8], off: &mut usize) -> Result<ParsedF2> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    *off += 1;
    let da = read_var_usize(src, off)?;
    let db = read_var_usize(src, off)?;
    let xlen = da.max(db);
    let xbytes = src.get(*off..*off + xlen).ok_or(Error::Corrupt)?.to_vec();
    *off += xlen;
    let o_sp = if (hdr & 1) != 0 {
        let (sp, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
        sp
    } else {
        Vec::new()
    };
    let n_sp = if (hdr & 2) != 0 {
        let (sp, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
        sp
    } else {
        Vec::new()
    };
    Ok(ParsedF2 { da, db, xbytes, o_sp, n_sp })
}

pub(super) fn parse_f3<'a>(
    src: &'a [u8],
    off: &mut usize,
) -> Result<(bool, &'a [u8], &'a [u8], usize)> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    *off += 1;
    let is_reveal = (hdr & 1) != 0;
    let old_m = read_marker(src, off, (hdr >> 1) & 7)?;
    let new_m = read_marker(src, off, (hdr >> 4) & 7)?;
    let delta_len = read_var_usize(src, off)?;
    if delta_len == 0 {
        return Err(Error::Corrupt);
    }
    Ok((is_reveal, old_m, new_m, delta_len))
}

pub(super) fn parse_f5<'a>(src: &'a [u8], off: &mut usize) -> Result<ParsedF5<'a>> {
    let hdr = *src.get(*off).ok_or(Error::Corrupt)?;
    *off += 1;
    let has_spans = (hdr & 0x80) != 0;
    let old_m = read_marker(src, off, (hdr >> 1) & 7)?;
    let new_m = read_marker(src, off, (hdr >> 4) & 7)?;
    let ext_len = read_var_usize(src, off)?;
    if ext_len == 0 {
        return Err(Error::Corrupt);
    }
    let ext_bytes = src.get(*off..*off + ext_len).ok_or(Error::Corrupt)?;
    *off += ext_len;
    let ext_spans = if has_spans {
        let (sp, m) = LineRecord::decode_spans(src.get(*off..).ok_or(Error::Corrupt)?)?;
        *off += m;
        sp
    } else {
        Vec::new()
    };
    Ok(ParsedF5 { old_m, new_m, ext_bytes, ext_spans })
}

/// Split canonical spans relative to `[0 .. tail_len)` into prefix `[0 .. take)` and shifted remainder.
pub(super) fn split_tail_spans(
    spans: &[StyleSpan],
    take: usize,
) -> (Vec<StyleSpan>, Vec<StyleSpan>) {
    let t = take as u32;
    let mut head = Vec::new();
    let mut rest = Vec::new();
    for sp in spans {
        let s = sp.offset;
        let e = sp.offset.saturating_add(sp.byte_len);
        if s < t {
            head.push(StyleSpan {
                offset: s,
                byte_len: e.min(t) - s,
                ..*sp
            });
        }
        if e > t {
            let rs = s.max(t);
            rest.push(StyleSpan {
                offset: rs - t,
                byte_len: e - rs,
                ..*sp
            });
        }
    }
    (head, rest)
}

/// Shift `prefix` spans by `+shift` and append `existing` tail spans.
pub(super) fn prepend_tail_spans(prefix: &[StyleSpan], shift: u32, existing: &[StyleSpan]) -> Vec<StyleSpan> {
    let mut out = Vec::with_capacity(prefix.len() + existing.len());
    out.extend_from_slice(prefix);
    for sp in existing {
        out.push(StyleSpan {
            offset: sp.offset.saturating_add(shift),
            ..*sp
        });
    }
    out
}

/// Try emitting `0xF3` (`CONCEAL` / `REVEAL`) or `0xF5` (`CANONICAL_EXTEND`)
/// for a line pair whose prefix `[0..matched_prefix)` was already matched via `[move N]`.
pub(super) fn try_encode_canonical_tail_at(
    out: &mut Vec<u8>,
    old: &LineRecord,
    new: &LineRecord,
    matched_prefix: usize,
) -> bool {
    let (oa, ob) = (old.text.as_bytes(), new.text.as_bytes());
    let (op_len, old_code) = detect_ellipsis(oa);
    let (np_len, new_code) = detect_ellipsis(ob);
    let old_rem = op_len.saturating_sub(matched_prefix);
    let new_rem = np_len.saturating_sub(matched_prefix);
    if matched_prefix > op_len
        || matched_prefix > np_len
        || matched_prefix < 4
        || old_rem == new_rem
        || !old.text.is_char_boundary(op_len)
        || !new.text.is_char_boundary(np_len)
    {
        return false;
    }
    if old.is_concealed() && old.cut_len as usize != op_len {
        return false;
    }
    // Case 1: Narrowing to an ellipsis marker (`new_code != 0`): conceal `old_rem`
    // canonical bytes with 0 text bytes sent. Plain suffix deletions without an
    // ellipsis stay on `0xF2` / join-split so soft-wrap splits never look like cuts.
    if new_rem == 0 && old_rem > 0 && new_code != 0 {
        let end_ok = old.spans.iter().all(|s| s.offset.saturating_add(s.byte_len) <= op_len as u32);
        let new_ok = new.spans.iter().all(|s| s.offset.saturating_add(s.byte_len) <= np_len as u32);
        if end_ok && new_ok {
            encode_f3_cut(out, false, old_code, &[], new_code, &[], old_rem);
            return true;
        }
    }
    // Case 2: Widening (revealing from resident `canonical_tail` via `0xF3`, then extending via `0xF5`).
    if old_rem == 0 && new_rem > 0 {
        let added = &ob[matched_prefix..np_len];
        let ext_spans: Vec<StyleSpan> = new
            .spans
            .iter()
            .filter_map(|s| {
                let a = s.offset.max(matched_prefix as u32);
                let b = s.offset.saturating_add(s.byte_len).min(np_len as u32);
                (b > a).then(|| StyleSpan { offset: a - matched_prefix as u32, byte_len: b - a, ..*s })
            })
            .collect();
        if old.is_concealed() {
            let tb = old.canonical_tail.as_bytes();
            let rev_n = added.len().min(tb.len());
            if rev_n > 0 && added[..rev_n] == tb[..rev_n] && old.canonical_tail.is_char_boundary(rev_n) {
                let (tsp, _) = split_tail_spans(&old.canonical_tail_spans, rev_n);
                let (eh, er) = split_tail_spans(&ext_spans, rev_n);
                if tsp == eh {
                    if rev_n == added.len() {
                        encode_f3_cut(out, true, old_code, &[], new_code, &[], rev_n);
                        return true;
                    }
                    encode_f3_cut(out, true, old_code, &[], 0, &[], rev_n);
                    encode_f5_extend(out, 0, &[], new_code, &[], &added[rev_n..], &er);
                    return true;
                }
            }
            return false;
        }
        if old_code != 0 {
            encode_f5_extend(out, old_code, &[], new_code, &[], added, &ext_spans);
            return true;
        }
    }
    false
}
