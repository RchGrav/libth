//! Exhaustive Format 6 recording verifier for `v6_stress`.
//!
//! Checks forward seeks, reverse `Note`-undo seeks, sub-beat spread atomicity,
//! `ScrollIndex` coverage, terminal `History::wheel` + `History::overlay`
//! history reconstruction, and fixed-screen replay.

use std::path::Path;

use super::grid::{BeatExpectation, VCell};
use th::rec::file::Recording;
use th::rec::frame::Frame;
use th::rec::playhead::Playhead;
use th::rec::regions::History;
use th::state::State;
use th::{Result, BEAT_NS};

#[derive(Default, Debug)]
pub struct StressReport {
    pub total_beats: usize,
    pub file_bytes: u64,
    pub chunks_count: usize,
    pub displacements: Vec<(u64, u16, u16, i32)>,
    pub forward_mismatches: usize,
    pub reverse_mismatches: usize,
    pub spread_tears: usize,
    pub wheel_checks: usize,
    pub wheel_mismatches: Vec<String>,
    pub overlay_mismatches: usize,
}

impl StressReport {
    pub fn all_clean(&self) -> bool {
        self.forward_mismatches == 0
            && self.reverse_mismatches == 0
            && self.spread_tears == 0
            && self.wheel_mismatches.is_empty()
            && self.overlay_mismatches == 0
    }
}

pub fn verify_recording(path: &Path, expectations: &[BeatExpectation]) -> Result<StressReport> {
    let file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut rec = Recording::open(path)?;
    let chunks_count = rec.chunks().len();
    let mut displacements = Vec::new();
    let starts: Vec<u64> = rec.chunks().iter().map(|e| e.start_ns).collect();
    for s in starts {
        let raw = rec.record(s)?;
        let (c, _) = th::rec::chunk::Chunk::parse(&raw)?;
        displacements.extend(
            c.scrolls()
                .iter()
                .filter(|e| e.k != 0)
                .map(|e| (e.time_ns, e.top, e.bottom, e.k)),
        );
    }

    let mut rep = StressReport {
        total_beats: expectations.len(),
        file_bytes,
        chunks_count,
        displacements,
        ..Default::default()
    };

    // 1. Forward playback beat-by-beat
    let mut ph = Playhead::default();
    for exp in expectations {
        let frame = ph.seek(&mut rec, exp.time_ns, false)?;
        if !frame_matches_expectation(&rec, frame, exp) {
            rep.forward_mismatches += 1;
        }
    }

    // 2. Reverse playback beat-by-beat (exercises Note undo stack)
    for exp in expectations.iter().rev() {
        let frame = ph.seek(&mut rec, exp.time_ns, false)?;
        if !frame_matches_expectation(&rec, frame, exp) {
            rep.reverse_mismatches += 1;
        }
    }

    // 3. Sub-beat spread atomicity: inside a beat with a single OP_ONE change,
    // any fraction [0.1, 0.5, 0.9] must match either the previous beat or this beat (never torn!).
    for pair in expectations.windows(2) {
        let prev = &pair[0];
        let curr = &pair[1];
        if prev.rows != curr.rows || prev.cols != curr.cols {
            continue;
        }
        for num in [1u64, 4, 8] {
            let t = curr.time_ns + (BEAT_NS * num / 10);
            let f = ph.seek(&mut rec, t, true)?;
            let matches_prev = frame_matches_expectation(&rec, f, prev);
            let matches_curr = frame_matches_expectation(&rec, f, curr);
            if !matches_prev && !matches_curr {
                rep.spread_tears += 1;
            }
        }
    }

    // Every part of a fixed application must remain in the same frame.
    for (bi, exp) in expectations.iter().enumerate() {
        if exp.wheel_checks.is_empty() {
            continue;
        }
        ph.seek(&mut rec, exp.time_ns, false)?;
        let base_state = frame_to_state(&mut rec, &ph, exp.time_ns, exp.rows, exp.cols)?;

        for (rect, want_evicted) in &exp.wheel_checks {
            rep.wheel_checks += 1;
            let mut history = History::default();
            history.select(&mut rec, &ph)?;

            let mid_r = (rect.top + rect.bottom) / 2;
            let mid_c = (rect.left + rect.right) / 2;

            let count = want_evicted.len();
            let mut up = 0usize;
            for delta in [1, -1, count as i32 + 50] {
                let next = up.saturating_add_signed(delta as isize).min(count);
                let moved = history.wheel(&mut rec, &ph, mid_r, mid_c, delta)?;
                if history.terminal() != exp.terminal
                    || moved != (next != up)
                    || history.scrollbar() != (count, next)
                {
                    rep.wheel_mismatches.push(format!(
                        "beat#{bi} ({}) wheel at row {mid_r} col {mid_c} expected {next}/{count}, got {:?}",
                        exp.label,history.scrollbar()
                    ));
                }
                up = next;
                let mut composed = base_state.clone();
                history.overlay(&mut rec, &ph, &mut composed)?;
                for r in 0..u32::from(exp.rows) {
                    if (r as usize) < up {
                        let expected = &want_evicted[count - up + r as usize];
                        let mut text = Vec::new();
                        for c in 0..u32::from(exp.cols) {
                            let cell = composed.cell(0, r, c)?;
                            if cell.role == th::cell::ROLE_EMPTY {
                                text.push(b' ');
                            } else {
                                text.extend_from_slice(&cell.text);
                            }
                        }
                        if String::from_utf8_lossy(&text).trim_end() != expected.trim_end() {
                            rep.wheel_mismatches.push(format!(
                                "beat#{bi} ({}) row {r} expected {expected}, got {}",
                                exp.label,
                                String::from_utf8_lossy(&text)
                            ));
                        }
                    } else {
                        for c in 0..u32::from(exp.cols) {
                            if composed.cell(0, r, c)? != base_state.cell(0, r - up as u32, c)? {
                                rep.overlay_mismatches += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(rep)
}

fn frame_to_state(
    rec: &mut Recording,
    ph: &Playhead,
    time_ns: u64,
    rows: u16,
    cols: u16,
) -> Result<State> {
    let f = ph.frame().ok_or(th::Error::NotFound)?.clone();
    let _ = rec.glyphs_at(time_ns)?;
    let mut st = State::new(u32::from(cols), u32::from(rows))?;
    st.set_active_buffer(0)?;
    let s = usize::from(f.active);
    for r in 0..rows {
        for c in 0..cols {
            let i = f.index(r, c);
            let cell = f.screens[s].cell(i);
            let prev = (c > 0).then(|| f.screens[s].cell(i - 1));
            let text = rec.text(cell[0]).unwrap_or(&[]).to_vec();
            let width = if (cell[3] >> 12) & 3 == 2 { 2 } else { 1 };
            let sc = if !text.is_empty() {
                th::cell::Cell {
                    role: th::cell::ROLE_LEADING,
                    width,
                    meaningful: true,
                    style: style_from_raw(&cell),
                    text,
                }
            } else if prev.is_some_and(|b| ((b[3] >> 12) & 3) == 2 && b[0] != 0) {
                th::cell::Cell::continuation(style_from_raw(&prev.unwrap()))
            } else {
                th::cell::Cell {
                    style: th::style::Style {
                        bg: color_from_raw(cell[2]),
                        ..Default::default()
                    },
                    ..th::cell::Cell::empty()
                }
            };
            st.set_cell(0, u32::from(r), u32::from(c), &sc)?;
        }
    }
    Ok(st)
}

fn color_from_raw(v: u32) -> th::style::Color {
    match v {
        0 => th::style::Color::default(),
        1..=256 => th::style::Color::indexed((v - 1) as u8),
        x => {
            let rgb = x - 257;
            th::style::Color::rgb(
                ((rgb >> 16) & 255) as u8,
                ((rgb >> 8) & 255) as u8,
                (rgb & 255) as u8,
            )
        }
    }
}

fn style_from_raw(c: &[u32; 6]) -> th::style::Style {
    th::style::Style {
        flags: c[3] & 0xff,
        underline: ((c[3] >> 8) & 7) as u8,
        fg: color_from_raw(c[1]),
        bg: color_from_raw(c[2]),
        underline_color: color_from_raw(c[4]),
        hyperlink_id: 0,
    }
}

fn frame_matches_expectation(rec: &Recording, frame: &Frame, exp: &BeatExpectation) -> bool {
    if frame.rows != exp.rows || frame.cols != exp.cols {
        return false;
    }
    let s = usize::from(frame.active);
    for r in 0..exp.rows {
        for c in 0..exp.cols {
            let idx = frame.index(r, c);
            let got = frame.screens[s].cell(idx);
            let want: &VCell = &exp.cells[idx];
            let got_text = rec.text(got[0]).unwrap_or(&[]);
            if got_text != want.text.as_bytes() {
                return false;
            }
            if want.text.is_empty() {
                if got[2] != want.bg {
                    return false;
                }
            } else if got[1] != want.fg || got[2] != want.bg || got[3] != want.attr {
                return false;
            }
        }
    }
    true
}
