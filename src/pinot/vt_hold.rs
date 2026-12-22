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
            let subtick = rec.pending_subbeat_count().min(63) as u8;
            rec.capture_subbeat(subtick);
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
        if !self.sync_held() && self.clear_held {
            self.release_clear_hold(rec);
            let subtick = rec.pending_subbeat_count().min(63) as u8;
            rec.capture_subbeat(subtick);
        }
    }

    /// Resolve any pending Clear Hold or unclosed `?2026h` sync hold at EOF.
    pub fn finish(&mut self, rec: &mut PinotRecorder) {
        let had_sync = self.sync_held();
        let had_clear = self.clear_held;
        if had_sync {
            self.modes.set(mode::SYNC_UPDATE, false);
            self.sync_beats_held = 0;
        }
        if had_clear {
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
        }
        if had_sync || had_clear {
            self.flush_spatial_sync(rec);
        }
    }

    /// Handle `CSI ? 2026 h/l` synchronized update transitions.
    pub(super) fn on_sync_mode(&mut self, rec: &mut PinotRecorder, on: bool) {
        if !self.sync_held() || !on { self.redraw_reach = None; }
        if on {
            if self.max_touched_row == 0 { self.repaint.follow(); }
            if self.clear_held {
                if self.clear_drawn {
                    self.release_clear_hold(rec);
                    let subtick = rec.pending_subbeat_count().min(63) as u8;
                    rec.capture_subbeat(subtick);
                } else {
                    self.clear_held = false;
                    self.clear_beats_held = 0;
                }
            }
            self.modes.set(mode::SYNC_UPDATE, true);
            self.sync_beats_held = 0;
        } else {
            self.modes.set(mode::SYNC_UPDATE, false);
            self.sync_beats_held = 0;
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
            self.flush_spatial_sync(rec);
        }
    }

    /// A redraw completing a held clear belongs to the original change.
    /// Genuine blanks and sync releases take effect at the release boundary.
    pub(super) fn publication_beat(&mut self, rec: &mut PinotRecorder, beat: u64) -> Option<u64> {
        let redraw = self.clear_held && self.clear_drawn && self.clear_beats_held == 1;
        self.on_beat_boundary(rec).then_some(beat.saturating_sub(u64::from(redraw)))
    }

    /// Advance beat-level hold watchdogs; returns `true` when the caller may commit this beat.
    pub fn on_beat_boundary(&mut self, rec: &mut PinotRecorder) -> bool {
        if self.sync_held() {
            self.sync_beats_held = self.sync_beats_held.saturating_add(1);
            if self.sync_beats_held < 16 {
                return false;
            }
            self.modes.set(mode::SYNC_UPDATE, false);
            self.sync_beats_held = 0;
            self.clear_held = false;
            self.clear_drawn = false;
            self.clear_beats_held = 0;
            self.flush_spatial_sync(rec);
            return true;
        }
        if self.clear_held {
            self.clear_beats_held = self.clear_beats_held.saturating_add(1);
            if !self.clear_drawn && self.clear_beats_held < 2 {
                return false;
            }
            self.release_clear_hold(rec);
        }
        self.redraw_reach = None;
        true
    }
}
