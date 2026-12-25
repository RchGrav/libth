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
use super::thalt::{route_staged_slots, ThaltRoute};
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

impl PinotVt {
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
        if self.active != 0 {
            self.repaint = Repaint::Idle;
            return;
        }
        if self.pinned_bottom {
            let stop = (self.scroll_bot + 1).min(self.primary.rows);
            let mut full_lines = walked.unwrap_or_default();
            let mut r = 0u16;
            while r < stop {
                let mut last = r;
                while last + 1 < stop && self.primary.wraps[last as usize] { last += 1; }
                let lr = rows_to_line_record(&self.primary, &rec.glyphs, r, last, true);
                if r == 0 && full_lines.last().is_some_and(|p| !p.hard_newline) {
                    let prev = full_lines.last_mut().unwrap();
                    let base = prev.text.len() as u32;
                    prev.text.push_str(&lr.text);
                    prev.append_spans(&lr.spans, base);
                    prev.hard_newline = true;
                } else {
                    full_lines.push(lr);
                }
                r = last + 1;
            }
            while full_lines.last().is_some_and(|l| l.text.is_empty() && l.spans.is_empty()) {
                full_lines.pop();
            }
            self.repaint = Repaint::Idle;
            if saw_ed3 && !full_lines.is_empty() {
                let active_slot = rec.active_thalt;
                let buffers: Vec<(u32, &[LineRecord], usize)> = rec
                    .resident_thalt_slots()
                    .into_iter()
                    .map(|s| {
                        let sl = if s == active_slot { rec.logical.lines.as_slice() }
                        else { rec.thalt_slots.get(s as usize).map_or(&[][..], Vec::as_slice) };
                        (s, sl, 0)
                    })
                    .collect();
                match route_staged_slots(&buffers, &full_lines, active_slot) {
                    ThaltRoute::Match { slot, hunks, appends } => {
                        if slot != active_slot as usize { rec.switch_thalt(slot as u32); }
                        for hunk in hunks { rec.apply_reflow(hunk); }
                        for line in appends { rec.logical_append(line); }
                    }
                    ThaltRoute::NewBuffer => {
                        let next = rec.next_thalt_slot();
                        rec.switch_thalt(next);
                        for line in full_lines { rec.logical_append(line); }
                    }
                }
                rec.refresh_thalt_fingerprint(self.primary.rows, self.primary.cols);
            }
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
        let open_last = actual_depth == 0 && self.cursor_col > 0;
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

        let has_prior = rec.logical.lines.iter().any(|l| !l.truncated);
        let walked_slice = walked.as_deref().unwrap_or(&[]);

        if !has_prior {
            let mut lines: Vec<(Option<(u16, u16)>, LineRecord)> = Vec::new();
            let mut end = stop;
            let mut w_idx = walked_slice.len();
            while end > 0 {
                let last = end;
                end -= 1;
                while end > 0 && self.primary.wraps[end as usize - 1] {
                    end -= 1;
                }
                let hard_nl = !(open_last && last - 1 == self.cursor_row);
                let line = rows_to_line_record(&self.primary, &rec.glyphs, end, last - 1, hard_nl);
                lines.push((Some((end, last)), line));
            }
            while w_idx > 0 {
                w_idx -= 1;
                lines.push((None, walked_slice[w_idx].clone()));
            }
            self.row_lines[..stop as usize].fill(Some(REPAINTED));
            while lines
                .last()
                .is_some_and(|(_, l)| l.text.is_empty() && l.spans.is_empty())
            {
                lines.pop();
            }
            if from_idle && lines.is_empty() {
                self.band_rows = None;
                self.repaint = Repaint::Idle;
                return;
            }
            self.append_bound_lines(rec, lines.into_iter().rev().collect());
            if open_last && !rec.logical.lines.is_empty() {
                let id = rec.logical.lines.len() as u64 - 1;
                self.tail_line_id = Some(id);
                self.tail_byte_col = rec.logical.lines[id as usize].text.len();
                self.tail_dirty_cr = false;
            }
            return;
        }

        // Step A: 3-matching-unwrapped-line seam match upward from console end.
        if self.try_match_tail_seam(rec, stop, saw_ed3, walked_slice, hint, open_last) {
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
        let walked_len = full_lines.len();
        let mut vis_spans = Vec::new();
        let mut r = 0u16;
        while r < stop {
            let mut last = r;
            while last + 1 < stop && self.primary.wraps[last as usize] {
                last += 1;
            }
            let hard_nl = !(open_last && last == self.cursor_row);
            let lr = rows_to_line_record(&self.primary, &rec.glyphs, r, last, hard_nl);
            if r == 0 && full_lines.last().is_some_and(|p| !p.hard_newline) {
                let prev = full_lines.last_mut().unwrap();
                let base = prev.text.len() as u32;
                prev.text.push_str(&lr.text);
                prev.append_spans(&lr.spans, base);
                prev.hard_newline = hard_nl;
            } else {
                full_lines.push(lr);
            }
            vis_spans.push((r, last + 1));
            r = last + 1;
        }
        while full_lines
            .last()
            .is_some_and(|l| l.text.is_empty() && l.spans.is_empty())
        {
            full_lines.pop();
            if full_lines.len() >= walked_len {
                vis_spans.pop();
            }
        }
        // Unmatched visible-only `?2026h` prelude frame after `ED 3`: stay armed
        // in `Ed3Prelude` for the full debounced scrollback replay frame.
        let search_base = hint.saturating_sub(256).min(rec.logical.lines.len());
        let active_slot = rec.active_thalt;
        let buffers: Vec<(u32, &[LineRecord], usize)> = rec
            .resident_thalt_slots()
            .into_iter()
            .map(|slot| {
                let slice = if slot == active_slot {
                    rec.logical.lines.as_slice()
                } else {
                    rec.thalt_slots.get(slot as usize).map_or(&[][..], Vec::as_slice)
                };
                let base = if slot == active_slot { search_base } else { 0 };
                (slot, slice, base)
            })
            .collect();
        match route_staged_slots(&buffers, &full_lines, active_slot) {
            ThaltRoute::Match { slot, hunks, appends } => {
                if slot != active_slot as usize {
                    rec.switch_thalt(slot as u32);
                }
                for hunk in hunks { rec.apply_reflow(hunk); }
                for line in appends { rec.logical_append(line); }
                rec.refresh_thalt_fingerprint(self.primary.rows, self.primary.cols);
                self.bind_visible_logical_tail(rec, &vis_spans, stop, open_last && !vis_spans.is_empty());
                return;
            }
            ThaltRoute::NewBuffer => {
                let active_count = rec.logical.lines.iter().filter(|l| !l.truncated).count();
                let single_screen_expansion = active_count > 0
                    && active_count <= usize::from(self.primary.rows)
                    && full_lines.len() > active_count
                    && full_lines.len() >= 8;
                if closing_sync && walked_was_empty && !single_screen_expansion {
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
                    let next = rec.next_thalt_slot();
                    rec.switch_thalt(next);
                    for line in full_lines {
                        rec.logical_append(line);
                    }
                    rec.refresh_thalt_fingerprint(self.primary.rows, self.primary.cols);
                    self.bind_visible_logical_tail(rec, &vis_spans, stop, open_last && !vis_spans.is_empty());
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
