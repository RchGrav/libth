//! Multi-read / multi-beat unbraced `CSI 3 J` accumulation.
//!
//! When `CSI 3 J` arrives without `?2026h..l` sync brackets, avoid locking
//! into a new `thalt` history on the first partial read. Stream incoming lines
//! provisionally onto `anchor_slot` starting at `anchor_head` and evaluate
//! them as a 1D normalized signature (up to `1/2` of the primary buffer's cell
//! capacity) across reads/beats before deciding whether to reuse a cached
//! track or branch into a new one.

use super::logical::LineRecord;
use super::recorder::PinotRecorder;
use super::thalt::{route_staged_slots, ThaltRoute};
use super::thalt_fp::Fingerprint1D;
use super::vt::PinotVt;

#[derive(Clone, Debug)]
pub(super) struct PostEd3Accum {
    pub(super) anchor_slot: u32,
    pub(super) anchor_head: usize,
    pub(super) half_cap: usize,
}

impl PostEd3Accum {
    pub(super) fn new(anchor_slot: u32, anchor_head: usize, half_cap: usize) -> Self {
        Self {
            anchor_slot,
            anchor_head,
            half_cap: half_cap.max(64),
        }
    }
}

impl PinotVt {
    pub(super) fn try_resolve_ed3_accum(&mut self, rec: &mut PinotRecorder, at_eof: bool) {
        let Some(acc) = self.ed3_accum.as_ref() else {
            return;
        };
        if rec.active_thalt != acc.anchor_slot || rec.logical.lines.len() <= acc.anchor_head {
            if at_eof {
                self.ed3_accum = None;
            }
            return;
        }
        let staged = &rec.logical.lines[acc.anchor_head..];
        let norm_len = Fingerprint1D::normalized_len(staged);
        let ready = norm_len >= acc.half_cap;
        let can_probe_match = staged.len() >= 3;
        if !can_probe_match && !ready {
            if at_eof {
                self.ed3_accum = None;
            }
            return;
        }
        let active_slot = rec.active_thalt;
        let anchor_head = acc.anchor_head;
        let candidates = rec.resident_thalt_slots();
        let buffers: Vec<(u32, &[LineRecord], usize)> = candidates
            .into_iter()
            .map(|slot| {
                let slice = if slot == active_slot {
                    &rec.logical.lines[..anchor_head]
                } else {
                    rec.thalt_slots.get(slot as usize).map_or(&[][..], Vec::as_slice)
                };
                (slot, slice, 0)
            })
            .collect();
        match route_staged_slots(&buffers, staged, active_slot) {
            ThaltRoute::Match { slot, hunks, appends } => {
                let slot = slot as u32;
                let acc = self.ed3_accum.take().unwrap();
                let staged_owned = rec.logical.lines[acc.anchor_head..].to_vec();
                let _ = staged_owned;
                rec.logical_truncate(acc.anchor_head as u64);
                if slot != rec.active_thalt {
                    rec.switch_thalt(slot);
                }
                for hunk in hunks {
                    rec.apply_reflow(hunk);
                }
                for line in appends {
                    rec.logical_append(line);
                }
                self.cleared_lines = None;
                let new_len = rec.logical.lines.len();
                for slot_id in &mut self.row_lines {
                    if let Some(id) = *slot_id {
                        if id != super::vt_repaint::REPAINTED && id as usize >= new_len {
                            *slot_id = Some(super::vt_repaint::REPAINTED);
                        }
                    }
                }
                if self.tail_line_id.is_some() {
                    self.tail_line_id = new_len
                        .checked_sub(1)
                        .filter(|&i| {
                            !rec.logical.lines[i].hard_newline && !rec.logical.lines[i].truncated
                        })
                        .map(|i| i as u64);
                    self.tail_byte_col = self
                        .tail_line_id
                        .and_then(|id| rec.logical.lines.get(id as usize))
                        .map_or(0, |l| self.tail_byte_col.min(l.text.len()));
                }
                rec.refresh_thalt_fingerprint(self.primary.rows, self.primary.cols);
            }
            ThaltRoute::NewBuffer => {
                if ready {
                    let acc = self.ed3_accum.take().unwrap();
                    let staged_owned = rec.logical.lines[acc.anchor_head..].to_vec();
                    rec.logical_truncate(acc.anchor_head as u64);
                    let next = rec.next_thalt_slot();
                    rec.switch_thalt(next);
                    for line in staged_owned {
                        rec.logical_append(line);
                    }
                    let base = acc.anchor_head as u64;
                    self.cleared_lines = None;
                    for slot in &mut self.row_lines {
                        if let Some(id) = *slot {
                            if id != super::vt_repaint::REPAINTED {
                                *slot = (id >= base).then(|| id - base);
                            }
                        }
                    }
                    self.tail_line_id =
                        self.tail_line_id.filter(|&id| id >= base).map(|id| id - base);
                    self.tail_byte_col = self
                        .tail_line_id
                        .and_then(|id| rec.logical.lines.get(id as usize))
                        .map_or(0, |l| self.tail_byte_col.min(l.text.len()));
                    rec.refresh_thalt_fingerprint(self.primary.rows, self.primary.cols);
                } else if at_eof {
                    self.ed3_accum = None;
                }
            }
        }
    }
}

impl super::vt::Performer<'_> {
    pub(super) fn on_ed3_clear(&mut self, rows: u16, cols: u16) {
        self.vt.cleared_lines = None;
        if self.vt.active != 0 {
            return;
        }
        if self.vt.pinned_bottom {
            self.vt.publish_prefix(self.rec, self.vt.scroll_bot + 1);
            self.vt.row_lines[..=usize::from(self.vt.scroll_bot)].fill(None);
        }
        if self.vt.sync_held() {
            self.vt.ed3_accum = None;
            self.vt.repaint.on_ed3(self.vt.band_rows);
            if self.vt.repaint.drawing() {
                self.vt.walk_lines = Some(Vec::new());
                if !self.vt.pinned_bottom {
                    self.vt.row_lines.fill(None);
                }
                self.vt.tail_line_id = None;
                self.vt.tail_byte_col = 0;
                self.vt.tail_dirty_cr = false;
            }
        } else {
            if !self.vt.pinned_bottom {
                self.vt.row_lines.fill(None);
            }
            let cap = super::thalt_fp::half_buffer_cap(rows, cols);
            self.vt.ed3_accum = Some(PostEd3Accum::new(
                self.rec.active_thalt,
                self.rec.logical.len(),
                cap,
            ));
        }
    }
}
