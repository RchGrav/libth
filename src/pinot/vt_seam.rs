//! Three-line upward seam alignment for visible prefix rows during streaming
//! inline updates (`vt_inline.rs::publish_prefix`). Handles BubbleTea frames
//! where `(2 + K)` bottom line feeds + `CUU` advance logical lines past the
//! chatbox seam by one more line than physical row-0 scrolls.

use super::compose::rows_to_line_record;
use super::logical::LineRecord;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::vt_repaint::REPAINTED;

#[inline]
fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn match_line_with_wrap(
    lines: &mut Vec<(Option<(u16, u16)>, LineRecord)>,
    next_line: &mut impl FnMut() -> Option<(Option<(u16, u16)>, LineRecord)>,
    cols: usize,
    j: &mut usize,
    old: &str,
    hash: u64,
) -> Option<bool> {
    while *j >= lines.len() {
        lines.push(next_line()?);
    }
    let mut text = std::borrow::Cow::Borrowed(lines[*j].1.text.as_str());
    *j += 1;
    if text.len() < old.len() && old.ends_with(text.as_ref()) {
        let mut joined = text.into_owned();
        while joined.len() < old.len() && old.ends_with(&joined) {
            while *j >= lines.len() {
                let Some(item) = next_line() else { break };
                lines.push(item);
            }
            if *j >= lines.len() {
                break;
            }
            let prev = &lines[*j].1.text;
            if unicode_width::UnicodeWidthStr::width(prev.as_str()) != cols {
                break;
            }
            joined.insert_str(0, prev);
            *j += 1;
        }
        text = std::borrow::Cow::Owned(joined);
    }
    Some(fingerprint(&text) == hash && text == old)
}

fn next_line_from(
    primary: &super::layers::Screen,
    glyphs: &super::glyphs::GlyphTable,
    walked: &[LineRecord],
    end: &mut u16,
    w_idx: &mut usize,
    open_last: bool,
    cursor_row: u16,
) -> Option<(Option<(u16, u16)>, LineRecord)> {
    if *end > 0 {
        let last = *end;
        *end -= 1;
        while *end > 0 && primary.wraps[*end as usize - 1] {
            *end -= 1;
        }
        let hard_nl = !(open_last && last - 1 == cursor_row);
        let line = rows_to_line_record(primary, glyphs, *end, last - 1, hard_nl);
        return Some((Some((*end, last)), line));
    }
    if *w_idx > 0 {
        *w_idx -= 1;
        return Some((None, walked[*w_idx].clone()));
    }
    None
}

impl PinotVt {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_match_tail_seam(
        &mut self,
        rec: &mut PinotRecorder,
        stop: u16,
        saw_ed3: bool,
        walked_slice: &[LineRecord],
        hint: usize,
        open_last: bool,
    ) -> bool {
        let walked_was_empty = walked_slice.is_empty();
        if hint != 0 || (saw_ed3 && !walked_was_empty) {
            return false;
        }
        let prior: Vec<(u64, u64)> = rec
            .logical
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| !l.truncated)
            .take(3)
            .map(|(id, l)| (id as u64, fingerprint(&l.text)))
            .collect();
        if prior.is_empty() {
            return false;
        }
        let total_candidates = usize::from(stop) + walked_slice.len();
        let cols = usize::from(self.primary.cols);
        let cursor_row = self.cursor_row;
        let mut lines: Vec<(Option<(u16, u16)>, LineRecord)> = Vec::new();
        let mut end = stop;
        let mut w_idx = walked_slice.len();
        let mut next_line = || {
            next_line_from(&self.primary, &rec.glyphs, walked_slice, &mut end, &mut w_idx, open_last, cursor_row)
        };
        let mut matched: Option<(usize, usize)> = None;
        'candidate: for i in 0..=total_candidates {
            let mut j = i;
            for &(id, hash) in &prior {
                let old = rec.logical.lines[id as usize].text.as_str();
                if !matches!(match_line_with_wrap(&mut lines, &mut next_line, cols, &mut j, old, hash), Some(true)) {
                    continue 'candidate;
                }
            }
            matched = Some((i, j));
            break;
        }
        let Some((fresh, mut j_above)) = matched else {
            return false;
        };
        if saw_ed3 {
            lines.extend(std::iter::from_fn(&mut next_line));
            let oldest_prior = prior.last().unwrap().0 as usize;
            let older_ids: Vec<u64> = rec.logical.lines[..oldest_prior]
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, l)| !l.truncated)
                .map(|(id, _)| id as u64)
                .collect();
            let mut older_iter = older_ids.into_iter();
            let mut all_above_match = true;
            while j_above < lines.len() {
                if lines[j_above].1.text.trim().is_empty() {
                    j_above += 1;
                    continue;
                }
                let Some(oid) = older_iter.next() else {
                    all_above_match = false;
                    break;
                };
                let old = rec.logical.lines[oid as usize].text.as_str();
                let hash = fingerprint(old);
                if !matches!(
                    match_line_with_wrap(&mut lines, &mut next_line, cols, &mut j_above, old, hash),
                    Some(true)
                ) {
                    all_above_match = false;
                    break;
                }
            }
            let exhausted_logical = older_iter.next().is_none();
            let single_slot = rec.thalt_slots.is_empty() && rec.active_thalt == 0;
            let active_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
            let top_vis_ne = lines
                .iter()
                .rev()
                .find(|(_, l)| !l.text.trim().is_empty())
                .map(|(_, l)| l.text.as_str());
            let first_log_ne = rec
                .logical
                .lines
                .iter()
                .find(|l| !l.truncated && !l.text.trim().is_empty())
                .map(|l| l.text.as_str());
            let allow = (all_above_match && (exhausted_logical || single_slot))
                || (single_slot
                    && active_count > usize::from(self.primary.rows)
                    && top_vis_ne != first_log_ne);
            if !allow {
                return false;
            }
        }
        drop(next_line);
        self.row_lines[..stop as usize].fill(Some(REPAINTED));
        if !saw_ed3 && lines.len() >= fresh + prior.len() {
            let ids: Vec<u64> = rec
                .logical
                .lines
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, l)| !l.truncated)
                .take(lines.len() - fresh)
                .map(|(id, _)| id as u64)
                .collect();
            for ((span, line), id) in lines.iter().skip(fresh).zip(ids) {
                if rec.logical.lines[id as usize].text != line.text {
                    break;
                }
                if rec.logical.lines[id as usize].spans != line.spans {
                    rec.logical_patch(id, line.clone());
                }
                if let Some((start, last)) = span {
                    self.row_lines[*start as usize..*last as usize].fill(Some(id));
                    self.row_bytes[*start as usize] = 0;
                }
            }
        }
        let to_append: Vec<_> = lines.into_iter().take(fresh).rev().collect();
        self.append_bound_lines(rec, to_append);
        true
    }

    pub(super) fn append_bound_lines(&mut self, rec: &mut PinotRecorder, items: Vec<(Option<(u16, u16)>, LineRecord)>) {
        for (span, line) in items {
            let id = rec.logical_append(line);
            if let Some((start, last)) = span {
                self.row_lines[start as usize..last as usize].fill(Some(id));
                self.row_bytes[start as usize] = 0;
                if last > start + 1 {
                    let wrapped = super::compose::wrap_line(
                        id, &rec.logical.lines[id as usize], self.primary.cols, None,
                    );
                    for (off, wr) in wrapped.iter().enumerate().take((last - start) as usize) {
                        self.row_bytes[start as usize + off] = wr.byte_start;
                    }
                }
            }
        }
    }

    pub(super) fn align_prefix_seam(&mut self, rec: &mut PinotRecorder, stop: u16) -> bool {
        if self.scroll_top != 0 || self.pinned_bottom {
            return false;
        }
        let active_ids: Vec<u64> = rec
            .logical
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| !l.truncated)
            .take(usize::from(stop))
            .map(|(i, _)| i as u64)
            .collect();
        if active_ids.len() < 3 {
            return false;
        }
        let mut vis: Vec<(u16, u16, LineRecord)> = Vec::new();
        let mut r = 0u16;
        while r < stop {
            if !self.primary.contains(r) {
                let Some(id) = self.row_lines[r as usize].filter(|&id| id != REPAINTED) else {
                    return false;
                };
                let Some(old) = rec.logical.lines.get(id as usize) else {
                    return false;
                };
                let mut end = r;
                while end + 1 < stop
                    && !self.primary.contains(end + 1)
                    && self.row_lines[end as usize + 1] == Some(id)
                {
                    end += 1;
                }
                vis.push((r, end + 1, old.clone()));
                r = end + 1;
                continue;
            }
            let mut end = r;
            while end + 1 < stop && self.primary.wraps[end as usize] {
                end += 1;
            }
            let lr = rows_to_line_record(&self.primary, &rec.glyphs, r, end, true);
            vis.push((r, end + 1, lr));
            r = end + 1;
        }
        let n = vis.len();
        if n < 3 {
            return false;
        }
        let already_aligned = vis.iter().all(|(s, e, lr)| {
            self.row_lines[*s as usize]
                .filter(|&id| {
                    id != REPAINTED
                        && self.row_lines[*s as usize..*e as usize]
                            .iter()
                            .all(|&x| x == Some(id))
                })
                .and_then(|id| rec.logical.lines.get(id as usize))
                .is_some_and(|old| old.text == lr.text)
        });
        if already_aligned {
            return false;
        }
        let mut matched_end: Option<usize> = None;
        for end_idx in (3..=n).rev() {
            if active_ids.len() < end_idx {
                continue;
            }
            let ok = (0..end_idx).all(|k| {
                let id = active_ids[k] as usize;
                vis[end_idx - 1 - k].2.text == rec.logical.lines[id].text
            });
            if ok {
                matched_end = Some(end_idx);
                break;
            }
        }
        let Some(end_idx) = matched_end else {
            return false;
        };
        for k in 0..end_idx {
            let id = active_ids[k];
            let (s, e, ref lr) = vis[end_idx - 1 - k];
            if rec.logical.lines[id as usize].spans != lr.spans {
                rec.logical_patch(id, lr.clone());
            }
            self.row_lines[s as usize..e as usize].fill(Some(id));
            self.row_bytes[s as usize] = 0;
            if e > s + 1 {
                let wrapped = super::compose::wrap_line(
                    id,
                    &rec.logical.lines[id as usize],
                    self.primary.cols,
                    None,
                );
                for (off, wr) in wrapped.iter().enumerate().take((e - s) as usize) {
                    self.row_bytes[s as usize + off] = wr.byte_start;
                }
            }
        }
        for (s, e, lr) in vis.into_iter().skip(end_idx) {
            let id = rec.logical_append(lr);
            self.row_lines[s as usize..e as usize].fill(Some(id));
            self.row_bytes[s as usize] = 0;
            if e > s + 1 {
                let wrapped = super::compose::wrap_line(
                    id,
                    &rec.logical.lines[id as usize],
                    self.primary.cols,
                    None,
                );
                for (off, wr) in wrapped.iter().enumerate().take((e - s) as usize) {
                    self.row_bytes[s as usize + off] = wr.byte_start;
                }
            }
        }
        true
    }

    pub(super) fn bind_visible_logical_tail(
        &mut self,
        rec: &PinotRecorder,
        vis_spans: &[(u16, u16)],
        stop: u16,
        set_open_tail: bool,
    ) {
        self.row_lines[..stop as usize].fill(None);
        let mut ids: Vec<u64> = rec
            .logical
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| !l.truncated)
            .take(vis_spans.len())
            .map(|(id, _)| id as u64)
            .collect();
        ids.reverse();
        if ids.len() == vis_spans.len() {
            for (&(start, end), id) in vis_spans.iter().zip(ids.iter().copied()) {
                self.row_lines[start as usize..end as usize].fill(Some(id));
                self.row_bytes[start as usize] = 0;
                if end > start + 1 {
                    let wrapped = super::compose::wrap_line(
                        id,
                        &rec.logical.lines[id as usize],
                        self.primary.cols,
                        None,
                    );
                    for (off, wr) in wrapped.iter().enumerate().take((end - start) as usize) {
                        self.row_bytes[start as usize + off] = wr.byte_start;
                    }
                }
            }
        }
        if set_open_tail {
            self.tail_line_id = ids.last().copied();
            self.tail_byte_col = ids
                .last()
                .map_or(0, |&id| rec.logical.lines[id as usize].text.len());
            self.tail_dirty_cr = false;
        }
    }
}
