//! `0 B`-steady-state per-cell temporal Spinner Glyphs stored in fixed slots
//! of the 2-keyframe `GlyphTable` (`id >= 96`).
//!
//! Uses a lazy `256 × 32-bit` per-cell ring buffer (`spinner_ring`) gated on
//! actual Cell-XOR damage (`old != cell`) and non-alphanumeric same-row 2nd
//! visits, using monotonic-start `16 Hz` beat boundaries. Fake damage is
//! ignored untouched. While gathering evidence (`len < 256`), the existing
//! recording pipeline runs completely unmodified.

use super::glyphs::GlyphTable;
use super::layers::{Cell, L_GLYPH};
use super::spinner_ring::CellRing;
use super::spinner_spec::is_spinner_grapheme;
use super::BEAT_NS;

pub use super::spinner_spec::{SpinnerSpec, MAX_PERIOD, RING_CAP, SPINNER_PREFIX};
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) use super::spinner_spec::shift_clip_entry;

const MAX_TRACKED_CELLS: usize = 64;

/// Result of checking a width-1 write against an already-promoted active spinner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpinnerWrite {
    Normal,
    Keep(u32),
    Disrupted,
}

#[derive(Clone, Debug)]
struct ActiveSpinner {
    id: u32,
    spec: SpinnerSpec,
    last_idx: usize,
    last_beat: u64,
    last_step_ns: u64,
    style: [u32; 5],
    beat_steps: u32,
}

#[derive(Clone, Debug)]
struct ReadyPromotion {
    spec: SpinnerSpec,
    style: [u32; 5],
    last_idx: usize,
    last_step_ns: u64,
    subbeat_mark: usize,
}

#[derive(Clone, Debug)]
struct FirstVisit {
    col: u16,
    first_gid: u32,
    first_ns: u64,
    style: [u32; 5],
    subbeat_mark: usize,
}

#[derive(Clone, Debug)]
struct RingEntry {
    col: u16,
    last_gid: u32,
    style: [u32; 5],
    subbeat_mark: usize,
    ring: Box<CellRing>,
}

pub(super) enum BeatSpinnerAction {
    KeepAlive(u32),
    Retire { active: u8, row: u16, col: u16, text: String },
    Promote {
        active: u8,
        row: u16,
        col: u16,
        style: [u32; 5],
        spec: SpinnerSpec,
        end_phase: usize,
        last_step_ns: u64,
        subbeat_mark: usize,
    },
}

/// Bounded per-cell behavioral spinner detector and steady-state tracker.
#[derive(Clone, Debug, Default)]
pub(super) struct SpinnerTracker {
    cursor_loc: Option<(u8, u16)>,
    first_visits: Vec<FirstVisit>,
    rings: Vec<RingEntry>,
    ready: Vec<((u8, u16, u16), ReadyPromotion)>,
    active: Vec<((u8, u16, u16), ActiveSpinner)>,
}

impl SpinnerTracker {
    #[inline]
    pub(super) fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    fn try_stage_ring(
        &mut self,
        key: (u8, u16, u16),
        entry: &mut RingEntry,
        glyphs: &GlyphTable,
    ) -> bool {
        if entry.ring.len < RING_CAP || self.ready.len() >= MAX_TRACKED_CELLS {
            return false;
        }
        let Some(found) = entry.ring.detect_loop(entry.last_gid) else { return false; };
        let frames: Vec<String> = found.gids.iter().map(|&g| glyphs.resolve(g).to_owned()).collect();
        if !frames.iter().all(|f| is_spinner_grapheme(f)) {
            return false;
        }
        let Some(spec) =
            SpinnerSpec::for_step_entry(found.last_ns, found.end_phase, found.dt_us, frames)
        else { return false; };
        self.ready.retain(|(k, _)| *k != key);
        self.ready.push((key, ReadyPromotion {
            spec, style: entry.style, last_idx: found.end_phase,
            last_step_ns: found.last_ns, subbeat_mark: entry.subbeat_mark,
        }));
        true
    }

    /// On cursor row/buffer change, evaluate any already-full (`>= 256`) rings
    /// and abandon all incomplete candidates without touching history.
    #[inline]
    pub(super) fn on_cursor_row(&mut self, active: u8, row: u16, glyphs: &GlyphTable) {
        let loc = (active, row);
        if self.cursor_loc == Some(loc) { return; }
        if let Some((prev_a, prev_r)) = self.cursor_loc.replace(loc) {
            for mut entry in std::mem::take(&mut self.rings) {
                if entry.ring.len >= RING_CAP {
                    self.try_stage_ring((prev_a, prev_r, entry.col), &mut entry, glyphs);
                }
            }
        }
        self.first_visits.clear();
        self.rings.clear();
    }

    /// True ONLY for an already-promoted active spinner matching the expected
    /// next frame or current frame (fake-damage no-op).
    pub(super) fn matches_expected_next(
        &self,
        active: u8,
        row: u16,
        col: u16,
        s: &str,
        style: [u32; 5],
    ) -> bool {
        let Some((_, sp)) = self.active.iter().find(|(k, _)| *k == (active, row, col)) else {
            return false;
        };
        if style != sp.style {
            return false;
        }
        let next_idx = (sp.last_idx + 1) % sp.spec.frames.len();
        s == sp.spec.frames[next_idx] || s == sp.spec.frames[sp.last_idx]
    }

    /// Check a write against an already-promoted active spinner ONLY.
    pub(super) fn check_active_write(
        &mut self,
        active: u8,
        row: u16,
        col: u16,
        s: &str,
        style: [u32; 5],
        now_ns: u64,
    ) -> SpinnerWrite {
        let key = (active, row, col);
        let Some(pos) = self.active.iter().position(|(k, _)| *k == key) else {
            return SpinnerWrite::Normal;
        };
        if s.is_empty() || s.contains(SPINNER_PREFIX) {
            self.active.remove(pos);
            self.drop_unpromoted(key);
            return SpinnerWrite::Normal;
        }
        let sp = &mut self.active[pos].1;
        if style == sp.style {
            if s == sp.spec.frames[sp.last_idx] {
                return SpinnerWrite::Keep(sp.id);
            }
            let next_idx = (sp.last_idx + 1) % sp.spec.frames.len();
            if s == sp.spec.frames[next_idx] {
                sp.last_idx = next_idx;
                sp.last_step_ns = now_ns;
                sp.beat_steps = sp.beat_steps.saturating_add(1);
                return SpinnerWrite::Keep(sp.id);
            }
        }
        self.active.remove(pos);
        self.drop_unpromoted(key);
        SpinnerWrite::Disrupted
    }

    /// Record one true Cell-XOR actual-damage transition (`old != cell`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_actual_damage(
        &mut self,
        active: u8,
        row: u16,
        col: u16,
        old_cell: Cell,
        new_gid: u32,
        s: &str,
        style: [u32; 5],
        glyphs: &GlyphTable,
        subbeat_mark: usize,
        now_ns: u64,
    ) {
        let key = (active, row, col);
        self.on_cursor_row(active, row, glyphs);
        self.ready.retain(|(k, _)| *k != key);
        let old_gid = old_cell[L_GLYPH];
        let old_style: [u32; 5] = [old_cell[1], old_cell[2], old_cell[3], old_cell[4], old_cell[5]];
        let old_s = if old_gid != 0 { glyphs.resolve(old_gid) } else { "" };
        let eligible = old_gid != 0
            && old_gid <= 0xFFFF
            && new_gid != 0
            && new_gid <= 0xFFFF
            && old_style == style
            && is_spinner_grapheme(old_s)
            && is_spinner_grapheme(s);
        if !eligible {
            self.first_visits.retain(|v| v.col != col);
            self.rings.retain(|r| r.col != col);
            return;
        }
        if let Some(pos) = self.rings.iter().position(|r| r.col == col) {
            if self.rings[pos].style != style {
                self.rings.remove(pos);
                return;
            }
            self.rings[pos].ring.push(old_gid, now_ns);
            self.rings[pos].last_gid = new_gid;
            return;
        }
        if let Some(pos) = self.first_visits.iter().position(|v| v.col == col) {
            let fv = self.first_visits.remove(pos);
            if fv.style == style && self.rings.len() < MAX_TRACKED_CELLS {
                let ring = Box::new(CellRing::new(fv.first_gid, old_gid, fv.first_ns, now_ns));
                self.rings.push(RingEntry {
                    col,
                    last_gid: new_gid,
                    style,
                    subbeat_mark: fv.subbeat_mark,
                    ring,
                });
            }
            return;
        }
        if self.first_visits.len() < MAX_TRACKED_CELLS {
            self.first_visits.push(FirstVisit {
                col,
                first_gid: old_gid,
                first_ns: now_ns,
                style,
                subbeat_mark,
            });
        }
    }

    fn drop_unpromoted(&mut self, key: (u8, u16, u16)) {
        self.ready.retain(|(k, _)| *k != key);
        if self.cursor_loc == Some((key.0, key.1)) {
            self.first_visits.retain(|v| v.col != key.2);
            self.rings.retain(|r| r.col != key.2);
        }
    }

    pub(super) fn invalidate_row_range(&mut self, active: u8, row: u16, c0: u16, c1: u16) {
        let keep = |(a, r, c): (u8, u16, u16)| !(a == active && r == row && c >= c0 && c < c1);
        self.active.retain(|e| keep(e.0));
        self.ready.retain(|e| keep(e.0));
        if self.cursor_loc == Some((active, row)) {
            self.first_visits.retain(|v| !(v.col >= c0 && v.col < c1));
            self.rings.retain(|r| !(r.col >= c0 && r.col < c1));
        }
    }

    pub(super) fn take_row_active(&mut self, active: u8, row: u16) -> Vec<(u16, String)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].0 .0 == active && self.active[i].0 .1 == row {
                let ((_, _, col), sp) = self.active.remove(i);
                out.push((col, sp.spec.frames[sp.last_idx].clone()));
            } else {
                i += 1;
            }
        }
        self.ready.retain(|((a, r, _), _)| !(*a == active && *r == row));
        if self.cursor_loc == Some((active, row)) {
            self.first_visits.clear();
            self.rings.clear();
        }
        out
    }

    pub(super) fn clear_all(&mut self) {
        self.cursor_loc = None;
        self.first_visits.clear();
        self.rings.clear();
        self.ready.clear();
        self.active.clear();
    }

    pub(super) fn clear_candidates(&mut self) {
        self.first_visits.clear();
        self.rings.clear();
        self.ready.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_active(
        &mut self,
        key: (u8, u16, u16),
        id: u32,
        spec: SpinnerSpec,
        end_phase: usize,
        beat: u64,
        last_step_ns: u64,
        style: [u32; 5],
    ) {
        self.active.retain(|(k, _)| *k != key);
        if self.active.len() >= MAX_TRACKED_CELLS {
            return;
        }
        self.active.push((
            key,
            ActiveSpinner {
                id,
                spec,
                last_idx: end_phase,
                last_beat: beat,
                last_step_ns,
                style,
                beat_steps: 0,
            },
        ));
    }

    /// Evaluate full per-cell rings at `16 Hz` beat commit, and collect
    /// keep-alive, retire, and promote actions.
    pub(super) fn drain_beat_actions(
        &mut self,
        beat: u64,
        glyphs: &GlyphTable,
    ) -> Vec<BeatSpinnerAction> {
        if let Some((ra, rr)) = self.cursor_loc {
            let mut i = 0;
            while i < self.rings.len() {
                let mut entry = self.rings.remove(i);
                if entry.ring.len >= RING_CAP
                    && self.try_stage_ring((ra, rr, entry.col), &mut entry, glyphs)
                {
                    continue;
                }
                self.rings.insert(i, entry);
                i += 1;
            }
        }
        let mut actions = Vec::new();
        let beat_mid_ns = |b: u64| b.saturating_mul(BEAT_NS).saturating_add(BEAT_NS / 2);
        let cur_mid_ns = beat_mid_ns(beat);
        let mut i = 0;
        while i < self.active.len() {
            let sp = &mut self.active[i].1;
            let dwell_ns = sp.spec.dt_us[sp.last_idx].saturating_mul(1_000);
            let exp_idx = sp.spec.index_at(cur_mid_ns);
            let silent_hold = sp.beat_steps == 0
                && dwell_ns >= BEAT_NS / 2
                && beat > sp.last_beat
                && cur_mid_ns.saturating_sub(sp.last_step_ns) <= dwell_ns.saturating_add(BEAT_NS / 2)
                && ((sp.last_beat + 1)..=beat).all(|b| {
                    sp.spec.frames[sp.spec.index_at(beat_mid_ns(b))] == sp.spec.frames[sp.last_idx]
                });
            if sp.beat_steps > 0 || silent_hold {
                if silent_hold {
                    sp.last_idx = exp_idx;
                }
                sp.beat_steps = 0;
                sp.last_beat = beat;
                actions.push(BeatSpinnerAction::KeepAlive(sp.id));
                i += 1;
            } else {
                let ((active, row, col), sp) = self.active.remove(i);
                actions.push(BeatSpinnerAction::Retire {
                    active,
                    row,
                    col,
                    text: sp.spec.frames[sp.last_idx].clone(),
                });
            }
        }
        for ((active, row, col), rp) in self.ready.drain(..) {
            if self.active.iter().any(|(k, _)| *k == (active, row, col)) {
                continue;
            }
            actions.push(BeatSpinnerAction::Promote {
                active,
                row,
                col,
                style: rp.style,
                spec: rp.spec,
                end_phase: rp.last_idx,
                last_step_ns: rp.last_step_ns,
                subbeat_mark: rp.subbeat_mark,
            });
        }
        actions
    }
}

impl super::recorder::PinotRecorder {
    pub(super) fn apply_spinner_actions(&mut self, beat: u64) {
        use super::rle::{apply_spatial_xor, decode_xor_cells};
        if self.spatial_curr.h_spatial == 0 {
            self.spinners.clear_candidates();
            return;
        }
        let actions = self.spinners.drain_beat_actions(beat, &self.glyphs);
        let (cols, rows) = (self.spatial_curr.grid.cols, self.spatial_curr.grid.rows);
        for action in actions {
            let (active, row, col, sr) = match &action {
                BeatSpinnerAction::KeepAlive(id) => {
                    self.glyphs.touch_id(*id);
                    continue;
                }
                BeatSpinnerAction::Retire { active, row, col, .. }
                | BeatSpinnerAction::Promote { active, row, col, .. } => {
                    let Some(sr) = (if *active != 0 {
                        Some(*row)
                    } else {
                        row.checked_sub(self.last_band_top)
                    }) else {
                        continue;
                    };
                    if sr >= rows || *col >= cols {
                        continue;
                    }
                    (*active, *row, *col, sr)
                }
            };
            let idx = self.spatial_curr.grid.idx(sr, col);
            match action {
                BeatSpinnerAction::KeepAlive(_) => {}
                BeatSpinnerAction::Retire { text, .. } => {
                    let gid = self.glyphs.intern(&text);
                    self.spatial_curr.grid.data[idx][L_GLYPH] = gid;
                    self.mark_cells(idx, idx + 1);
                    self.vt_cell_sync.push((active, row, col, gid));
                }
                BeatSpinnerAction::Promote {
                    style, spec, end_phase, last_step_ns, subbeat_mark, ..
                } => {
                    if subbeat_mark <= self.pending_subbeats.len() {
                        let only_this = self.pending_subbeats[subbeat_mark..].iter().all(|e| {
                            decode_xor_cells(cols, rows, &e.payload).is_ok_and(|ops| {
                                !ops.is_empty() && ops.iter().all(|&(ci, _)| ci == idx)
                            })
                        });
                        if only_this {
                            let drained: Vec<_> =
                                self.pending_subbeats.drain(subbeat_mark..).collect();
                            for step in drained.iter().rev() {
                                let _ = apply_spatial_xor(&mut self.spatial_kf.grid, &step.payload);
                            }
                        }
                    }
                    let spinner_id = self.glyphs.intern(&spec.encode());
                    self.spatial_curr.grid.data[idx][L_GLYPH] = spinner_id;
                    self.mark_cells(idx, idx + 1);
                    self.spinners.register_active(
                        (active, row, col),
                        spinner_id,
                        spec,
                        end_phase,
                        beat,
                        last_step_ns,
                        style,
                    );
                    self.vt_cell_sync.push((active, row, col, spinner_id));
                }
            }
        }
    }
}
