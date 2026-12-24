//! Non-destructive `ED 3` scrollback repaint walk.
//! Clears never destroy `LOGICAL_ARENA`. After a resize or `ED 3` repaint:
//! 1. Try the 3-matching-unwrapped-line seam match upward from the console end
//!    immediately above the inline band (appending only genuinely new tail lines).
//! 2. If `ED 3` replayed scrollback whose lines were word-rewrapped or width-adjusted,
//!    anchor against `LOGICAL_ARENA` (preserving any pre-app shell prefix untouched)
//!    and emit a single self-inverse `0xF1`-skip `BeatOp::LogicalReflow` delta.
//!
//! Bare `clear` with no matching repaint leaves existing history untouched.
use super::compose::rows_to_line_record;
use super::logical::LineRecord;
use super::logical_reflow::find_scrollback_anchor;
use super::thalt::{route_staged, ThaltRoute};
use super::recorder::PinotRecorder;
use super::vt::PinotVt;

/// An already displayed row for which the application supplied a different
/// line break. It has no safe logical patch target.
pub(super) const REPAINTED: u64 = u64::MAX;

#[derive(Default, Clone, Copy)]
pub(super) enum Repaint {
    #[default]
    Idle,
    /// `ED 2` arrived while `Idle`; preserves pre-clear `band_rows` if `ED 3` follows.
    ClearedIdle(Option<u16>),
    Resized(u16),
    Drawing {
        depth: u16,
        had_band: bool,
        from_idle: bool,
        saw_ed3: bool,
        hint: usize,
    },
    Ed3Prelude {
        depth: u16,
        had_band: bool,
        from_idle: bool,
        hint: usize,
    },
    Follow(u16),
}

impl Repaint {
    pub(super) fn drawing(self) -> bool {
        matches!(self, Self::Drawing { .. })
    }

    pub(super) fn on_ed2(&mut self, prior_band: Option<u16>) {
        match *self {
            Self::Resized(depth) => {
                *self = Self::Drawing {
                    depth,
                    had_band: depth > 0,
                    from_idle: false,
                    saw_ed3: false,
                    hint: 0,
                };
            }
            Self::Idle => *self = Self::ClearedIdle(prior_band),
            _ => {}
        }
    }

    pub(super) fn on_ed3(&mut self, cur_band: Option<u16>) {
        match *self {
            Self::Resized(depth) | Self::Follow(depth) => {
                *self = Self::Drawing {
                    depth,
                    had_band: depth > 0,
                    from_idle: false,
                    saw_ed3: true,
                    hint: 0,
                };
            }
            Self::Drawing {
                depth,
                had_band,
                from_idle,
                ..
            }
            | Self::Ed3Prelude {
                depth,
                had_band,
                from_idle,
                ..
            } => {
                *self = Self::Drawing {
                    depth,
                    had_band,
                    from_idle,
                    saw_ed3: true,
                    hint: 0,
                };
            }
            Self::ClearedIdle(prior) => {
                *self = Self::Drawing {
                    depth: prior.or(cur_band).unwrap_or(0),
                    had_band: prior.is_some(),
                    from_idle: true,
                    saw_ed3: true,
                    hint: 0,
                };
            }
            Self::Idle => {
                *self = Self::Drawing {
                    depth: cur_band.unwrap_or(0),
                    had_band: cur_band.is_some(),
                    from_idle: true,
                    saw_ed3: true,
                    hint: 0,
                };
            }
        }
    }

    pub(super) fn printed(&mut self) {
        if matches!(self, Self::Follow(_) | Self::ClearedIdle(_)) {
            *self = Self::Idle;
        }
    }

    pub(super) fn on_sync_top(&mut self, cur_band: Option<u16>, allow_idle: bool) {
        match *self {
            Self::Follow(depth) => {
                *self = Self::Drawing {
                    depth,
                    had_band: depth > 0,
                    from_idle: false,
                    saw_ed3: false,
                    hint: 0,
                };
            }
            Self::Ed3Prelude {
                depth,
                had_band,
                from_idle,
                hint,
            } => {
                *self = Self::Drawing {
                    depth,
                    had_band,
                    from_idle,
                    saw_ed3: true,
                    hint,
                };
            }
            Self::Idle if allow_idle && cur_band.is_some() => {
                *self = Self::Drawing {
                    depth: cur_band.unwrap_or(0),
                    had_band: true,
                    from_idle: false,
                    saw_ed3: false,
                    hint: 0,
                };
            }
            _ => {}
        }
    }
}

fn fingerprint(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl PinotVt {
    fn append_bound_lines(&mut self, rec: &mut PinotRecorder, items: Vec<(Option<(u16, u16)>, LineRecord)>) {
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

    fn arm_ed3_prelude(&mut self, floor: u16, actual_depth: u16, had_band: bool, from_idle: bool, hint: usize, keep: Option<Vec<LineRecord>>) {
        let keep_depth = if floor > 0 { floor } else { actual_depth };
        self.walk_lines = keep;
        self.repaint = Repaint::Ed3Prelude { depth: keep_depth, had_band, from_idle, hint };
    }

    pub(super) fn flush_ed3_prelude(&mut self, rec: &mut PinotRecorder) {
        let Repaint::Ed3Prelude { from_idle, .. } = self.repaint else {
            return;
        };
        self.repaint = Repaint::Idle;
        if let Some(lines) = self.walk_lines.take() {
            if from_idle {
                for line in lines {
                    rec.logical_append(line);
                }
            }
        }
    }

    pub(super) fn end_repaint(&mut self, rec: &mut PinotRecorder) {
        self.end_repaint_with(rec, false);
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn end_repaint_with(&mut self, rec: &mut PinotRecorder, closing_sync: bool) {
        if matches!(self.repaint, Repaint::ClearedIdle(_)) {
            self.repaint = Repaint::Idle;
            return;
        }
        let Repaint::Drawing {
            depth,
            had_band,
            from_idle,
            saw_ed3,
            hint,
        } = self.repaint
        else {
            return;
        };
        let walked = self.walk_lines.take();
        let walked_was_empty = walked.as_ref().is_none_or(Vec::is_empty);
        if self.active != 0 || self.pinned_bottom {
            self.repaint = Repaint::Idle;
            return;
        }
        let reach = self.redraw_reach.take();
        let _ = self.redraw_top.take();
        let pure_nl_only = !had_band && reach.is_none() && self.cursor_col == 0;
        let floor = self.chatline_floor(&rec.logical, &rec.glyphs);
        let mut actual_depth = if pure_nl_only {
            0
        } else if let Some(r) = reach {
            r
        } else if saw_ed3 && floor > 0 {
            floor
        } else {
            depth
        };
        if actual_depth > 0 || had_band {
            actual_depth = actual_depth.max(floor);
        }
        let stop = if actual_depth > 0 {
            self.band_rows = Some(actual_depth);
            let Some((s, _)) = self.band() else {
                self.repaint = Repaint::Idle;
                return;
            };
            s
        } else {
            self.band_rows = None;
            if pure_nl_only {
                self.cursor_row.min(self.primary.rows)
            } else {
                (self.max_touched_row.max(self.cursor_row) + u16::from(self.cursor_col > 0))
                    .min(self.primary.rows)
            }
        };
        self.repaint = if actual_depth > 0 {
            Repaint::Follow(actual_depth)
        } else {
            Repaint::Idle
        };
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.row_lines[stop as usize..].fill(None);

        let prior: Vec<_> = rec
            .logical
            .lines
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, l)| !l.truncated)
            .take(3)
            .map(|(id, l)| (id as u64, fingerprint(&l.text), l.text.as_str()))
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
            self.row_lines[..stop as usize].fill(Some(REPAINTED));
            lines.extend(std::iter::from_fn(&mut next_line));
            while lines
                .last()
                .is_some_and(|(_, l)| l.text.is_empty() && l.spans.is_empty())
            {
                lines.pop();
            }
            self.append_bound_lines(rec, lines.into_iter().rev().collect());
            return;
        }

        // Step A: 3-matching-unwrapped-line seam match upward from console end
        // (skipped when `hint > 0` because a multi-chunk `ED 3` replay is mid-stream).
        let mut matched: Option<usize> = None;
        if hint == 0 {
        'candidate: for i in 0..=total_candidates {
            let mut j = i;
            for &(id, hash, old) in &prior {
                let _ = id;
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
        }

        if let Some(fresh) = matched {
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
            self.append_bound_lines(rec, lines.into_iter().take(fresh).rev().collect());
            return;
        }

        // Step B: General `ED 3` scrollback anchor + resident `thalt` routing.
        if !saw_ed3 {
            if !from_idle && actual_depth > 0 {
                let used = (self.max_touched_row.max(self.cursor_row) + 1).min(self.primary.rows);
                if used > actual_depth {
                    self.prefix_dirty = true;
                    self.prefix_edited = true;
                    self.publish_prefix(rec, stop);
                }
            }
            return;
        }
        self.row_lines[..stop as usize].fill(Some(REPAINTED));
        let mut full_lines = walked.unwrap_or_default();
        let mut r = 0u16;
        while r < stop {
            let mut last = r;
            while last + 1 < stop && self.primary.wraps[last as usize] {
                last += 1;
            }
            full_lines.push(rows_to_line_record(&self.primary, &rec.glyphs, r, last, true));
            r = last + 1;
        }
        while full_lines
            .last()
            .is_some_and(|l| l.text.is_empty() && l.spans.is_empty())
        {
            full_lines.pop();
        }
        // Unmatched visible-only `?2026h` prelude frame after `ED 3`: stay armed
        // in `Ed3Prelude` for the full debounced scrollback replay frame.
        let search_base = hint.saturating_sub(256).min(rec.logical.lines.len());
        let active_slot = rec.active_thalt as usize;
        let slot_count = rec.thalt_slots.len().max(active_slot + 1);
        let buffers: Vec<(&[LineRecord], usize)> = (0..slot_count)
            .map(|i| {
                let slice = if i == active_slot {
                    rec.logical.lines.as_slice()
                } else {
                    rec.thalt_slots.get(i).map_or(&[][..], Vec::as_slice)
                };
                let base = if i == active_slot { search_base } else { 0 };
                (slice, base)
            })
            .collect();
        if closing_sync && walked_was_empty && hint == 0 {
            let has_match = buffers.iter().any(|&(lines, sb)| {
                let mut ae = lines.len();
                while ae > sb && lines[ae - 1].truncated { ae -= 1; }
                find_scrollback_anchor(&lines[sb..ae], &full_lines).is_some()
            });
            if !has_match {
                let keep = (from_idle && !full_lines.is_empty()).then_some(full_lines);
                self.arm_ed3_prelude(floor, actual_depth, had_band, from_idle, hint, keep);
                return;
            }
        }
        match route_staged(&buffers, &full_lines, active_slot) {
            ThaltRoute::Match { slot, hunks, appends } => {
                if slot != active_slot {
                    rec.switch_thalt(slot as u32);
                }
                for hunk in hunks { rec.apply_reflow(hunk); }
                for line in appends { rec.logical_append(line); }
                return;
            }
            ThaltRoute::SameSequenceUnanchored => return,
            ThaltRoute::NewBuffer => {
                if closing_sync && walked_was_empty {
                    let keep = (from_idle && hint == 0 && !full_lines.is_empty()).then_some(full_lines);
                    self.arm_ed3_prelude(floor, actual_depth, had_band, from_idle, hint, keep);
                    return;
                }
                if from_idle && full_lines.is_empty() {
                    self.band_rows = None;
                    self.repaint = Repaint::Idle;
                    return;
                }
                if !full_lines.is_empty() && (closing_sync || !walked_was_empty || had_band) {
                    let next_slot = slot_count as u32;
                    rec.switch_thalt(next_slot);
                    for line in full_lines {
                        rec.logical_append(line);
                    }
                    return;
                }
            }
        }
        if from_idle {
            for line in full_lines {
                rec.logical_append(line);
            }
        }
    }
}
