//! `0 B`-steady-state Spinner Glyphs stored in fixed slots of the 2-keyframe
//! `GlyphTable` (`id >= 96`).
//!
//! Definition string wire format:
//! `"\x1f{steps_per_beat}:{phase0}:{frame_0}\x1f{frame_1}\x1f...\x1f{frame_{K-1}}"`
//! (`2 <= K <= 16`, `steps_per_beat >= 1`, `phase0 < K`).
//!
//! During playback, the active frame is evaluated purely from absolute
//! playback time `elapsed_ns`, identically to cursor blinking:
//! `idx = (phase0 + (beat % K) * (steps_per_beat % K) + floor(rem * steps_per_beat / BEAT_NS)) % K`.

use super::glyphs::GlyphTable;
use super::layers::{Cell, L_GLYPH};
use super::BEAT_NS;

pub const SPINNER_PREFIX: char = '\x1f';
const MAX_PERIOD: usize = 16;
const MAX_TRACKED_CELLS: usize = 8;
const MAX_UNLOCKED_SEQ: usize = 8192;

/// Decoded Spinner Glyph definition living inside a `GlyphTable` slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpinnerSpec {
    pub steps_per_beat: u32,
    pub phase0: u8,
    pub frames: Vec<String>,
}

impl SpinnerSpec {
    /// Parse a raw `GlyphTable` entry into a `SpinnerSpec`, if valid.
    pub fn parse(raw: &str) -> Option<Self> {
        let body = raw.strip_prefix(SPINNER_PREFIX)?;
        let (steps_s, rest) = body.split_once(':')?;
        let (phase_s, frames_s) = rest.split_once(':')?;
        let steps_per_beat: u32 = steps_s.parse().ok()?;
        if steps_per_beat == 0 {
            return None;
        }
        let phase0: u8 = phase_s.parse().ok()?;
        let frames: Vec<String> = frames_s.split(SPINNER_PREFIX).map(str::to_owned).collect();
        if !(2..=MAX_PERIOD).contains(&frames.len())
            || usize::from(phase0) >= frames.len()
            || frames.iter().any(String::is_empty)
        {
            return None;
        }
        Some(Self {
            steps_per_beat,
            phase0,
            frames,
        })
    }

    /// Encode this `SpinnerSpec` into its canonical `GlyphTable` wire string.
    pub fn encode(&self) -> String {
        let mut out = format!("{SPINNER_PREFIX}{}:{}:", self.steps_per_beat, self.phase0);
        for (i, f) in self.frames.iter().enumerate() {
            if i > 0 {
                out.push(SPINNER_PREFIX);
            }
            out.push_str(f);
        }
        out
    }

    /// Compute `phase0` so `resolve_at((beat + 1) * BEAT_NS)` equals `frames[end_phase]`.
    pub fn phase0_for_end(beat: u64, steps_per_beat: u32, frames_len: usize, end_phase: usize) -> u8 {
        let k = frames_len as u64;
        let adv = ((beat.saturating_add(1)) % k) * (u64::from(steps_per_beat) % k) % k;
        (((end_phase as u64) % k + k - adv) % k) as u8
    }

    /// Return a re-encoded definition shifted forward by `b0` beats for clipped exports.
    pub fn shift_clip_origin(&self, b0: u64) -> String {
        let k = self.frames.len() as u64;
        let shifted = (u64::from(self.phase0) + (b0 % k) * (u64::from(self.steps_per_beat) % k)) % k;
        let next = Self {
            steps_per_beat: self.steps_per_beat,
            phase0: shifted as u8,
            frames: self.frames.clone(),
        };
        next.encode()
    }

    /// Resolve the displayed grapheme at absolute playback time `elapsed_ns`.
    #[inline]
    pub fn resolve_at(&self, elapsed_ns: u64) -> &str {
        let k = self.frames.len() as u64;
        let beat = elapsed_ns / BEAT_NS;
        let rem = elapsed_ns % BEAT_NS;
        let sub = ((u128::from(rem) * u128::from(self.steps_per_beat)) / u128::from(BEAT_NS)) as u64;
        let idx = ((u64::from(self.phase0) + (beat % k) * (u64::from(self.steps_per_beat) % k) + sub) % k) as usize;
        &self.frames[idx]
    }
}

/// If `raw` is a valid Spinner Glyph definition, shift its `phase0` by `b0` beats.
#[cfg(all(feature = "player", not(target_arch = "wasm32")))]
pub(crate) fn shift_clip_entry(raw: &str, b0: u64) -> Option<String> {
    (b0 > 0 && raw.starts_with(SPINNER_PREFIX))
        .then(|| SpinnerSpec::parse(raw).map(|sp| sp.shift_clip_origin(b0)))
        .flatten()
}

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
    frames: Vec<String>,
    last_idx: usize,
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

/// Detect the smallest repeating cycle `K` in `2..=16` covering all of `seq`.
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
    /// Promote candidate at `(active, row, col)` into a Spinner Glyph.
    Promote {
        active: u8,
        row: u16,
        col: u16,
        style: [u32; 5],
        spec: SpinnerSpec,
        frames: Vec<String>,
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
}

impl SpinnerTracker {
    #[inline]
    pub(super) fn has_active(&self) -> bool {
        !self.active.is_empty()
    }

    /// True if `(active, row, col)` is an active spinner or a period-locked
    /// candidate whose next expected frame matches `(s, style)`.
    pub(super) fn matches_expected_next(&self, active: u8, row: u16, col: u16, s: &str, style: [u32; 5]) -> bool {
        let key = (active, row, col);
        if let Some((_, sp)) = self.active.iter().find(|(k, _)| *k == key) {
            let next_idx = (sp.last_idx + 1) % sp.frames.len();
            return style == sp.style && s == sp.frames[next_idx];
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
            return SpinnerWrite::Normal;
        }
        if let Some(pos) = self.active.iter().position(|(k, _)| *k == key) {
            let sp = &mut self.active[pos].1;
            let next_idx = (sp.last_idx + 1) % sp.frames.len();
            if style == sp.style && s == sp.frames[next_idx] {
                sp.last_idx = next_idx;
                sp.beat_steps = sp.beat_steps.saturating_add(1);
                return SpinnerWrite::Keep(sp.id);
            }
            self.active.remove(pos);
            self.candidates.retain(|(k, _)| *k != key);
            return SpinnerWrite::Disrupted;
        }

        // Candidate tracking only for in-place overwrites with identical style.
        let old_style: [u32; 5] = [old_cell[1], old_cell[2], old_cell[3], old_cell[4], old_cell[5]];
        let Some(pos) = self.candidates.iter().position(|(k, _)| *k == key) else {
            if old_cell[L_GLYPH] == 0 || old_style != style {
                return SpinnerWrite::Normal;
            }
            let old_s = glyphs.resolve(old_cell[L_GLYPH]);
            if old_s.is_empty() || old_s == s || old_s.contains(SPINNER_PREFIX) {
                return SpinnerWrite::Normal;
            }
            if self.candidates.len() >= MAX_TRACKED_CELLS {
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

    /// Clear or invalidate tracked cells inside `[c0..c1)` on `(active, row)`.
    pub(super) fn invalidate_row_range(&mut self, active: u8, row: u16, c0: u16, c1: u16) {
        self.active
            .retain(|((a, r, c), _)| !(*a == active && *r == row && *c >= c0 && *c < c1));
        self.candidates
            .retain(|((a, r, c), _)| !(*a == active && *r == row && *c >= c0 && *c < c1));
    }

    /// Return any active spinners on `(active, row)` so callers can materialize
    /// their resting static glyphs before copying into `PNLG` or clearing.
    pub(super) fn take_row_active(&mut self, active: u8, row: u16) -> Vec<(u16, String)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].0 .0 == active && self.active[i].0 .1 == row {
                let ((_, _, col), sp) = self.active.remove(i);
                out.push((col, sp.frames[sp.last_idx].clone()));
            } else {
                i += 1;
            }
        }
        self.candidates
            .retain(|((a, r, _), _)| !(*a == active && *r == row));
        out
    }

    /// Shift tracked primary-screen rows up by `k` (scroll up) or down on clear.
    pub(super) fn clear_all(&mut self) {
        self.active.clear();
        self.candidates.clear();
    }

    pub(super) fn clear_candidates(&mut self) {
        self.candidates.clear();
    }

    /// Register a newly promoted active spinner cell after interning its ID.
    pub(super) fn register_active(
        &mut self,
        key: (u8, u16, u16),
        id: u32,
        frames: Vec<String>,
        end_phase: usize,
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
                frames,
                last_idx: end_phase,
                style,
                beat_steps: 0,
            },
        ));
    }

    /// Collect end-of-beat keep-alive, retire, and promote actions.
    pub(super) fn drain_beat_actions(&mut self, beat: u64) -> Vec<BeatSpinnerAction> {
        let mut actions = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].1.beat_steps > 0 {
                self.active[i].1.beat_steps = 0;
                actions.push(BeatSpinnerAction::KeepAlive(self.active[i].1.id));
                i += 1;
            } else {
                let ((active, row, col), sp) = self.active.remove(i);
                actions.push(BeatSpinnerAction::Retire {
                    active,
                    row,
                    col,
                    text: sp.frames[sp.last_idx].clone(),
                });
            }
        }
        for ((active, row, col), cand) in self.candidates.drain(..) {
            let Some(period) = cand.locked_period else {
                continue;
            };
            if cand.steps == 0 || self.active.iter().any(|(k, _)| *k == (active, row, col)) {
                continue;
            }
            let end_phase = cand.steps as usize % period;
            let phase0 = SpinnerSpec::phase0_for_end(beat, cand.steps, period, end_phase);
            let spec = SpinnerSpec {
                steps_per_beat: cand.steps,
                phase0,
                frames: cand.seq.clone(),
            };
            actions.push(BeatSpinnerAction::Promote {
                active,
                row,
                col,
                style: cand.style,
                spec,
                frames: cand.seq,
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
                    active, row, col, style, spec, frames, end_phase, subbeat_mark, collapse_subbeats,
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
                    self.spinners.register_active((active, row, col), spinner_id, frames, end_phase, style);
                    self.vt_cell_sync.push((active, row, col, spinner_id));
                }
            }
        }
    }
}
