//! Deterministic, time-reversal-symmetric, no-overshoot monotone cubic Hermite
//! (Fritsch–Carlson Catmull–Rom) cell-center trajectory reconstruction.
//!
//! Identical IEEE-754 `f64` rules are implemented in `web/mouse.js` so native
//! and standalone HTML playback agree after seeking and at every speed from
//! `-100x` through `0.0001x` to `+100x`.

use super::{
    ctrl_is_motion, ctrl_is_press, ctrl_is_release, ctrl_is_wheel, decode_beat, MouseState,
    MouseStep,
};
use crate::rec::bitmap::OP_BITMAP_GS;
use crate::rec::moves::{
    OP_BEAT, OP_BEATS, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOUSE, OP_MOVE, OP_ONE,
    OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE,
};
use crate::rec::Rd;
use crate::{Error, Result};

/// Duration of one Format 6 beat in seconds (`62.5 ms`).
pub const BEAT_SEC: f64 = 0.0625;
/// Maximum inter-knot interval bridged by continuous motion (`2 beats = 125 ms`).
/// Longer gaps hold stationary at the preceding knot until the next event.
pub const IDLE_GAP_SEC: f64 = 2.0 * BEAT_SEC;

/// Evaluated mouse pointer state at an arbitrary playback timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseSample {
    pub valid: bool,
    /// Continuous cell-center X (`col + 0.5` at integer cells).
    pub x: f64,
    /// Continuous cell-center Y (`row + 0.5` at integer cells).
    pub y: f64,
    pub col: u16,
    pub row: u16,
    pub held: u8,
    pub mods: u8,
    pub last_ctrl: u8,
    pub since_discrete_sec: f64,
}

impl Default for MouseSample {
    fn default() -> Self {
        Self {
            valid: false,
            x: 0.0,
            y: 0.0,
            col: 0,
            row: 0,
            held: 0,
            mods: 0,
            last_ctrl: 0,
            since_discrete_sec: f64::INFINITY,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Knot {
    tau: f64,
    px: f64,
    py: f64,
    mx: f64,
    my: f64,
    /// True when the interval `[tau[k], tau[k+1]]` interpolates smoothly to `k + 1`.
    glide_next: bool,
    held: u8,
    mods: u8,
    ctrl: u8,
    discrete_tau: f64,
}

/// Precomputed 15-second slice mouse timeline for `O(log K)` random-access evaluation.
#[derive(Clone, Debug, Default)]
pub struct MouseSlice {
    init: MouseState,
    end: MouseState,
    knots: Vec<Knot>,
}

impl MouseSlice {
    /// Builds a slice mouse timeline from its keyframe `init` state and `(beat, events)` list.
    pub fn from_beats(init: MouseState, beats: &[(u32, Vec<MouseStep>)]) -> Self {
        let mut state = init;
        let total_events: usize = beats.iter().map(|(_, evs)| evs.len()).sum();
        if total_events == 0 {
            return Self { init, end: init, knots: Vec::new() };
        }

        let mut knots = Vec::with_capacity(total_events + usize::from(init.valid));
        let mut last_discrete = f64::NEG_INFINITY;

        if init.valid {
            knots.push(Knot {
                tau: 0.0,
                px: f64::from(init.x) + 0.5,
                py: f64::from(init.y) + 0.5,
                mx: 0.0,
                my: 0.0,
                glide_next: false,
                held: init.held,
                mods: init.mods,
                ctrl: 0,
                discrete_tau: last_discrete,
            });
        }

        for (beat, evs) in beats {
            let n = evs.len();
            if n == 0 {
                continue;
            }
            let inv_n = 1.0 / (n as f64);
            for (i, ev) in evs.iter().enumerate() {
                let tau = (f64::from(*beat) + (i as f64) * inv_n) * BEAT_SEC;
                state.apply_step(ev.ctrl, ev.x, ev.y);
                if ctrl_is_press(ev.ctrl) || ctrl_is_release(ev.ctrl) || ctrl_is_wheel(ev.ctrl) {
                    last_discrete = tau;
                }
                // Coalesce exact-timestamp duplicate at tau == 0.0 if init anchor was pushed
                if let Some(prev) = knots.last_mut() {
                    if (tau - prev.tau).abs() < 1e-12 {
                        prev.px = f64::from(ev.x) + 0.5;
                        prev.py = f64::from(ev.y) + 0.5;
                        prev.held = state.held;
                        prev.mods = state.mods;
                        prev.ctrl = ev.ctrl;
                        prev.discrete_tau = last_discrete;
                        continue;
                    }
                }
                knots.push(Knot {
                    tau,
                    px: f64::from(ev.x) + 0.5,
                    py: f64::from(ev.y) + 0.5,
                    mx: 0.0,
                    my: 0.0,
                    glide_next: false,
                    held: state.held,
                    mods: state.mods,
                    ctrl: ev.ctrl,
                    discrete_tau: last_discrete,
                });
            }
        }

        // Link connected motion chains (`ctrl_is_motion(next)` and `0 < dt <= IDLE_GAP_SEC`)
        let len = knots.len();
        for k in 0..len.saturating_sub(1) {
            let dt = knots[k + 1].tau - knots[k].tau;
            if ctrl_is_motion(knots[k + 1].ctrl) && dt > 1e-12 && dt <= IDLE_GAP_SEC + 1e-12 {
                knots[k].glide_next = true;
            }
        }

        // Compute Fritsch-Carlson monotone cubic Hermite tangents per chain
        let mut a = 0usize;
        while a < len {
            let mut b = a;
            while b < len - 1 && knots[b].glide_next {
                b += 1;
            }
            if b > a {
                compute_chain_tangents(&mut knots[a..=b]);
            }
            a = b + 1;
        }

        Self { init, end: state, knots }
    }

    /// Scans a slice's raw move stream (starting immediately after its keyframe)
    /// and extracts all `OP_MOUSE` blocks to construct `MouseSlice`.
    pub fn from_slice_moves(init: MouseState, slice_moves: &[u8]) -> Result<Self> {
        let mut rd = Rd::new(slice_moves);
        let mut state = init;
        let mut beat = 0u32;
        let mut beats: Vec<(u32, Vec<MouseStep>)> = Vec::new();

        while !rd.end() {
            let op = rd.byte()?;
            match op {
                OP_SLICE => break,
                OP_BEAT => {
                    beat = beat.checked_add(1).ok_or(Error::Corrupt)?;
                }
                OP_BEATS => {
                    let delta = rd.var32()?;
                    beat = beat.checked_add(delta).ok_or(Error::Corrupt)?;
                }
                OP_MOUSE => {
                    let evs = decode_beat(&mut rd, &mut state)?;
                    if let Some((last_b, last_evs)) = beats.last_mut() {
                        if *last_b == beat {
                            last_evs.extend_from_slice(&evs);
                            continue;
                        }
                    }
                    beats.push((beat, evs));
                }
                OP_ONE => {}
                OP_DEFINE | OP_EXTRA | OP_BITMAP_GS => {
                    let n = usize::try_from(rd.var()?).map_err(|_| Error::Corrupt)?;
                    let _ = rd.take(n)?;
                }
                OP_CURSOR | OP_SCREEN => {
                    let _ = rd.byte()?;
                }
                OP_SCROLL | OP_SCROLL_ROWS => {
                    for _ in 0..if op == OP_SCROLL_ROWS { 4 } else { 3 } {
                        let _ = rd.var()?;
                    }
                }
                OP_MOVE | OP_RESIZE => {
                    let _ = rd.var()?;
                    let _ = rd.var()?;
                }
                228..=232 | OP_REPEAT | OP_PAGE | OP_GLYPH => {
                    let _ = rd.var()?;
                }
                _ => {}
            }
        }
        Ok(Self::from_beats(init, &beats))
    }

    pub const fn init_state(&self) -> MouseState {
        self.init
    }

    pub const fn end_state(&self) -> MouseState {
        self.end
    }

    pub fn is_empty(&self) -> bool {
        self.init.is_unused() && self.knots.is_empty()
    }

    /// Evaluates the deterministic cursor sample at `offset_sec` (`>= 0`) from slice start.
    pub fn at(&self, offset_sec: f64) -> MouseSample {
        let t = offset_sec.max(0.0);
        if self.knots.is_empty() {
            if !self.init.valid {
                return MouseSample {
                    valid: false,
                    held: self.init.held,
                    mods: self.init.mods,
                    ..MouseSample::default()
                };
            }
            return MouseSample {
                valid: true,
                x: f64::from(self.init.x) + 0.5,
                y: f64::from(self.init.y) + 0.5,
                col: self.init.x,
                row: self.init.y,
                held: self.init.held,
                mods: self.init.mods,
                last_ctrl: 0,
                since_discrete_sec: f64::INFINITY,
            };
        }

        if t < self.knots[0].tau {
            if !self.init.valid {
                return MouseSample {
                    valid: false,
                    held: self.init.held,
                    mods: self.init.mods,
                    ..MouseSample::default()
                };
            }
            return MouseSample {
                valid: true,
                x: f64::from(self.init.x) + 0.5,
                y: f64::from(self.init.y) + 0.5,
                col: self.init.x,
                row: self.init.y,
                held: self.init.held,
                mods: self.init.mods,
                last_ctrl: 0,
                since_discrete_sec: f64::INFINITY,
            };
        }

        // Binary search last knot with `knot.tau <= t`
        let idx = self.knots.partition_point(|k| k.tau <= t).saturating_sub(1);
        let k0 = &self.knots[idx];
        let since = if k0.discrete_tau.is_finite() { (t - k0.discrete_tau).max(0.0) } else { f64::INFINITY };

        let (x, y) = if k0.glide_next && idx + 1 < self.knots.len() {
            let k1 = &self.knots[idx + 1];
            let h = k1.tau - k0.tau;
            let u = ((t - k0.tau) / h).clamp(0.0, 1.0);
            (hermite(u, h, k0.px, k0.mx, k1.px, k1.mx), hermite(u, h, k0.py, k0.my, k1.py, k1.my))
        } else {
            (k0.px, k0.py)
        };

        MouseSample {
            valid: true,
            x,
            y,
            col: snap_cell(x),
            row: snap_cell(y),
            held: k0.held,
            mods: k0.mods,
            last_ctrl: k0.ctrl,
            since_discrete_sec: since,
        }
    }
}

#[inline]
fn snap_cell(coord: f64) -> u16 {
    if coord <= 0.0 {
        0
    } else if coord >= 65535.0 {
        65535
    } else {
        coord.floor() as u16
    }
}

#[inline]
fn hermite(u: f64, h: f64, p0: f64, m0: f64, p1: f64, m1: f64) -> f64 {
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    h00 * p0 + h10 * (h * m0) + h01 * p1 + h11 * (h * m1)
}

fn compute_chain_tangents(chain: &mut [Knot]) {
    let m = chain.len() - 1;
    let mut dx = Vec::with_capacity(m);
    let mut dy = Vec::with_capacity(m);
    for r in 0..m {
        let dt = chain[r + 1].tau - chain[r].tau;
        dx.push((chain[r + 1].px - chain[r].px) / dt);
        dy.push((chain[r + 1].py - chain[r].py) / dt);
    }
    chain[0].mx = dx[0];
    chain[0].my = dy[0];
    chain[m].mx = dx[m - 1];
    chain[m].my = dy[m - 1];
    for r in 1..m {
        chain[r].mx = monotone_slope(dx[r - 1], dx[r]);
        chain[r].my = monotone_slope(dy[r - 1], dy[r]);
    }
}

#[inline]
fn monotone_slope(d0: f64, d1: f64) -> f64 {
    if d0 * d1 <= 0.0 {
        0.0
    } else {
        let avg = 0.5 * (d0 + d1);
        let lim = 3.0 * d0.abs().min(d1.abs());
        avg.clamp(-lim, lim)
    }
}
