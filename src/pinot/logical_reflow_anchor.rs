//! General application-agnostic `ED 3` scrollback anchor matching, streaming
//! multi-`?2026h` window detection, and trailing-append separation.

use super::logical::LineRecord;

const PROBE_CAP: usize = 96;
const DIV_TOKEN: u8 = 0x01;

#[inline]
pub(super) fn is_divider_line(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.chars().all(|c| matches!(c, '─' | '━' | '═' | '-' | '_'))
}

pub(super) fn push_wrap_invariant(s: &str, dst: &mut Vec<u8>, cap: usize) {
    if is_divider_line(s) {
        if dst.len() < cap {
            dst.push(DIV_TOKEN);
        }
        return;
    }
    for &b in s.as_bytes() {
        if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            dst.push(b);
            if dst.len() >= cap {
                break;
            }
        }
    }
}

fn extract_probe(lines: &[LineRecord], start: usize, cap: usize) -> (Vec<u8>, usize) {
    let (mut out, mut non_empty) = (Vec::with_capacity(cap.min(128)), 0usize);
    for l in &lines[start..] {
        if !l.truncated && !l.text.trim().is_empty() {
            non_empty += 1;
            push_wrap_invariant(&l.text, &mut out, cap);
            if out.len() >= cap {
                break;
            }
        }
    }
    (out, non_empty)
}

fn first_token_byte(s: &str) -> Option<u8> {
    if is_divider_line(s) {
        return Some(DIV_TOKEN);
    }
    s.bytes().find(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn norm_line(s: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(s.len());
    push_wrap_invariant(s, &mut v, usize::MAX);
    v
}

/// Locate the starting line index inside `old_lines` where an `ED 3` scrollback
/// replay (`new_lines`) anchors, skipping any pre-application shell output
/// (`0 .. anchor`) and tolerating single-line header badge updates (e.g. model/clock)
/// while rejecting partial viewport tail fragments.
pub(super) fn find_scrollback_anchor(
    old_lines: &[LineRecord],
    new_lines: &[LineRecord],
) -> Option<usize> {
    let nf = new_lines.iter().position(|l| !l.truncated && !l.text.trim().is_empty())?;
    let of_first = old_lines.iter().position(|l| !l.truncated && !l.text.trim().is_empty())?;
    let (probe, new_ne) = extract_probe(new_lines, nf, PROBE_CAP);
    let first_b = *probe.first()?;
    let new_head_norms: Vec<Vec<u8>> = new_lines[nf..]
        .iter()
        .filter(|l| !l.truncated && !l.text.trim().is_empty())
        .take(7)
        .map(|l| norm_line(&l.text))
        .collect();

    for cand in of_first..old_lines.len() {
        if old_lines[cand].truncated || first_token_byte(&old_lines[cand].text) != Some(first_b) {
            continue;
        }
        let (old_p, old_ne) = extract_probe(old_lines, cand, probe.len());
        if cand == of_first {
            let matched = if old_p.len() == probe.len() {
                old_p == probe
            } else {
                probe.starts_with(&old_p)
                    && (old_p.len() >= 8 || old_lines[cand].text == new_lines[nf].text)
            };
            if matched {
                return Some(cand.saturating_sub(nf));
            }
        }
        let mut line_hits = 0usize;
        let mut hit_bytes = 0usize;
        for (idx, on) in old_lines[cand..]
            .iter()
            .filter(|l| !l.truncated && !l.text.trim().is_empty())
            .take(7)
            .map(|l| norm_line(&l.text))
            .enumerate()
        {
            if idx == 0 && new_head_norms.first() != Some(&on) {
                break;
            }
            if new_head_norms.contains(&on) {
                line_hits += 1;
                hit_bytes += on.len();
            }
        }
        let strong = (probe.len() >= 48 && old_p == probe)
            || (line_hits >= 4 && hit_bytes >= 48)
            || (old_ne >= 3 && new_ne >= 3 && old_p.len() >= 24 && probe.starts_with(&old_p));
        if !strong {
            continue;
        }
        if cand == of_first {
            return Some(cand.saturating_sub(nf));
        }
        let (old_rem, _) = extract_probe(old_lines, cand, 4096);
        let (new_tot, _) = extract_probe(new_lines, nf, 4096);
        if new_tot.len() >= 512 || new_tot.len().saturating_mul(2) >= old_rem.len() {
            return Some(cand.saturating_sub(nf));
        }
    }
    // Fallback for width-responsive multi-line top banners (e.g. ASCII-art
    // headers that reformat or change height on narrow resizes): require at
    // least 2 non-empty lines in both the old and new header so a single
    // stray status line prepended to a divider never triggers a false splice.
    let body_starts: Vec<usize> = new_lines
        .iter()
        .enumerate()
        .skip(nf + 2)
        .filter(|(_, l)| !l.truncated && !l.text.trim().is_empty() && !is_divider_line(&l.text))
        .take(24)
        .map(|(i, _)| i)
        .collect();
    for nf_body in body_starts {
        let (body_probe, body_ne) = extract_probe(new_lines, nf_body, PROBE_CAP);
        if body_probe.len() < 48 || body_ne < 2 {
            continue;
        }
        let first_body_b = body_probe[0];
        let body_limit = old_lines.len();
        let new_nf_norm = norm_line(&new_lines[nf].text);
        let mut old_header_ne = 0usize;
        for cand_body in of_first..body_limit {
            if !old_lines[cand_body].truncated && !old_lines[cand_body].text.trim().is_empty() {
                if old_header_ne >= 2
                    && first_token_byte(&old_lines[cand_body].text) == Some(first_body_b)
                {
                    let (old_p, _) = extract_probe(old_lines, cand_body, body_probe.len());
                    if old_p == body_probe {
                        // Walk back across any identical body lines preceding the probe.
                        let (mut ob, mut nb) = (cand_body, nf_body);
                        let mut true_old_ne = old_header_ne;
                        while ob > of_first
                            && nb > nf
                            && !old_lines[ob - 1].truncated
                            && !new_lines[nb - 1].truncated
                            && norm_line(&old_lines[ob - 1].text)
                                == norm_line(&new_lines[nb - 1].text)
                        {
                            ob -= 1;
                            nb -= 1;
                            if !old_lines[ob].text.trim().is_empty() {
                                true_old_ne = true_old_ne.saturating_sub(1);
                            }
                        }
                        if true_old_ne < 2 {
                            return None;
                        }
                        let (old_rem, _) = extract_probe(old_lines, ob, 4096);
                        let (new_tot, _) = extract_probe(new_lines, nb, 4096);
                        if new_tot.len() >= 512 || new_tot.len().saturating_mul(2) >= old_rem.len()
                        {
                            if !new_nf_norm.is_empty() {
                                let lo = ob.saturating_sub(24).max(of_first);
                                if let Some(h) = (lo..ob).rev().find(|&idx| {
                                    if old_lines[idx].truncated {
                                        return false;
                                    }
                                    let on = norm_line(&old_lines[idx].text);
                                    !on.is_empty()
                                        && (on.starts_with(&new_nf_norm)
                                            || new_nf_norm.starts_with(&on))
                                }) {
                                    return Some(h.saturating_sub(nf));
                                }
                            }
                            return Some(ob.saturating_sub(nb).max(of_first));
                        }
                    }
                }
                old_header_ne += 1;
            }
        }
    }
    None
}

/// If `new_lines` is an initial chunk of a multi-`?2026h` streaming `ED 3` replay
/// covering only a prefix of `old_slice`, return `Some(old_end)` (`< old_slice.len()`)
/// so the remaining tail of `old_slice` stays intact for the continuation frame.
pub(super) fn find_partial_old_end(
    old_slice: &[LineRecord],
    new_lines: &[LineRecord],
) -> Option<usize> {
    if old_slice.len() < 32 || new_lines.is_empty() {
        return None;
    }
    let new_norm: usize = new_lines.iter().map(|l| norm_line(&l.text).len()).sum();
    let mut cum = 0usize;
    let mut reach_idx = None;
    for (idx, l) in old_slice.iter().enumerate() {
        if !l.truncated {
            cum += norm_line(&l.text).len();
        }
        if reach_idx.is_none() && cum >= new_norm {
            reach_idx = Some(idx + 1);
        }
    }
    if new_norm.saturating_mul(10) >= cum.saturating_mul(9) {
        return None;
    }
    let approx = reach_idx?;
    let last_new = new_lines
        .iter()
        .rev()
        .find(|l| !l.text.trim().is_empty())
        .map(|l| norm_line(&l.text));
    if let Some(target) = last_new.filter(|t| t.len() >= 6) {
        let lo = approx.saturating_sub(48);
        let hi = (approx + 48).min(old_slice.len());
        let mut best: Option<usize> = None;
        for (idx, item) in old_slice.iter().enumerate().take(hi).skip(lo) {
            if !item.truncated
                && norm_line(&item.text) == target
                && best.is_none_or(|b| idx.abs_diff(approx) < b.abs_diff(approx))
            {
                best = Some(idx + 1);
            }
        }
        if let Some(b) = best {
            return (b < old_slice.len()).then_some(b);
        }
    }
    (approx < old_slice.len()).then_some(approx)
}

/// Separate genuinely new post-resize trailing lines from the reflowed body of
/// `old_slice` so fresh appends use `BeatOp::LogicalAppend` (`0 B` in `PNUN`).
pub(super) fn split_trailing_appends(old_slice: &[LineRecord], new_lines: &[LineRecord]) -> usize {
    if old_slice.is_empty() || new_lines.len() <= 1 {
        return new_lines.len();
    }
    let mut old_norm = Vec::new();
    for l in old_slice {
        if !l.truncated {
            push_wrap_invariant(&l.text, &mut old_norm, usize::MAX);
        }
    }
    if old_norm.len() < 12 {
        return new_lines.len();
    }
    let sig = &old_norm[old_norm.len() - old_norm.len().min(48)..];
    let mut new_norm = Vec::with_capacity(old_norm.len() + 256);
    for (idx, l) in new_lines.iter().enumerate() {
        push_wrap_invariant(&l.text, &mut new_norm, usize::MAX);
        if new_norm.len() == old_norm.len() && new_norm.ends_with(sig) && idx + 1 < new_lines.len()
        {
            return idx + 1;
        }
    }
    new_lines.len()
}
