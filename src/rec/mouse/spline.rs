//! Time-based cubic Bézier motion shared with web/trajectory.js.
//! Each completed beat contributes one endpoint and one button state.

use super::{ctrl_is_motion, decode_beat, MouseState, MouseStep};
use crate::rec::bitmap::OP_BITMAP_GS;
use crate::rec::moves::{
    OP_BEAT, OP_BEATS, OP_CURSOR, OP_DEFINE, OP_EXTRA, OP_GLYPH, OP_MOUSE, OP_MOVE, OP_ONE,
    OP_PAGE, OP_REPEAT, OP_RESIZE, OP_SCREEN, OP_SCROLL, OP_SCROLL_ROWS, OP_SLICE,
};
use crate::rec::Rd;
use crate::{Error, Result};

/// Duration of one Format 6 beat in seconds (`62.5 ms`).
pub const BEAT_SEC: f64 = 0.0625;
/// After a pause, approach the next cell over at most two beats.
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
        let mut knots = Vec::with_capacity(beats.len() + 1);
        let mut action = f64::NEG_INFINITY;
        if init.valid {
            knots.push(Knot::new(0.0, init, 0, action));
        }
        for (beat, events) in beats {
            let Some(last) = events.last() else { continue };
            let tau = (f64::from(*beat) + 1.0) * BEAT_SEC;
            for ev in events {
                state.apply_step(ev.ctrl, ev.x, ev.y);
                if !ctrl_is_motion(ev.ctrl) {
                    action = tau;
                }
            }
            if let Some(&prev) = knots.last() {
                if tau - prev.tau > IDLE_GAP_SEC {
                    knots.push(Knot {
                        tau: tau - IDLE_GAP_SEC,
                        ..prev
                    });
                }
            }
            knots.push(Knot::new(tau, state, last.ctrl, action));
        }
        prepare(&mut knots);
        Self {
            init,
            end: state,
            knots,
        }
    }

    /// Scans a slice's raw move stream (starting immediately after its keyframe)
    /// and extracts all `OP_MOUSE` blocks to construct `MouseSlice`.
    pub fn from_slice_moves(init: MouseState, slice_moves: &[u8]) -> Result<Self> {
        let mut state = init;
        let mut beats: Vec<(u32, Vec<MouseStep>)> = Vec::new();
        Self::walk(Rd::new(slice_moves), |beat, rd| {
            let evs = decode_beat(rd, &mut state)?;
            if let Some((last_b, last_evs)) = beats.last_mut() {
                if *last_b == beat {
                    last_evs.extend_from_slice(&evs);
                    return Ok(());
                }
            }
            beats.push((beat, evs));
            Ok(())
        })?;
        Ok(Self::from_beats(init, &beats))
    }

    /// Checkpoints preserve held buttons but omit the age of a click.
    /// Recover recent controls without replaying the preceding screen.
    pub(crate) fn prior(bytes: &[u8], elapsed: u64) -> Result<(u8, f64)> {
        let mut rd = Rd::new(bytes);
        crate::rec::frame::Frame::skip(&mut rd)?;
        let mut prior = (0, f64::INFINITY);
        Self::walk(rd, |beat, rd| {
            let start = rd.i;
            super::skip_beat(rd)?;
            let mut packet = Rd::new(&rd.b[start..rd.i]);
            let n = packet.var32()? as usize;
            let ctrls = packet.take(n)?;
            let end = (u64::from(beat) + 1) * crate::BEAT_NS;
            if end <= elapsed {
                prior.0 = ctrls[n - 1];
                if ctrls.iter().any(|&c| !ctrl_is_motion(c)) {
                    prior.1 = (elapsed - end) as f64 / 1e9;
                }
            }
            Ok(())
        })?;
        Ok(prior)
    }

    fn walk(mut rd: Rd<'_>, mut visit: impl FnMut(u32, &mut Rd<'_>) -> Result<()>) -> Result<()> {
        let mut beat = 0u32;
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
                OP_MOUSE => visit(beat, &mut rd)?,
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
        Ok(())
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
        if self.knots.first().is_none_or(|k| t < k.tau) {
            return MouseSample {
                held: self.init.held,
                mods: self.init.mods,
                ..MouseSample::default()
            };
        }

        // Binary search last knot with `knot.tau <= t`
        let idx = self.knots.partition_point(|k| k.tau <= t).saturating_sub(1);
        let k0 = &self.knots[idx];
        let since = if k0.discrete_tau.is_finite() {
            (t - k0.discrete_tau).max(0.0)
        } else {
            f64::INFINITY
        };

        let (x, y) = if idx + 1 < self.knots.len() {
            let k1 = &self.knots[idx + 1];
            let h = k1.tau - k0.tau;
            let u = ((t - k0.tau) / h).clamp(0.0, 1.0);
            (
                bezier(u, h, k0.px, k0.mx, k1.px, k1.mx),
                bezier(u, h, k0.py, k0.my, k1.py, k1.my),
            )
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

impl Knot {
    fn new(tau: f64, state: MouseState, ctrl: u8, discrete_tau: f64) -> Self {
        Self {
            tau,
            px: f64::from(state.x) + 0.5,
            py: f64::from(state.y) + 0.5,
            mx: 0.0,
            my: 0.0,
            held: state.held,
            mods: state.mods,
            ctrl,
            discrete_tau,
        }
    }
}

// Round off the staircase of cell centers while staying inside each
// sampled cell. Actions, holds and the ends of a slice stay fixed.
fn prepare(knots: &mut [Knot]) {
    let raw = knots.to_vec();
    for (i, w) in raw.windows(3).enumerate() {
        let (a, b, c) = (w[0], w[1], w[2]);
        if !ctrl_is_motion(b.ctrl) || (a.px, a.py) == (b.px, b.py) || (b.px, b.py) == (c.px, c.py) {
            continue;
        }
        let weight = (b.tau - a.tau) / (c.tau - a.tau);
        let smooth =
            |x: f64, y: f64, z: f64| y + ((x + weight * (z - x) - y) * 0.5).clamp(-0.45, 0.45);
        knots[i + 1].px = smooth(a.px, b.px, c.px);
        knots[i + 1].py = smooth(a.py, b.py, c.py);
    }
    for i in 1..knots.len().saturating_sub(1) {
        let (a, b, c) = (knots[i - 1], knots[i], knots[i + 1]);
        if !ctrl_is_motion(b.ctrl) {
            continue;
        }
        // Both segments share a velocity. Limit each axis to prevent
        // overshoot when the pointer stops or changes direction.
        let slope = |x: f64, y: f64, z: f64| {
            let l = (y - x) / (b.tau - a.tau);
            let r = (z - y) / (c.tau - b.tau);
            if l * r <= 0.0 {
                return 0.0;
            }
            let limit = 3.0 * l.abs().min(r.abs());
            ((z - x) / (c.tau - a.tau)).clamp(-limit, limit)
        };
        knots[i].mx = slope(a.px, b.px, c.px);
        knots[i].my = slope(a.py, b.py, c.py);
    }
}

fn bezier(u: f64, h: f64, p0: f64, m0: f64, p1: f64, m1: f64) -> f64 {
    if p0 == p1 {
        return p0;
    }
    let (b, c) = (p0 + h * m0 / 3.0, p1 - h * m1 / 3.0);
    let v = 1.0 - u;
    v * v * v * p0 + 3.0 * v * u * (v * b + u * c) + u * u * u * p1
}
