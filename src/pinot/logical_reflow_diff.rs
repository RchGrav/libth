//! `0x80..=0xBF` + `0xF1` (`u16` Extended Skip) 1D styled scrollback stream encoder.

use super::logical::{LineRecord, StyleSpan};
use super::logical_reflow::{flatten_styled, FlatSpan, LogicalReflowOp, StyleKey};
use super::logical_reflow_anchor::split_trailing_appends;
use super::logical_reflow_cut::{encode_f2_xor, try_encode_canonical_tail_at};
use super::logical_reflow_cut_apply::encode_f6_tail;
use super::put_varint;
use std::collections::HashMap;

#[inline]
fn lines_equal(a: &LineRecord, b: &LineRecord) -> bool {
    a.text == b.text && a.spans == b.spans && a.hard_newline == b.hard_newline
}

fn emit_skip(out: &mut Vec<u8>, mut n: usize) {
    while n > 65_535 {
        out.push(0xf1);
        out.extend_from_slice(&65_535u16.to_le_bytes());
        n -= 65_535;
    }
    if n > 128 {
        out.push(0xf1);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else {
        while n > 0 {
            let step = n.min(64);
            out.push(0x80 | (step as u8 - 1));
            n -= step;
        }
    }
}

#[inline]
fn style_at(spans: &[FlatSpan], cur: &mut usize, pos: usize) -> StyleKey {
    let p = pos as u32;
    while *cur < spans.len() && spans[*cur].end <= p {
        *cur += 1;
    }
    if *cur < spans.len() && spans[*cur].start <= p {
        spans[*cur].key
    } else {
        StyleKey::default()
    }
}

#[inline]
fn unstyled_range(spans: &[FlatSpan], mut cur: usize, start: usize, end: usize) -> bool {
    let (s, e) = (start as u32, end as u32);
    while cur < spans.len() && spans[cur].end <= s {
        cur += 1;
    }
    cur >= spans.len() || spans[cur].start >= e
}

fn clip_local_spans(spans: &[FlatSpan], start: usize, end: usize) -> Vec<StyleSpan> {
    if start >= end {
        return Vec::new();
    }
    let (s0, e0) = (start as u32, end as u32);
    let idx = spans.partition_point(|sp| sp.end <= s0);
    let mut out: Vec<StyleSpan> = Vec::new();
    for sp in &spans[idx..] {
        if sp.start >= e0 {
            break;
        }
        let s = sp.start.max(s0) - s0;
        let e = sp.end.min(e0) - s0;
        if e > s {
            let item = sp.key.to_span(s, e - s);
            if let Some(last) = out.last_mut() {
                if last.offset + last.byte_len == item.offset && last.same_style(&item) {
                    last.byte_len += item.byte_len;
                    continue;
                }
            }
            out.push(item);
        }
    }
    out
}

fn utf8_char_at(bytes: &[u8], pos: usize) -> Option<&[u8]> {
    let b0 = *bytes.get(pos)?;
    let len = if b0 < 0x80 { 1 } else if b0 < 0xe0 { 2 } else if b0 < 0xf0 { 3 } else { 4 };
    let s = bytes.get(pos..pos + len)?;
    std::str::from_utf8(s).ok().map(|_| s)
}

fn uniform_repeat<'a>(
    bytes: &'a [u8], spans: &[FlatSpan], sp_cur: usize, pos: usize,
) -> Option<(&'a [u8], usize, StyleKey)> {
    let ch = utf8_char_at(bytes, pos).filter(|&c| c != b"\n")?;
    let mut c_tmp = sp_cur;
    let (key, clen, mut count) = (style_at(spans, &mut c_tmp, pos), ch.len(), 1usize);
    while pos + (count + 1) * clen <= bytes.len() && &bytes[pos + count * clen..pos + (count + 1) * clen] == ch {
        if (0..clen).any(|k| style_at(spans, &mut c_tmp, pos + count * clen + k) != key) { break; }
        count += 1;
    }
    (count >= 2).then_some((ch, count, key))
}

fn emit_repeat(out: &mut Vec<u8>, is_delete: bool, ch: &[u8], mut count: usize, key: StyleKey) {
    if ch == b" " && key.is_default() && count <= 32 {
        let base = if is_delete { 0xd0 } else { 0xc0 };
        while count > 0 {
            let step = count.min(16);
            out.push(base | (step as u8 - 1));
            count -= step;
        }
        return;
    }
    let has_style = !key.is_default();
    out.push(0xf4);
    out.push(u8::from(is_delete) | (u8::from(has_style) << 1) | (((ch.len() - 1) as u8) << 2));
    put_varint(out, count as u64);
    out.extend_from_slice(ch);
    if has_style { key.to_span(0, 1).encode_delta(0, out); }
}

fn hash16(b: &[u8], at: usize) -> u64 {
    let u0 = u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let u1 = u64::from_le_bytes(b[at + 8..at + 16].try_into().unwrap());
    u0.rotate_left(13) ^ u1.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn hash_line_anchor(slice: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &byte in slice {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Unlimited-distance line-anchor resynchronization when an edited block exceeds
/// the 32 KiB `hash16` horizon, preventing multi-megabyte unchanged scrollback
/// tails from falling back to verbatim `encode_f2_xor` dumps.
fn resync_large_hunk(a_rem: &str, b_rem: &str) -> Option<(usize, usize)> {
    let (ab, bb) = (a_rem.as_bytes(), b_rem.as_bytes());
    let collect_lines = |buf: &[u8]| -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut s = 0usize;
        for (idx, &ch) in buf.iter().enumerate() {
            if ch == b'\n' {
                out.push((s, idx + 1));
                s = idx + 1;
            }
        }
        if s < buf.len() {
            out.push((s, buf.len()));
        }
        out
    };
    let a_lines = collect_lines(ab);
    let b_lines = collect_lines(bb);
    let mut b_anchors: HashMap<u64, usize> = HashMap::new();
    for k in 0..b_lines.len() {
        let s = b_lines[k].0;
        let e = b_lines.get(k + 1).map_or(b_lines[k].1, |x| x.1);
        if e - s >= 20 {
            b_anchors.entry(hash_line_anchor(&bb[s..e])).or_insert(k);
        }
    }
    let mut best: Option<(usize, usize, usize)> = None;
    for k in 0..a_lines.len() {
        let ra = a_lines[k].0;
        if let Some((best_sum, _, _)) = best {
            if ra >= best_sum {
                break;
            }
        }
        let ea = a_lines.get(k + 1).map_or(a_lines[k].1, |x| x.1);
        if ea - ra < 20 {
            continue;
        }
        if let Some(&bk) = b_anchors.get(&hash_line_anchor(&ab[ra..ea])) {
            let rb = b_lines[bk].0;
            let eb = b_lines.get(bk + 1).map_or(b_lines[bk].1, |x| x.1);
            if ab[ra..ea] == bb[rb..eb] {
                let sum = ra + rb;
                if best.is_none_or(|(bs, _, _)| sum < bs) {
                    best = Some((sum, ra, rb));
                }
            }
        }
    }
    best.map(|(_, mut ra, mut rb)| {
        while ra > 0 && rb > 0 && ab[ra - 1] == bb[rb - 1] {
            ra -= 1;
            rb -= 1;
        }
        while !a_rem.is_char_boundary(ra) || !b_rem.is_char_boundary(rb) {
            ra += 1;
            rb += 1;
        }
        (ra, rb)
    })
}

#[allow(clippy::too_many_lines)]
fn encode_stream(old_lines: &[LineRecord], new_lines: &[LineRecord]) -> Vec<u8> {
    let (a, a_sp) = flatten_styled(old_lines);
    let (b, b_sp) = flatten_styled(new_lines);
    let a_str = std::str::from_utf8(&a).unwrap_or("");
    let b_str = std::str::from_utf8(&b).unwrap_or("");

    let mut b_index: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut j_idx = 0usize;
    while j_idx + 16 <= b.len() {
        b_index.entry(hash16(&b, j_idx)).or_default().push(j_idx);
        j_idx += 4;
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    let (mut ca, mut cb) = (0usize, 0usize);

    while i < a.len() || j < b.len() {
        let i0 = i;
        while i < a.len()
            && j < b.len()
            && a[i] == b[j]
            && style_at(&a_sp, &mut ca, i) == style_at(&b_sp, &mut cb, j)
        {
            i += 1;
            j += 1;
        }
        while i > i0 && (!a_str.is_char_boundary(i) || !b_str.is_char_boundary(j)) {
            i -= 1;
            j -= 1;
        }
        if i > i0 {
            emit_skip(&mut out, i - i0);
        }
        if i >= a.len() && j >= b.len() {
            break;
        }

        // 1-byte Join (`\n + ' '×indent -> ' '`) or HardJoin (`\n + ' '×indent -> ''`).
        if a.get(i) == Some(&b'\n') {
            let mut sp = 0usize;
            while sp < 31 && a.get(i + 1 + sp) == Some(&b' ') {
                sp += 1;
            }
            if unstyled_range(&a_sp, ca, i, i + 1 + sp) {
                if b.get(j) == Some(&b' ')
                    && unstyled_range(&b_sp, cb, j, j + 1)
                    && a.get(i + 1 + sp) == b.get(j + 1)
                {
                    out.push(sp as u8);
                    i += 1 + sp;
                    j += 1;
                    continue;
                }
                if a.get(i + 1 + sp) == b.get(j) && a.get(i + 1 + sp).is_some() {
                    out.push(0x20 | sp as u8);
                    i += 1 + sp;
                    continue;
                }
            }
        }

        // 1-byte Split (`' ' -> \n + ' '×indent`) or HardSplit (`'' -> \n + ' '×indent`).
        if b.get(j) == Some(&b'\n') {
            let mut sp = 0usize;
            while sp < 31 && b.get(j + 1 + sp) == Some(&b' ') {
                sp += 1;
            }
            if unstyled_range(&b_sp, cb, j, j + 1 + sp) {
                if a.get(i) == Some(&b' ')
                    && unstyled_range(&a_sp, ca, i, i + 1)
                    && b.get(j + 1 + sp) == a.get(i + 1)
                {
                    out.push(0x40 | sp as u8);
                    i += 1;
                    j += 1 + sp;
                    continue;
                }
                if b.get(j + 1 + sp) == a.get(i) && b.get(j + 1 + sp).is_some() {
                    out.push(0x60 | sp as u8);
                    j += 1 + sp;
                    continue;
                }
            }
        }

        // Check for same-line canonical conceal/reveal (`0xF3`) or first-time extend (`0xF5`)
        // BEFORE `uniform_repeat` so trailing `...` markers aren't consumed as `0xF4` repeats.
        let oa_nl = a[i..].iter().position(|&c| c == b'\n').map_or(a.len(), |d| i + d);
        let ob_nl = b[j..].iter().position(|&c| c == b'\n').map_or(b.len(), |d| j + d);
        let li_a = a[..i].iter().filter(|&&c| c == b'\n').count();
        let li_b = b[..j].iter().filter(|&&c| c == b'\n').count();
        let ls_a = a[..i].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
        let ls_b = b[..j].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
        if li_a < old_lines.len()
            && li_b < new_lines.len()
            && (i - ls_a) == (j - ls_b)
            && a[ls_a..i] == b[ls_b..j]
            && try_encode_canonical_tail_at(&mut out, &old_lines[li_a], &new_lines[li_b], i - ls_a)
        {
            i = oa_nl;
            j = ob_nl;
            continue;
        }

        // Pure repeat insertion (`b` adds repeated char like `'─'` or `' '`).
        if let Some((ch, cnt, key)) = uniform_repeat(&b, &b_sp, cb, j) {
            let tot = cnt * ch.len();
            if a.get(i..i + ch.len()) != Some(ch)
                && (j + tot == b.len() || a.get(i) == b.get(j + tot))
            {
                emit_repeat(&mut out, false, ch, cnt, key);
                j += tot;
                continue;
            }
        }
        // Pure repeat deletion (`a` removes repeated char like `'─'` or `' '`).
        if let Some((ch, cnt, key)) = uniform_repeat(&a, &a_sp, ca, i) {
            let tot = cnt * ch.len();
            if b.get(j..j + ch.len()) != Some(ch)
                && (i + tot == a.len() || a.get(i + tot) == b.get(j))
            {
                emit_repeat(&mut out, true, ch, cnt, key);
                i += tot;
                continue;
            }
        }

        // Short diagonal resync (<= 96 B), then 16-byte word-hash resync picking closest `da + db`.
        let mut found: Option<(usize, usize)> = None;
        'diag: for d in 1..=96usize {
            for da in 0..=d {
                let db = d - da;
                if i + da <= a.len()
                    && j + db <= b.len()
                    && a_str.is_char_boundary(i + da)
                    && b_str.is_char_boundary(j + db)
                {
                    let rem = (a.len() - (i + da)).min(b.len() - (j + db)).min(8);
                    if (rem >= 6 || (i + da == a.len() && j + db == b.len()))
                        && a[i + da..i + da + rem] == b[j + db..j + db + rem]
                    {
                        found = Some((da, db));
                        break 'diag;
                    }
                }
            }
        }
        if found.is_none() {
            let mut best = usize::MAX;
            let max_da = (a.len() - i).min(32_768);
            let mut da = 0usize;
            while da < max_da && da < best && i + da + 16 <= a.len() {
                if let Some(cands) = b_index.get(&hash16(&a, i + da)) {
                    let idx = cands.partition_point(|&cb_pos| cb_pos < j);
                    for &cb_pos in &cands[idx..] {
                        let db = cb_pos - j;
                        if da + db >= best || db > 32_768 {
                            break;
                        }
                        if a[i + da..i + da + 16] == b[cb_pos..cb_pos + 16] {
                            let mut back = 0usize;
                            while back < da && back < db && a[i + da - 1 - back] == b[cb_pos - 1 - back] {
                                back += 1;
                            }
                            let (mut ra, mut rb) = (da - back, db - back);
                            while ra < da && (!a_str.is_char_boundary(i + ra) || !b_str.is_char_boundary(j + rb)) {
                                ra += 1;
                                rb += 1;
                            }
                            if a_str.is_char_boundary(i + ra) && b_str.is_char_boundary(j + rb) {
                                best = ra + rb;
                                found = Some((ra, rb));
                            }
                            break;
                        }
                    }
                }
                da += if da < 256 { 1 } else { 4 };
            }
        }
        if found.is_none() && (a.len() - i > 32_768 || b.len() - j > 32_768) {
            found = resync_large_hunk(&a_str[i..], &b_str[j..]);
        }

        let (da, db) = found.unwrap_or((a.len() - i, b.len() - j));
        let li_edit = a[..i].iter().filter(|&&c| c == b'\n').count();
        if let Some(ol) = old_lines.get(li_edit).filter(|l| l.is_concealed()) {
            let nl_in_a = a[i..i + da].contains(&b'\n');
            if !nl_in_a {
                encode_f6_tail(&mut out, false, ol);
            }
        }
        let o_sp = clip_local_spans(&a_sp, i, i + da);
        let n_sp = clip_local_spans(&b_sp, j, j + db);
        encode_f2_xor(&mut out, &a[i..i + da], &b[j..j + db], &o_sp, &n_sp);
        i += da;
        j += db;
    }

    out.push(0xff);
    out
}

/// Diff `old` (starting at `anchor` in `LOGICAL_ARENA`) against `new`, returning
/// `(at most 1 self-inverse LogicalReflowOp, genuinely new trailing appends)`.
pub fn diff_lines(
    base_line: u64,
    old: &[LineRecord],
    new: &[LineRecord],
) -> (Vec<LogicalReflowOp>, Vec<LineRecord>) {
    let split_at = split_trailing_appends(old, new);
    let reflow_new = &new[..split_at];
    let appends = new[split_at..].to_vec();

    let mut prefix = 0usize;
    while prefix < old.len()
        && prefix < reflow_new.len()
        && lines_equal(&old[prefix], &reflow_new[prefix])
    {
        prefix += 1;
    }
    if prefix == old.len() && prefix == reflow_new.len() {
        return (Vec::new(), appends);
    }
    let mut suffix = 0usize;
    while suffix < old.len() - prefix
        && suffix < reflow_new.len() - prefix
        && lines_equal(
            &old[old.len() - 1 - suffix],
            &reflow_new[reflow_new.len() - 1 - suffix],
        )
    {
        suffix += 1;
    }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &reflow_new[prefix..reflow_new.len() - suffix];
    let stream = encode_stream(old_mid, new_mid);
    let op = LogicalReflowOp {
        start_line: base_line + prefix as u64,
        old_lines: old_mid.len() as u32,
        new_lines: new_mid.len() as u32,
        old_tail_hard: old_mid.last().is_none_or(|l| l.hard_newline),
        new_tail_hard: new_mid.last().is_none_or(|l| l.hard_newline),
        stream,
    };
    (vec![op], appends)
}
