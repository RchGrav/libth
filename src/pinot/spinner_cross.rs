//! Cross-beat periodic cell and Larson scanner tracking for `SpinnerTracker`.
//!
//! Tracks cells updated once per beat (or resting silently across multiple beats
//! inside an asymmetric bounce cycle), preserving each cell's relative intra-beat
//! `onset_q10` (`1/1024`-beat precision) inside `SpinnerSpec::phase_q10`.

use super::layers::L_GLYPH;
use super::spinner::{SpinnerSpec, MAX_PERIOD, SPINNER_PREFIX};

pub(super) const MAX_BEAT_HIST: usize = 64;

#[derive(Clone, Debug)]
pub(super) struct CrossCandidate {
    initial_old: String,
    pub(super) style: [u32; 5],
    beat_hist: Vec<String>,
    last_beat: Option<u64>,
    last_change_beat: u64,
    pending_sub_mark: Option<usize>,
    onset_q10: u16,
    pub(super) writes_in_beat: u32,
}

impl CrossCandidate {
    pub(super) fn new(old_s: &str, style: [u32; 5], subbeat_mark: usize) -> Self {
        Self {
            initial_old: old_s.to_owned(),
            style,
            beat_hist: Vec::new(),
            last_beat: None,
            last_change_beat: 0,
            pending_sub_mark: Some(subbeat_mark),
            onset_q10: 0,
            writes_in_beat: 1,
        }
    }

    pub(super) fn note_write(&mut self, subbeat_mark: usize) {
        self.writes_in_beat = self.writes_in_beat.saturating_add(1);
        self.pending_sub_mark.get_or_insert(subbeat_mark);
    }

    pub(super) fn commit_beat(
        &mut self,
        beat: u64,
        cur_s: String,
        total_subbeats: usize,
    ) -> Option<(SpinnerSpec, usize)> {
        if let Some(m) = self.pending_sub_mark.take() {
            self.onset_q10 = if total_subbeats > 1 {
                (((m.min(total_subbeats) + 1) * 1024) / (total_subbeats + 2)).min(1023) as u16
            } else {
                0
            };
        }
        match self.last_beat {
            None => {
                self.beat_hist.push(self.initial_old.clone());
                self.beat_hist.push(cur_s);
                self.last_beat = Some(beat);
                self.last_change_beat = beat;
            }
            Some(prev_b) => {
                if beat <= prev_b || beat - prev_b > (MAX_PERIOD as u64) * 2 {
                    return None;
                }
                let fill = self.beat_hist.last().cloned().unwrap_or_default();
                for _ in (prev_b + 1)..beat {
                    self.beat_hist.push(fill.clone());
                }
                if self.beat_hist.last().is_some_and(|p| p != &cur_s) || self.writes_in_beat > 0 {
                    self.last_change_beat = beat;
                }
                self.beat_hist.push(cur_s);
                self.last_beat = Some(beat);
                if self.beat_hist.len() > MAX_BEAT_HIST {
                    let drop_n = self.beat_hist.len() - MAX_BEAT_HIST;
                    self.beat_hist.drain(..drop_n);
                }
            }
        }
        self.writes_in_beat = 0;
        let (period, start) = detect_tail_cycle(&self.beat_hist)?;
        if beat.saturating_sub(self.last_change_beat) >= period as u64 {
            return None;
        }
        let tail = &self.beat_hist[start..];
        let frames = tail[..period].to_vec();
        let end_phase = (tail.len() - 1) % period;
        let phase_q10 =
            SpinnerSpec::phase_q10_for_end(beat, 1, 1, period, end_phase, self.onset_q10);
        Some((
            SpinnerSpec {
                steps_num: 1,
                beat_den: 1,
                phase_q10,
                frames,
            },
            end_phase,
        ))
    }

    pub(super) fn stale_at(&self, beat: u64) -> bool {
        self.last_beat
            .is_some_and(|prev_b| beat <= prev_b || beat - prev_b > (MAX_PERIOD as u64) * 2)
    }
}

/// Detect the smallest repeating cycle `K` in `2..=MAX_PERIOD` over the suffix
/// of `hist`, tolerating any lead-in before the wave started. Cross-beat cycles
/// require at least `max(2 * K, 12)` beats so asymmetric double-pulse cells
/// (e.g. inner cells of a bouncing Larson scanner) never falsely lock early.
fn detect_tail_cycle(hist: &[String]) -> Option<(usize, usize)> {
    let n = hist.len();
    for k in 2..=MAX_PERIOD {
        if n < (2 * k).max(12) {
            continue;
        }
        let mut start = n - k;
        while start > 0 && hist[start - 1] == hist[start - 1 + k] {
            start -= 1;
        }
        let run_len = n - start;
        let need = if start == 0 {
            (2 * k).max(12)
        } else {
            (3 * k).max(12)
        };
        if run_len < need {
            continue;
        }
        let tail = &hist[start..];
        if tail[..k].iter().all(|g| g == &tail[0]) {
            continue;
        }
        return Some((k, start));
    }
    None
}

impl super::recorder::PinotRecorder {
    pub(super) fn apply_cross_spinner_actions(&mut self, beat: u64, total_subbeats: usize) {
        let (cols, rows) = (self.spatial_curr.grid.cols, self.spatial_curr.grid.rows);
        let mut i = 0;
        while i < self.spinners.cross.len() {
            let key @ (active, row, col) = self.spinners.cross[i].0;
            if self.spinners.is_active(key)
                || self.spinners.cross[i].1.writes_in_beat > 4
                || self.spinners.cross[i].1.stale_at(beat)
            {
                self.spinners.cross.remove(i);
                continue;
            }
            let Some(sr) = (if active != 0 {
                Some(row)
            } else {
                row.checked_sub(self.last_band_top)
            }) else {
                self.spinners.cross.remove(i);
                continue;
            };
            if sr >= rows || col >= cols {
                self.spinners.cross.remove(i);
                continue;
            }
            let idx = self.spatial_curr.grid.idx(sr, col);
            let cell = self.spatial_curr.grid.data[idx];
            let style = [cell[1], cell[2], cell[3], cell[4], cell[5]];
            if cell[L_GLYPH] == 0 || style != self.spinners.cross[i].1.style {
                self.spinners.cross.remove(i);
                continue;
            }
            let cur_s = self.glyphs.resolve(cell[L_GLYPH]).to_owned();
            if cur_s.is_empty() || cur_s.contains(SPINNER_PREFIX) {
                self.spinners.cross.remove(i);
                continue;
            }
            if let Some((spec, end_phase)) =
                self.spinners.cross[i].1.commit_beat(beat, cur_s, total_subbeats)
            {
                let spinner_id = self.glyphs.intern(&spec.encode());
                self.spatial_curr.grid.data[idx][L_GLYPH] = spinner_id;
                self.mark_cells(idx, idx + 1);
                self.spinners
                    .register_active(key, spinner_id, spec, end_phase, beat, style);
                self.vt_cell_sync.push((active, row, col, spinner_id));
                continue;
            }
            i += 1;
        }
    }
}
