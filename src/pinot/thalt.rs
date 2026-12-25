//! Stage-2 `ED 3` (`CSI 3 J`) resident `thalt` buffer routing (§10.3.2).
//!
//! Compares a staged scrollback dump against every resident `thalt` buffer
//! using `FNV-1a 32-bit` hashes on line prefixes before `...` / `…` (skipping
//! blanks and horizontal dividers solely as anchor-lookup keys while keeping
//! every blank line and divider 1:1 in differential encoding):
//! - One match -> reconcile into that buffer.
//! - Multiple matches -> reconcile into the matching buffer with the lowest
//!   sequential encoded differential cost.
//! - No match -> allocate the next `thalt` buffer and keep existing ones intact.

use super::logical::LineRecord;
use super::logical_reflow::{diff_lines, find_scrollback_anchor, LogicalReflowOp};
use super::logical_reflow_anchor::is_divider_line;
use std::collections::HashMap;

const FNV32_OFFSET: u32 = 0x811c_9dc5;
const FNV32_PRIME: u32 = 0x0100_0193;
const PREFIX_CAP: usize = 12;

/// One candidate reconciliation decision against resident `thalt` buffers.
#[derive(Debug)]
pub(super) enum ThaltRoute {
    Match {
        slot: usize,
        hunks: Vec<LogicalReflowOp>,
        appends: Vec<LineRecord>,
    },
    NewBuffer,
}

#[inline]
fn fnv32_prefix(bytes: &[u8]) -> u32 {
    bytes.iter().fold(FNV32_OFFSET, |h, &b| {
        (h ^ u32::from(b)).wrapping_mul(FNV32_PRIME)
    })
}

#[inline]
fn is_box_or_divider(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| matches!(c, '─' | '━' | '═' | '-' | '_' | '│' | '┼' | '┤' | '├' | '┬' | '┴' | '┌' | '┐' | '└' | '┘'))
}

/// Extract normalized prefix bytes (before `...` / `…`, skipping leading whitespace)
/// for informative lines; returns `None` for blanks, tombstones, and dividers.
pub(super) fn line_prefix_key(line: &LineRecord) -> Option<(u32, Vec<u8>)> {
    if line.truncated {
        return None;
    }
    let trimmed = line.text.trim();
    if trimmed.is_empty() || is_divider_line(trimmed) || is_box_or_divider(trimmed) {
        return None;
    }
    let cut = trimmed
        .find("...")
        .or_else(|| trimmed.find('\u{2026}'))
        .unwrap_or(trimmed.len());
    let mut key = Vec::with_capacity(PREFIX_CAP);
    for &b in &trimmed.as_bytes()[..cut] {
        if !matches!(b, b' ' | b'\t') {
            key.push(b);
            if key.len() >= PREFIX_CAP {
                break;
            }
        }
    }
    if key.len() < 4 {
        return None;
    }
    Some((fnv32_prefix(&key), key))
}

#[inline]
fn prefix_compatible(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len());
    n > 0 && a[..n] == b[..n] && (n >= 6 || a == b)
}

fn norm_compact(s: &str) -> Vec<u8> {
    s.bytes()
        .filter(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect()
}

fn norm_before_ellipsis(s: &str) -> Vec<u8> {
    let cut = s
        .find("...")
        .or_else(|| s.find('\u{2026}'))
        .unwrap_or(s.len());
    norm_compact(&s[..cut])
}

fn align_short_to_long(
    short_keys: &[(usize, u32, Vec<u8>)],
    long_keys: &[(usize, u32, Vec<u8>)],
) -> Vec<(usize, usize)> {
    let mut l_map: HashMap<u32, Vec<(usize, Vec<u8>)>> = HashMap::new();
    for (li, lh, lk) in long_keys {
        l_map.entry(*lh).or_default().push((*li, lk.clone()));
    }
    let mut l_pos = 0usize;
    let mut pairs = Vec::with_capacity(short_keys.len());
    for (idx_k, (si, sh, sk)) in short_keys.iter().enumerate() {
        let Some(cands) = l_map.get(sh) else {
            continue;
        };
        let lo = cands.partition_point(|(li, _)| *li < l_pos);
        let Some((li, _)) = cands[lo..]
            .iter()
            .find(|(li, lk)| *li >= l_pos && prefix_compatible(sk, lk))
        else {
            continue;
        };
        let li = *li;
        if li > l_pos + 16 {
            let mut skip = false;
            for look in 1..=15 {
                let Some((_, nh, nk)) = short_keys.get(idx_k + look) else {
                    break;
                };
                if let Some(nc) = l_map.get(nh) {
                    let nlo = nc.partition_point(|(nli, _)| *nli < l_pos);
                    if nc[nlo..]
                        .iter()
                        .any(|(nli, nlk)| *nli < li && prefix_compatible(nk, nlk))
                    {
                        skip = true;
                        break;
                    }
                }
            }
            if skip {
                continue;
            }
        }
        pairs.push((*si, li));
        l_pos = li + 1;
    }
    pairs
}

/// Check whether `staged` preserves the ordered sequence of `base[anchor..]`
/// symmetrically across narrow <-> wide reflows (allowing wrapped continuations,
/// `...` ellipses, responsive top banners, and legitimate tail appends) rather
/// than an interleaved `Ctrl-O` expansion.
fn sequence_matches(
    base: &[LineRecord],
    staged: &[LineRecord],
    require_base_cov: bool,
) -> Option<usize> {
    let mut base_info: Vec<Option<(u32, Vec<u8>)>> = Vec::with_capacity(base.len());
    let mut base_keys: Vec<(usize, u32, Vec<u8>)> = Vec::new();
    for (idx, l) in base.iter().enumerate() {
        let key = line_prefix_key(l);
        if let Some((h, ref k)) = key {
            base_keys.push((idx, h, k.clone()));
        }
        base_info.push(key);
    }
    let mut staged_info: Vec<Option<(u32, Vec<u8>)>> = Vec::with_capacity(staged.len());
    let mut staged_keys: Vec<(usize, u32, Vec<u8>)> = Vec::new();
    for (sidx, l) in staged.iter().enumerate() {
        let key = line_prefix_key(l);
        if let Some((h, ref k)) = key {
            staged_keys.push((sidx, h, k.clone()));
        }
        staged_info.push(key);
    }
    if base_keys.is_empty() || staged_keys.is_empty() {
        return None;
    }
    let matched_pairs: Vec<(usize, usize)> = if base_keys.len() <= staged_keys.len() {
        align_short_to_long(&base_keys, &staged_keys)
    } else {
        align_short_to_long(&staged_keys, &base_keys)
            .into_iter()
            .map(|(si, bi)| (bi, si))
            .collect()
    };
    if matched_pairs.is_empty() {
        return None;
    }
    if (base_keys.len() >= 3 || staged_keys.len() >= 3) && matched_pairs.len() < 3 {
        return None;
    }
    let (b_first, s_first) = matched_pairs[0];
    let (b_last, _) = *matched_pairs.last().unwrap();
    // Symmetric check: lines strictly between matched pairs in either side must
    // be wrap fragments of the paired span, not interleaved `Ctrl-O` tool blocks.
    let (mut un_s, mut un_b, mut ex_s, mut ex_b) = (0usize, 0usize, 0usize, 0usize);
    let s0_pos = staged_keys.partition_point(|(si, _, _)| *si < s_first);
    un_s += s0_pos.saturating_sub(6);
    let bl_pos = base_keys.partition_point(|(bi, _, _)| *bi <= b_last);
    un_b += base_keys.len().saturating_sub(bl_pos);
    let concat_norm = |lines: &[LineRecord], lo: usize, hi: usize| -> Vec<u8> {
        let mut out = Vec::new();
        for l in &lines[lo..=hi] {
            for &b in l.text.as_bytes() {
                if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    out.push(b);
                    if out.len() >= 16_384 {
                        return out;
                    }
                }
            }
        }
        out
    };
    for pair in matched_pairs.windows(2) {
        let (b0, s0) = pair[0];
        let (b1, s1) = pair[1];
        if s1 > s0 + 1 {
            let b_span = concat_norm(base, b0, b1);
            for si in (s0 + 1)..s1 {
                if staged_info[si].is_none() {
                    continue;
                }
                let sn = norm_before_ellipsis(&staged[si].text);
                if sn.is_empty() || b_span.windows(sn.len()).any(|w| w == sn.as_slice()) {
                    ex_s += 1;
                } else {
                    un_s += 1;
                }
            }
        }
        if b1 > b0 + 1 {
            let s_span = concat_norm(staged, s0, s1);
            for bi in (b0 + 1)..b1 {
                if base_info[bi].is_none() {
                    continue;
                }
                let bn = norm_before_ellipsis(&base[bi].text);
                if bn.is_empty() || s_span.windows(bn.len()).any(|w| w == bn.as_slice()) {
                    ex_b += 1;
                } else {
                    un_b += 1;
                }
            }
        }
    }
    let cov_b = matched_pairs.len() + ex_b;
    let cov_s = matched_pairs.len() + ex_s;
    if require_base_cov {
        let pre_b = base_keys.partition_point(|(bi, _, _)| *bi < b_first);
        let tail_b = base_keys.len() - pre_b;
        if cov_b * 2 < tail_b || (tail_b * 2 < base_keys.len() && cov_b < 16) {
            return None;
        }
    }
    if cov_b * 2 < base_keys.len() && cov_s * 2 < staged_keys.len() {
        return None;
    }
    let max_u_s = ((matched_pairs.len() + ex_s) / 2).max(12);
    let max_u_b = ((matched_pairs.len() + ex_b) / 2).max(12);
    (un_s <= max_u_s && un_b <= max_u_b).then_some(b_first.saturating_sub(s_first))
}

fn encoded_cost(
    slot: usize,
    active_slot: usize,
    hunks: &[LogicalReflowOp],
    appends: &[LineRecord],
) -> usize {
    use super::logical::varint_len;
    let mut cost = if slot != active_slot {
        1 + varint_len((slot ^ active_slot) as u64)
    } else {
        0
    };
    for h in hunks {
        cost += 1
            + 1
            + varint_len(h.start_line)
            + varint_len(u64::from(h.old_lines))
            + varint_len(u64::from(h.new_lines))
            + 1
            + varint_len(h.stream.len() as u64)
            + h.stream.len();
    }
    if !appends.is_empty() {
        cost += 1 + varint_len(appends.len() as u64);
        let mut scratch = Vec::new();
        for l in appends {
            scratch.clear();
            l.encode_compact(&mut scratch);
            cost += scratch.len();
        }
    }
    cost
}

/// Route a staged `ED 3` buffer across an explicit list of resident `(slot, lines, search_base)` entries.
///
/// - For slot `0`, `find_scrollback_anchor` skips any pre-application shell prefix.
/// - Differential cost is computed **only** for buffers that pass ordered alignment.
pub(super) fn route_staged_slots(
    buffers: &[(u32, &[LineRecord], usize)],
    staged: &[LineRecord],
    active_slot: u32,
) -> ThaltRoute {
    let mut best: Option<(u32, usize, Vec<LogicalReflowOp>, Vec<LineRecord>)> = None;

    for &(slot, lines, search_base) in buffers {
        let mut active_end = lines.len();
        while active_end > search_base && lines[active_end - 1].truncated {
            active_end -= 1;
        }
        let slice = &lines[search_base..active_end];
        if slice.is_empty() {
            continue;
        }
        let rel_anchor = match find_scrollback_anchor(slice, staged) {
            Some(rel) => {
                let old_tail = &lines[search_base + rel..active_end];
                if old_tail.len() >= 12 && sequence_matches(old_tail, staged, false).is_none() {
                    continue;
                }
                rel
            }
            None => match sequence_matches(slice, staged, true) {
                Some(rel) => rel.min(slice.len()),
                None => continue,
            },
        };
        let anchor = search_base + rel_anchor;
        let old_tail = &lines[anchor..active_end];
        let (hunks, appends) = diff_lines(anchor as u64, old_tail, staged);
        let cost = encoded_cost(slot as usize, active_slot as usize, &hunks, &appends);
        let replace = match &best {
            None => true,
            Some((b_slot, b_cost, _, _)) => {
                cost < *b_cost || (cost == *b_cost && slot == active_slot && *b_slot != active_slot)
            }
        };
        if replace {
            best = Some((slot, cost, hunks, appends));
        }
    }

    match best {
        Some((slot, _, hunks, appends)) => ThaltRoute::Match { slot: slot as usize, hunks, appends },
        None => ThaltRoute::NewBuffer,
    }
}

/// Optional `"PNTH"` section encoding for `PINOT002` archives (`archive.rs`).
pub(super) fn encode_pnth(
    active_thalt: u32,
    logical: &super::logical::LogicalArena,
    alts: &[super::logical::LogicalArena],
) -> Vec<u8> {
    use super::put_varint;
    let mut out = Vec::new();
    put_varint(&mut out, u64::from(active_thalt));
    put_varint(&mut out, alts.len() as u64);
    for alt in alts {
        let raw = alt.encode();
        put_varint(&mut out, raw.len() as u64);
        out.extend_from_slice(&raw);
    }
    // Persist concealed canonical tails for slot 0 + alts so seeks reveal with 0 text bytes.
    let mut tails: Vec<(u32, u64, &LineRecord)> = Vec::new();
    for (id, l) in logical.lines.iter().enumerate() {
        if l.is_concealed() {
            tails.push((0, id as u64, l));
        }
    }
    for (ai, alt) in alts.iter().enumerate() {
        for (id, l) in alt.lines.iter().enumerate() {
            if l.is_concealed() {
                tails.push((ai as u32 + 1, id as u64, l));
            }
        }
    }
    put_varint(&mut out, tails.len() as u64);
    for (slot, id, l) in tails {
        put_varint(&mut out, u64::from(slot));
        put_varint(&mut out, id);
        put_varint(&mut out, u64::from(l.cut_len));
        put_varint(&mut out, l.canonical_tail.len() as u64);
        out.extend_from_slice(l.canonical_tail.as_bytes());
        if l.canonical_tail_spans.is_empty() {
            out.push(0);
        } else {
            out.push(1);
            LineRecord::encode_spans(&l.canonical_tail_spans, &mut out);
        }
    }
    out
}

pub(super) fn decode_pnth(
    src: &[u8],
    logical: &mut super::logical::LogicalArena,
) -> crate::Result<(u32, Vec<super::logical::LogicalArena>)> {
    use super::get_varint;
    use crate::Error;
    let mut off = 0usize;
    let (active_thalt, n) = get_varint(src).ok_or(Error::Corrupt)?; off += n;
    let active_thalt = u32::try_from(active_thalt).map_err(|_| Error::Corrupt)?;
    let (acnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
    let acnt = usize::try_from(acnt).map_err(|_| Error::Corrupt)?;
    let mut alts = Vec::with_capacity(acnt.min(16));
    for _ in 0..acnt {
        let (rlen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let rlen = usize::try_from(rlen).map_err(|_| Error::Corrupt)?;
        let slice = src.get(off..off + rlen).ok_or(Error::Corrupt)?;
        off += rlen;
        alts.push(super::logical::LogicalArena::decode(slice)?);
    }
    let (tcnt, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
    let tcnt = usize::try_from(tcnt).map_err(|_| Error::Corrupt)?;
    for _ in 0..tcnt {
        let (slot, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let (id, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let (cut_len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let (blen, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?; off += n;
        let blen = usize::try_from(blen).map_err(|_| Error::Corrupt)?;
        let tail_b = src.get(off..off + blen).ok_or(Error::Corrupt)?;
        off += blen;
        let tail = std::str::from_utf8(tail_b).map_err(|_| Error::Corrupt)?.to_owned();
        let has_sp = *src.get(off).ok_or(Error::Corrupt)?; off += 1;
        let spans = if has_sp != 0 {
            let (sp, m) = LineRecord::decode_spans(&src[off..])?;
            off += m;
            sp
        } else {
            Vec::new()
        };
        let target = if slot == 0 {
            Some(&mut *logical)
        } else {
            alts.get_mut((slot - 1) as usize)
        };
        if let Some(arena) = target {
            if let Some(line) = arena.lines.get_mut(id as usize) {
                line.cut_len = cut_len as u32;
                line.canonical_tail = tail;
                line.canonical_tail_spans = spans;
            }
        }
    }
    if off != src.len() {
        return Err(Error::Corrupt);
    }
    Ok((active_thalt, alts))
}

pub(super) fn needs_pnth(
    active_thalt: u32,
    logical: &super::logical::LogicalArena,
    alts: &[super::logical::LogicalArena],
) -> bool {
    active_thalt != 0
        || !alts.is_empty()
        || logical.lines.iter().any(LineRecord::is_concealed)
        || alts.iter().any(|a| a.lines.iter().any(LineRecord::is_concealed))
}
