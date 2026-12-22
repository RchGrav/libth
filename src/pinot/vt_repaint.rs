//! Non-destructive `ED 3` scrollback repaint walk.
//! Clears never destroy `LOGICAL_ARENA`. After a resize repaint:
//! 1. Try the 3-matching-unwrapped-line seam match upward from the console end
//!    immediately above the inline band (appending only genuinely new tail lines).
//! 2. If `ED 3` repainted a full session whose ending lines were word-rewrapped
//!    to the new width (no 3-line tail match, matching session start), emit
//!    self-inverse `BeatOp::LogicalReflow` hunks so unchanged lines cost 0 B.
//!
//! Bare `clear` with no repaint frame leaves existing history untouched.
use super::compose::rows_to_line_record;
use super::logical::LineRecord;
use super::logical_reflow::diff_lines;
use super::recorder::PinotRecorder;
use super::vt::PinotVt;

/// An already displayed row for which the application supplied a different
/// line break. It has no safe logical patch target.
pub(super) const REPAINTED: u64 = u64::MAX;

#[derive(Default, Clone, Copy)]
pub(super) enum Repaint {
    #[default]
    Idle,
    Resized(u16),
    Drawing(u16),
    Follow(u16),
}

impl Repaint {
    pub(super) fn drawing(self) -> bool {
        matches!(self, Self::Drawing(_))
    }

    pub(super) fn clear(&mut self) {
        if let Self::Resized(depth) = *self {
            *self = Self::Drawing(depth);
        }
    }

    pub(super) fn printed(&mut self) {
        if matches!(self, Self::Follow(_)) {
            *self = Self::Idle;
        }
    }

    pub(super) fn follow(&mut self) {
        if let Self::Follow(depth) = *self {
            *self = Self::Drawing(depth);
        }
    }
}

fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn is_divider_line(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.chars().all(|c| matches!(c, '─' | '━' | '═' | '-' | '_'))
}

fn looks_like_session_start(old_lines: &[LineRecord], new_lines: &[LineRecord]) -> bool {
    let Some(old0) = old_lines.iter().find(|l| !l.text.trim().is_empty()) else {
        return false;
    };
    let Some(new0) = new_lines.iter().find(|l| !l.text.trim().is_empty()) else {
        return false;
    };
    if is_divider_line(&old0.text) && is_divider_line(&new0.text) {
        return true;
    }
    match (old0.text.split_whitespace().next(), new0.text.split_whitespace().next()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

impl PinotVt {
    pub(super) fn end_repaint(&mut self, rec: &mut PinotRecorder) {
        let walked = self.walk_lines.take();
        let Repaint::Drawing(depth) = self.repaint else {
            return;
        };
        if self.active != 0 || self.pinned_bottom {
            self.repaint = Repaint::Idle;
            return;
        }
        let actual_depth = self.redraw_reach.take().unwrap_or(depth);
        let stop = if actual_depth > 0 {
            self.band_rows = Some(actual_depth);
            let Some((s, _)) = self.band() else {
                self.repaint = Repaint::Idle;
                return;
            };
            s
        } else {
            self.band_rows = None;
            (self.max_touched_row.max(self.cursor_row) + u16::from(self.cursor_col > 0))
                .min(self.primary.rows)
        };
        self.repaint = if actual_depth > 0 {
            Repaint::Follow(actual_depth)
        } else {
            Repaint::Idle
        };
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.row_lines.fill(None);
        self.row_lines[..stop as usize].fill(Some(REPAINTED));

        let prior: Vec<_> = rec
            .logical
            .lines
            .iter()
            .rev()
            .filter(|l| !l.truncated)
            .take(3)
            .map(|l| (fingerprint(&l.text), l.text.as_str()))
            .collect();
        let walked_slice = walked.as_deref().unwrap_or(&[]);
        let total_candidates = usize::from(stop) + walked_slice.len();
        let mut lines: Vec<(Option<(u16, u16)>, LineRecord)> = Vec::new();
        let mut end = stop;
        let mut w_idx = walked_slice.len();
        let mut next_line = || {
            if end > 0 {
                let last = end;
                end -= 1;
                while end > 0 && self.primary.wraps[end as usize - 1] {
                    end -= 1;
                }
                let line = rows_to_line_record(&self.primary, &rec.glyphs, end, last - 1, true);
                return Some((Some((end, last)), line));
            }
            if w_idx > 0 {
                w_idx -= 1;
                return Some((None, walked_slice[w_idx].clone()));
            }
            None
        };

        if prior.is_empty() {
            lines.extend(std::iter::from_fn(&mut next_line));
            while lines.last().is_some_and(|(_, l)| l.text.is_empty() && l.spans.is_empty()) {
                lines.pop();
            }
            for (span, line) in lines.into_iter().rev() {
                let id = rec.logical_append(line);
                if let Some((start, last)) = span {
                    self.row_lines[start as usize..last as usize].fill(Some(id));
                }
            }
            return;
        }

        // Step A: 3-matching-unwrapped-line seam match upward from console end.
        let mut matched: Option<usize> = None;
        'candidate: for i in 0..=total_candidates {
            let mut j = i;
            for &(hash, old) in &prior {
                if j == lines.len() {
                    let Some(item) = next_line() else {
                        break 'candidate;
                    };
                    lines.push(item);
                }
                let mut text = std::borrow::Cow::Borrowed(lines[j].1.text.as_str());
                j += 1;
                if text.len() < old.len() && old.ends_with(text.as_ref()) {
                    let mut joined = text.into_owned();
                    while joined.len() < old.len() && old.ends_with(&joined) {
                        if j == lines.len() {
                            let Some(item) = next_line() else { break };
                            lines.push(item);
                        }
                        let prev = &lines[j].1.text;
                        if unicode_width::UnicodeWidthStr::width(prev.as_str())
                            != usize::from(self.primary.cols)
                        {
                            break;
                        }
                        joined.insert_str(0, prev);
                        j += 1;
                    }
                    text = std::borrow::Cow::Owned(joined);
                }
                if fingerprint(&text) != hash || text != old {
                    continue 'candidate;
                }
            }
            matched = Some(i);
            break;
        }

        if let Some(fresh) = matched {
            for (span, line) in lines.into_iter().take(fresh).rev() {
                let id = rec.logical_append(line);
                if let Some((start, last)) = span {
                    self.row_lines[start as usize..last as usize].fill(Some(id));
                }
            }
            return;
        }

        // Step B: Full-session `ED 3` word-wrap reflow fallback.
        let Some(mut full_lines) = walked else {
            return;
        };
        let mut r = 0u16;
        while r < stop {
            let mut last = r;
            while last + 1 < stop && self.primary.wraps[last as usize] {
                last += 1;
            }
            full_lines.push(rows_to_line_record(&self.primary, &rec.glyphs, r, last, true));
            r = last + 1;
        }
        while full_lines.last().is_some_and(|l| l.text.is_empty() && l.spans.is_empty()) {
            full_lines.pop();
        }
        let skip_prefix = rec
            .logical
            .lines
            .iter()
            .rposition(|l| l.truncated)
            .map_or(0, |i| i + 1);
        let old_active = &rec.logical.lines[skip_prefix..];
        if !looks_like_session_start(old_active, &full_lines) {
            return;
        }
        let (hunks, appends) = diff_lines(old_active, &full_lines);
        for mut hunk in hunks {
            hunk.start_line += skip_prefix as u64;
            rec.apply_reflow(hunk);
        }
        for line in appends {
            rec.logical_append(line);
        }
    }
}
