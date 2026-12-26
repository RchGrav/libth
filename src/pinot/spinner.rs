//! `0 B`-steady-state temporal Spinner Glyphs stored in fixed slots of the
//! 2-keyframe `GlyphTable` (`id >= 96`).
//!
//! Tracks both:
//! 1. **Intra-beat high-speed spinners** (e.g. FreeBSD `twiddle()` at `5,400+ FPS`)
//!    with `steps_num >= 1, beat_den == 1`.
//! 2. **Cross-beat periodic cells & Larson scanners** (`2 <= K <= 32`) via
//!    `spinner_cross.rs`, preserving `1024`-interval sub-beat onset (`phase_q10`).

use super::glyphs::GlyphTable;
use super::layers::{Cell, L_GLYPH};
use super::spinner_cross::CrossCandidate;
use super::BEAT_NS;

pub use super::spinner_spec::{SpinnerSpec, MAX_PERIOD, PHASE_Q10, SPINNER_PREFIX};
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) use super::spinner_spec::shift_clip_entry;

const MAX_TRACKED_CELLS: usize = 64;
const MAX_UNLOCKED_SEQ: usize = 8192;

/// Result of feeding one width-1 cell overwrite to `SpinnerTracker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpinnerWrite {
    /// Not an active promoted spinner; handle normally.
    Normal,
    /// Matches the next frame of active spinner `id`; suppress sub-beat & damage.
    Keep(u32),
    /// Disrupted an active spinner; emit normal overwrite from `id` to new glyph.
    Disrupted,
}

#[derive(Clone, Debug)]
struct ActiveSpinner {
    id: u32,
    spec: SpinnerSpec,
    last_idx: usize,
    last_beat: u64,
    style: [u32; 5],
    beat_steps: u32,
}

#[derive(Clone, Debug)]
struct Candidate {
    seq: Vec<String>,
    style: [u32; 5],
    subbeat_mark: usize,
    locked_period: Option<usize>,
    /// Total overwrite steps observed (`frames` written after the initial frame).
    steps: u32,
    /// Whether this candidate saw another cell dirty inside its beat window.
    multi_cell: bool,
}

/// Detect the smallest repeating cycle `K` in `2..=MAX_PERIOD` covering all of `seq`.
fn detect_cycle(seq: &[String]) -> Option<usize> {
    let min_len = 6usize;
    if seq.len() < min_len {
        return None;
    }
    for k in 2..=MAX_PERIOD {
        if seq.len() < (2 * k).max(min_len) {
            continue;
        }
        if seq[..k].iter().all(|g| g == &seq[0]) {
            continue;
        }
        if seq.iter().enumerate().all(|(i, g)| g == &seq[i % k]) {
            return Some(k);
        }
    }
    None
}

/// Action produced by `SpinnerTracker` at beat commit time.
pub(super) enum BeatSpinnerAction {
    /// Keep active spinner `id` alive (touch in `GlyphTable`, `0 B` emitted).
    KeepAlive(u32),
    /// Retire stalled active spinner at `(active, row, col)` to static `text`.
    Retire { active: u8, row: u16, col: u16, text: String },
    /// Promote intra-beat candidate at `(active, row, col)` into a Spinner Glyph.
    Promote {
        active: u8,
        row: u16,
        col: u16,
        style: [u32; 5],
        spec: SpinnerSpec,
        end_phase: usize,
        subbeat_mark: usize,
        collapse_subbeats: bool,
    },
}

/// Bounded per-cell cyclic spinner detector and steady-state tracker.
#[derive(Clone, Debug, Default)]
pub(super) struct SpinnerTracker {
    active: Vec<((u8, u16, u16), ActiveSpinner)>,
    candidates: Vec<((u8, u16, u16), Candidate)>,
    pub(super) cross: Vec<((u8, u16, u16), CrossCandidate)>,
}

impl SpinnerTracker {
    #[inline]
    pub(super) fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    #[inline]
    pub(super) fn is_active(&self, key: (u8, u16, u16)) -> bool {
        self.active.iter().any(|(k, _)| *k == key)
    }

    /// True if `(active, row, col)` is an active spinner or a period-locked
    /// candidate whose next expected frame matches `(s, style)`.
    pub(super) fn matches_expected_next(
        &self,
        active: u8,
        row: u16,
        col: u16,
        s: &str,
        style: [u32; 5],
    ) -> bool {
        let key = (active, row, col);
        if let Some((_, sp)) = self.active.iter().find(|(k, _)| *k == key) {
            let next_idx = (sp.last_idx + 1) % sp.spec.frames.len();
            return style == sp.style && s == sp.spec.frames[next_idx];
        }
        if let Some((_, cand)) = self.candidates.iter().find(|(k, _)| *k == key) {
            if let Some(period) = cand.locked_period {
                return cand.style == style && s == cand.seq[(cand.steps as usize + 1) % period];
            }
        }
        false
    }

    pub(super) fn on_other_cell_write(&mut self, active: u8, row: u16, col: u16) {
        let key = (active, row, col);
        for (ck, c) in &mut self.candidates {
            if *ck != key {
                c.multi_cell = true;
            }
        }
    }

    fn record_cross_write(
        &mut self,
        key: (u8, u16, u16),
        old_s: &str,
        s: &str,
        style: [u32; 5],
        subbeat_mark: usize,
    ) {
        if let Some(pos) = self.cross.iter().position(|(k, _)| *k == key) {
            if self.cross[pos].1.style != style {
                self.cross.remove(pos);
                return;
            }
            self.cross[pos].1.note_write(subbeat_mark);
            return;
        }
        if old_s.is_empty() || old_s == s || old_s.contains(SPINNER_PREFIX) {
            return;
        }
        if self.cross.len() < MAX_TRACKED_CELLS {
            self.cross.push((key, CrossCandidate::new(old_s, style, subbeat_mark)));
        }
    }

    /// Track one width-1 character write at `(active, row, col)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_cell_write(
        &mut self,
        active: u8,
        row: u16,
        col: u16,
        old_cell: Cell,
        s: &str,
        style: [u32; 5],
        glyphs: &GlyphTable,
        subbeat_mark: usize,
    ) -> SpinnerWrite {
        let key = (active, row, col);
        if s.is_empty() || s.contains(SPINNER_PREFIX) {
            self.active.retain(|(k, _)| *k != key);
            self.candidates.retain(|(k, _)| *k != key);
            self.cross.retain(|(k, _)| *k != key);
            return SpinnerWrite::Normal;
        }
        if let Some(pos) = self.active.iter().position(|(k, _)| *k == key) {
            let sp = &mut self.active[pos].1;
            let next_idx = (sp.last_idx + 1) % sp.spec.frames.len();
            if style == sp.style && s == sp.spec.frames[next_idx] {
                sp.last_idx = next_idx;
                sp.beat_steps = sp.beat_steps.saturating_add(1);
                return SpinnerWrite::Keep(sp.id);
            }
            self.active.remove(pos);
            self.candidates.retain(|(k, _)| *k != key);
            self.cross.retain(|(k, _)| *k != key);
            return SpinnerWrite::Disrupted;
        }

        let old_style: [u32; 5] = [old_cell[1], old_cell[2], old_cell[3], old_cell[4], old_cell[5]];
        let old_s = if old_cell[L_GLYPH] != 0 {
            glyphs.resolve(old_cell[L_GLYPH])
        } else {
            ""
        };
        if old_cell[L_GLYPH] != 0
            && old_style == style
            && !old_s.is_empty()
            && !old_s.contains(SPINNER_PREFIX)
        {
            if old_s != s || self.cross.iter().any(|(k, _)| *k == key) {
                self.record_cross_write(key, old_s, s, style, subbeat_mark);
            }
        } else {
            self.cross.retain(|(k, _)| *k != key);
        }

        let Some(pos) = self.candidates.iter().position(|(k, _)| *k == key) else {
            if old_cell[L_GLYPH] == 0
                || old_style != style
                || old_s.is_empty()
                || old_s == s
                || old_s.contains(SPINNER_PREFIX)
                || self.candidates.len() >= MAX_TRACKED_CELLS
            {
                return SpinnerWrite::Normal;
            }
            self.candidates.push((
                key,
                Candidate {
                    seq: vec![old_s.to_owned(), s.to_owned()],
                    style,
                    subbeat_mark,
                    locked_period: None,
                    steps: 1,
                    multi_cell: false,
                },
            ));
            return SpinnerWrite::Normal;
        };

        let cand = &mut self.candidates[pos].1;
        if cand.style != style {
            self.candidates.remove(pos);
            return SpinnerWrite::Normal;
        }
        if let Some(period) = cand.locked_period {
            let next_step = cand.steps.saturating_add(1);
            if s == cand.seq[next_step as usize % period] {
                cand.steps = next_step;
                return SpinnerWrite::Normal;
            }
            self.candidates.remove(pos);
            return SpinnerWrite::Normal;
        }
        if cand.seq.last().is_some_and(|last| last == s) {
            return SpinnerWrite::Normal;
        }
        if cand.seq.len() >= MAX_UNLOCKED_SEQ {
            self.candidates.remove(pos);
            return SpinnerWrite::Normal;
        }
        cand.seq.push(s.to_owned());
        cand.steps = cand.steps.saturating_add(1);
        if let Some(period) = detect_cycle(&cand.seq) {
            cand.seq.truncate(period);
            cand.locked_period = Some(period);
        } else if cand.seq.len() >= 7 {
            if let Some(period) = detect_cycle(&cand.seq[1..]) {
                cand.seq.remove(0);
                cand.seq.truncate(period);
                cand.steps = cand.steps.saturating_sub(1);
                cand.locked_period = Some(period);
            }
        }
        SpinnerWrite::Normal
    }

    pub(super) fn invalidate_row_range(&mut self, active: u8, row: u16, c0: u16, c1: u16) {
        let keep = |(a, r, c): (u8, u16, u16)| !(a == active && r == row && c >= c0 && c < c1);
        self.active.retain(|e| keep(e.0));
        self.candidates.retain(|e| keep(e.0));
        self.cross.retain(|e| keep(e.0));
    }

    /// Return active spinners on `(active, row)` so callers can materialize
    /// resting static glyphs before copying into `PNLG` or clearing.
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
        self.candidates.retain(|((a, r, _), _)| !(*a == active && *r == row));
        self.cross.retain(|((a, r, _), _)| !(*a == active && *r == row));
        out
    }

    pub(super) fn clear_all(&mut self) {
        self.active.clear();
        self.candidates.clear();
        self.cross.clear();
    }

    pub(super) fn clear_candidates(&mut self) {
        self.candidates.clear();
        self.cross.clear();
    }

    pub(super) fn register_active(
        &mut self,
        key: (u8, u16, u16),
        id: u32,
        spec: SpinnerSpec,
        end_phase: usize,
        beat: u64,
        style: [u32; 5],
    ) {
        self.active.retain(|(k, _)| *k != key);
        self.cross.retain(|(k, _)| *k != key);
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
                style,
                beat_steps: 0,
            },
        ));
    }

    /// Collect end-of-beat keep-alive, retire, and intra-beat promote actions.
    pub(super) fn drain_beat_actions(&mut self, beat: u64) -> Vec<BeatSpinnerAction> {
        let mut actions = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            let sp = &mut self.active[i].1;
            let beat_end_ns = |b: u64| b.saturating_mul(BEAT_NS).saturating_add(BEAT_NS - 1);
            let exp_idx = sp.spec.index_at(beat_end_ns(beat));
            let silent_hold = sp.beat_steps == 0
                && sp.spec.steps_num <= sp.spec.beat_den
                && beat > sp.last_beat
                && ((sp.last_beat + 1)..=beat).all(|b| {
                    sp.spec.frames[sp.spec.index_at(beat_end_ns(b))] == sp.spec.frames[sp.last_idx]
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
        for ((active, row, col), cand) in self.candidates.drain(..) {
            let Some(period) = cand.locked_period else { continue; };
            if cand.steps == 0 || self.active.iter().any(|(k, _)| *k == (active, row, col)) {
                continue;
            }
            let end_phase = cand.steps as usize % period;
            let phase_q10 =
                SpinnerSpec::phase_q10_for_end(beat, cand.steps, 1, period, end_phase, 0);
            let spec = SpinnerSpec {
                steps_num: cand.steps,
                beat_den: 1,
                phase_q10,
                frames: cand.seq,
            };
            actions.push(BeatSpinnerAction::Promote {
                active,
                row,
                col,
                style: cand.style,
                spec,
                end_phase,
                subbeat_mark: cand.subbeat_mark,
                collapse_subbeats: !cand.multi_cell,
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
        let total_subbeats = self.pending_subbeats.len();
        let actions = self.spinners.drain_beat_actions(beat);
        let (cols, rows) = (self.spatial_curr.grid.cols, self.spatial_curr.grid.rows);
        for action in actions {
            match action {
                BeatSpinnerAction::KeepAlive(id) => self.glyphs.touch_id(id),
                BeatSpinnerAction::Retire { active, row, col, text } => {
                    let Some(sr) = (if active != 0 { Some(row) } else { row.checked_sub(self.last_band_top) }) else { continue; };
                    if sr >= rows || col >= cols { continue; }
                    let gid = self.glyphs.intern(&text);
                    let idx = self.spatial_curr.grid.idx(sr, col);
                    self.spatial_curr.grid.data[idx][L_GLYPH] = gid;
                    self.mark_cells(idx, idx + 1);
                    self.vt_cell_sync.push((active, row, col, gid));
                }
                BeatSpinnerAction::Promote {
                    active, row, col, style, spec, end_phase, subbeat_mark, collapse_subbeats,
                } => {
                    let Some(sr) = (if active != 0 { Some(row) } else { row.checked_sub(self.last_band_top) }) else { continue; };
                    if sr >= rows || col >= cols { continue; }
                    let idx = self.spatial_curr.grid.idx(sr, col);
                    let spinner_id = self.glyphs.intern(&spec.encode());
                    if collapse_subbeats && subbeat_mark <= self.pending_subbeats.len() {
                        let only_this = self.pending_subbeats[subbeat_mark..].iter().all(|e| {
                            decode_xor_cells(cols, rows, &e.payload).is_ok_and(|ops| {
                                !ops.is_empty() && ops.iter().all(|&(ci, _)| ci == idx)
                            })
                        });
                        if only_this {
                            let drained: Vec<_> = self.pending_subbeats.drain(subbeat_mark..).collect();
                            for step in drained.iter().rev() {
                                let _ = apply_spatial_xor(&mut self.spatial_kf.grid, &step.payload);
                            }
                        }
                    }
                    self.spatial_curr.grid.data[idx][L_GLYPH] = spinner_id;
                    self.mark_cells(idx, idx + 1);
                    self.spinners.register_active((active, row, col), spinner_id, spec, end_phase, beat, style);
                    self.vt_cell_sync.push((active, row, col, spinner_id));
                }
            }
        }
        self.apply_cross_spinner_actions(beat, total_subbeats);
    }
}
