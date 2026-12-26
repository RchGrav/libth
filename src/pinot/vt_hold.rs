//! Clear-screen hold, synchronized update (`?2026h..l`) nesting, and barrier
//! resolution helpers for `PinotVt` v2.0.

use super::recorder::PinotRecorder;
use super::vt::PinotVt;
use super::vt_modes::mode;

impl PinotVt {
    #[inline]
    pub fn sync_held(&self) -> bool {
        self.modes.has(mode::SYNC_UPDATE)
    }

    #[inline]
    pub fn hold_active(&self) -> bool {
        self.sync_held() || self.clear_held
    }

    #[inline]
    pub fn is_alt_screen(&self) -> bool {
        self.active != 0
    }

    /// Stage a clear-screen hold so `clear + redraw` diffs against pre-clear state.
    ///
    /// - Subordinate to an active outer `?2026h..l` synchronized update hold.
    /// - Repeated clears before any visible drawing stay in the existing bare hold
    ///   without resetting its 2-beat expiration counter.
    /// - A clear arriving after visible drawing closes the prior picture first and
    ///   captures it as a sub-beat so multiple `CSI 2 J + draw` cycles in one read
    ///   all survive.
    pub fn begin_clear_hold(&mut self, rec: &mut PinotRecorder) {
        if self.sync_held() {
            return;
        }
        if self.clear_held {
            if !self.clear_drawn {
                return;
            }
            self.release_clear_hold(rec);
            rec.capture_subbeat(super::subbeat::UNTIMED);
        }
        self.clear_held = true;
        self.clear_drawn = false;
        self.clear_beats_held = 0;
    }

    pub fn release_clear_hold(&mut self, rec: &mut PinotRecorder) {
        if !self.clear_held {
            return;
        }
        self.clear_held = false;
        self.clear_drawn = false;
        self.clear_beats_held = 0;
        self.flush_spatial_sync(rec);
    }

    /// Resolve any pending Clear Hold under the current (old) screen & geometry
    /// before applying a barrier (`on_resize`, `?1049h`, `?1049l`), preserving the
    /// resolved old-screen picture (redraw or bare blank) as a sub-beat before the
    /// barrier overwrites `spatial_curr`.
    pub(super) fn resolve_before_barrier(&mut self, rec: &mut PinotRecorder) {
        self.flush_ed3_prelude(rec);
        if self.sync_held() {
            self.modes.set(mode::SYNC_UPDATE, false);
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
            self.end_repaint_with(rec, false);
            self.flush_spatial_sync(rec);
            self.redraw_reach = None;
            self.redraw_top = None;
            rec.capture_subbeat(super::subbeat::UNTIMED);
        } else if self.clear_held {
            self.release_clear_hold(rec);
            rec.capture_subbeat(super::subbeat::UNTIMED);
        }
    }

    /// Resolve any pending Clear Hold or unclosed `?2026h` sync hold at EOF.
    pub fn finish(&mut self, rec: &mut PinotRecorder) {
        self.flush_ed3_prelude(rec);
        let had_sync = self.sync_held();
        let had_clear = self.clear_held;
        if had_sync {
            self.modes.set(mode::SYNC_UPDATE, false);
            self.end_repaint_with(rec, false);
        }
        if had_clear {
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
        }
        if had_sync || had_clear || self.pending_address {
            self.flush_spatial_sync(rec);
        }
        self.try_resolve_ed3_accum(rec, true);
        self.redraw_reach = None;
        self.redraw_top = None;
    }

    /// Handle `CSI ? 2026 h/l` synchronized update transitions.
    pub(super) fn on_sync_mode(&mut self, rec: &mut PinotRecorder, on: bool) {
        if !self.sync_held() && on {
            self.redraw_reach = None;
            self.redraw_top = None;
        }
        if on {
            use super::vt_repaint::Repaint;
            if self.ed3_accum.as_ref().is_some_and(|a| rec.logical.len() == a.anchor_head) {
                self.ed3_accum = None;
                self.repaint.on_ed3(self.band_rows);
                if self.repaint.drawing() {
                    self.walk_lines = Some(Vec::new());
                    if !self.pinned_bottom { self.row_lines.fill(None); }
                    self.tail_line_id = None;
                    self.tail_byte_col = 0;
                    self.tail_dirty_cr = false;
                }
            }
            if let Repaint::Ed3Prelude {
                depth,
                had_band,
                from_idle,
                hint,
            } = self.repaint
            {
                self.repaint = Repaint::Drawing {
                    depth,
                    had_band,
                    from_idle,
                    saw_ed3: true,
                    hint,
                };
                self.walk_lines = Some(Vec::new());
            } else if let Repaint::Follow(d) = self.repaint {
                if self.max_touched_row == 0 || self.cursor_row == 0 {
                    self.repaint = Repaint::Drawing {
                        depth: d,
                        had_band: d > 0,
                        from_idle: false,
                        saw_ed3: false,
                        hint: 0,
                    };
                    if self.walk_lines.is_none() {
                        self.walk_lines = Some(Vec::new());
                    }
                }
            }
            if self.clear_held {
                if self.clear_drawn {
                    self.release_clear_hold(rec);
                    rec.capture_subbeat(super::subbeat::UNTIMED);
                } else {
                    self.clear_held = false;
                    self.clear_beats_held = 0;
                }
            } else if self.active != 0 && rec.spatial_curr.h_spatial > 0 && rec.changed_cells.is_some() {
                self.flush_spatial_sync(rec);
                rec.capture_subbeat(super::subbeat::UNTIMED);
            }
            self.modes.set(mode::SYNC_UPDATE, true);
        } else {
            self.modes.set(mode::SYNC_UPDATE, false);
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
            self.end_repaint_with(rec, true);
            self.flush_spatial_sync(rec);
            self.redraw_reach=None;
            self.redraw_top = None;
        }
    }

    /// A redraw completing a held clear belongs to the original change.
    /// Genuine blanks and sync releases take effect at the release boundary.
    pub(super) fn publication_beat(&mut self, rec: &mut PinotRecorder, beat: u64) -> Option<u64> {
        let redraw = self.clear_held && self.clear_drawn && self.clear_beats_held == 1;
        self.on_beat_boundary(rec)
            .then_some(beat.saturating_sub(u64::from(redraw)))
    }

    /// Advance clear-hold state; returns `true` when the caller may commit this beat.
    /// DEC Mode 2026 (`?2026h`) is strictly event-driven and never times out on beats.
    pub fn on_beat_boundary(&mut self, rec: &mut PinotRecorder) -> bool {
        if self.sync_held() {
            return false;
        }
        if self.clear_held {
            self.clear_beats_held = self.clear_beats_held.saturating_add(1);
            if !self.clear_drawn && self.clear_beats_held < 2 {
                return false;
            }
            self.release_clear_hold(rec);
        }
        if self.pending_address { self.flush_spatial_sync(rec); }
        self.try_resolve_ed3_accum(rec, false);
        self.redraw_reach = None;
        self.redraw_top = None;
        true
    }
}

impl PinotVt {
    // ED2 changes the emulator immediately. Only withdraw the visible
    // transcript if the completed picture actually replaced it.
    pub(super) fn resolve_console_clear(&mut self, rec: &mut PinotRecorder) {
        let Some(ids) = self.cleared_lines.as_ref() else {
            return;
        };
        let Some(last) = ids.iter().rposition(Option::is_some) else {
            self.cleared_lines = None;
            return;
        };
        let tail = ids[last].unwrap();
        let Some(line) = rec.logical.lines.get(tail as usize) else {
            return self.withdraw_console_clear(rec);
        };
        let open = !line.hard_newline;
        let end = last + usize::from(!open);
        if self.pinned_bottom
            || end != usize::from(self.max_touched_row)
            || end != usize::from(self.cursor_row)
            || self.band_rows != Some(1)
            || (!open && self.cursor_col != 0)
        {
            return self.withdraw_console_clear(rec);
        }
        let mut edits = Vec::new();
        let mut row = 0;
        while row <= last {
            let Some(id) = ids[row] else {
                return self.withdraw_console_clear(rec);
            };
            let Some(old) = rec.logical.lines.get(id as usize) else {
                return self.withdraw_console_clear(rec);
            };
            let start = row;
            while row < last && self.primary.wraps[row] {
                row += 1;
            }
            if ids[start..=row].iter().any(|&n| n != Some(id))
                || ids.get(row + 1) == Some(&Some(id))
                || (start == 0
                    && super::compose::wrap_line(id, old, self.primary.cols, None).len() > row + 1)
            {
                return self.withdraw_console_clear(rec);
            }
            let current = super::compose::rows_to_line_record(
                &self.primary,
                &rec.glyphs,
                start as u16,
                row as u16,
                old.hard_newline,
            );
            if old.text != current.text || old.spans != current.spans {
                edits.push((id, current));
            }
            row += 1;
        }
        for (id, line) in edits {
            rec.logical_patch(id, line);
        }
        self.row_lines = self.cleared_lines.take().unwrap();
        self.band_rows = None;
        self.prefix_dirty = false;
        self.prefix_edited = false;
        self.tail_line_id = open.then_some(tail);
        self.tail_byte_col = if open {
            let text = &rec.logical.lines[tail as usize].text;
            let column = self.cursor_col as usize + usize::from(self.wrap_next);
            let mut width = 0;
            text.char_indices()
                .find_map(|(i, c)| {
                    width += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    (width > column).then_some(i)
                })
                .unwrap_or(text.len())
        } else {
            0
        };
        self.tail_dirty_cr = false;
    }

    pub(super) fn withdraw_console_clear(&mut self, rec: &mut PinotRecorder) {
        let Some(ids) = self.cleared_lines.take() else {
            return;
        };
        let Some(id) = ids
            .iter()
            .flatten()
            .copied()
            .find(|&id| id != super::vt_repaint::REPAINTED)
        else {
            return;
        };
        // A wrapped line may straddle the boundary with earlier history.
        let mut cut = id;
        if ids[0] == Some(id) {
            let visible = ids.iter().take_while(|&&slot| slot == Some(id)).count();
            let line = &rec.logical.lines[id as usize];
            let layout = super::compose::wrap_line(id, line, self.primary.cols, None);
            if layout.len() > visible {
                let end = layout[layout.len() - visible].byte_start;
                let mut past = line.clone();
                past.text.truncate(end);
                past.hard_newline = true;
                past.spans.retain(|s| s.offset < end as u32);
                for sp in &mut past.spans {
                    sp.byte_len = sp.byte_len.min(end as u32 - sp.offset);
                }
                rec.logical_patch(id, past);
                cut += 1;
            }
        }
        rec.logical_truncate(cut);
    }
}
