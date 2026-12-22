//! Section 6 Trajectory-Inversion Corridor Cubic Bézier pointer model.
//!
//! Knots drop ONLY on:
//! 1. Discrete action (press, release, or wheel) — breaks tangent for crisp V corners.
//! 2. Idle pause across silent beats.
//! 3. Strict axis sign inversion (`dx` flips `+ <-> -`, or `dy` flips `+ <-> -`).
//!    `dx == 0` or `dy == 0` is NEVER an inversion, so shallow diagonal staircases
//!    drop zero interior knots and glide as one smooth cubic arc.

/// Pointer event kind (shared with Section 8.4 `UP_MOUSE`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseKind {
    #[default]
    Move = 0,
    Press = 1,
    Release = 2,
    WheelUp = 3,
    WheelDown = 4,
    WheelLeft = 5,
    WheelRight = 6,
}

impl MouseKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Move),
            1 => Some(Self::Press),
            2 => Some(Self::Release),
            3 => Some(Self::WheelUp),
            4 => Some(Self::WheelDown),
            5 => Some(Self::WheelLeft),
            6 => Some(Self::WheelRight),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_discrete(self) -> bool {
        !matches!(self, Self::Move)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
    #[default]
    None = 3,
}

impl MouseButton {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Left),
            1 => Some(Self::Middle),
            2 => Some(Self::Right),
            3 => Some(Self::None),
            _ => None,
        }
    }
}

/// Compact 8-byte mouse event anchored to a beat (also matches wire `UP_MOUSE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    pub button: MouseButton,
    /// Shift=1, Alt=2, Ctrl=4, BypassLocalScroll=8.
    pub mods: u8,
    /// High nibble = x subcell (0..=15), low nibble = y subcell (0..=15).
    pub subcell_q4: u8,
    pub col: u16,
    pub row: u16,
}

impl MouseEvent {
    pub const WIRE_LEN: usize = 8;

    pub fn encode(&self) -> [u8; 8] {
        let c = self.col.to_le_bytes();
        let r = self.row.to_le_bytes();
        [
            self.kind as u8,
            self.button as u8,
            self.mods,
            self.subcell_q4,
            c[0],
            c[1],
            r[0],
            r[1],
        ]
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != 8 {
            return None;
        }
        Some(Self {
            kind: MouseKind::from_u8(b[0])?,
            button: MouseButton::from_u8(b[1])?,
            mods: b[2],
            subcell_q4: b[3],
            col: u16::from_le_bytes([b[4], b[5]]),
            row: u16::from_le_bytes([b[6], b[7]]),
        })
    }

    /// Cell center plus sub-cell fraction `(col + x, row + y)`.
    #[inline]
    pub fn point_f64(&self) -> (f64, f64) {
        let qx = f64::from((self.subcell_q4 >> 4) & 0x0f);
        let qy = f64::from(self.subcell_q4 & 0x0f);
        if self.subcell_q4 == 0 {
            (f64::from(self.col) + 0.5, f64::from(self.row) + 0.5)
        } else {
            (f64::from(self.col) + (qx + 0.5) / 16.0, f64::from(self.row) + (qy + 0.5) / 16.0)
        }
    }
}

/// One sampled pointer observation tagged with its beat index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseSample {
    pub beat: u64,
    pub event: MouseEvent,
}

/// Reason a knot was emitted (for diagnostics and testing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnotReason {
    Start,
    End,
    DiscreteAction,
    IdlePause,
    AxisInversion,
    CorridorSplit,
}

/// One cubic Bézier segment with control points `(p0, p1, p2, p3)` in cell units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BezierSeg {
    pub p0: (f64, f64),
    pub p1: (f64, f64),
    pub p2: (f64, f64),
    pub p3: (f64, f64),
    pub start_beat: u64,
    pub end_beat: u64,
    pub start_reason: KnotReason,
    pub end_reason: KnotReason,
}

impl BezierSeg {
    #[inline]
    pub fn eval(&self, t: f64) -> (f64, f64) {
        let u = 1.0 - t;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * t;
        let b2 = 3.0 * u * t * t;
        let b3 = t * t * t;
        (
            b0 * self.p0.0 + b1 * self.p1.0 + b2 * self.p2.0 + b3 * self.p3.0,
            b0 * self.p0.1 + b1 * self.p1.1 + b2 * self.p2.1 + b3 * self.p3.1,
        )
    }
}

/// Check whether a sample crosses a strict axis sign inversion (`+ <-> -`).
/// Zero deltas (`dx == 0` or `dy == 0`) NEVER trigger an inversion.
fn updates_sign_and_inverts(prev: &mut i8, delta: i32) -> bool {
    let cur = delta.signum() as i8;
    if cur == 0 {
        return false;
    }
    let inverted = *prev != 0 && *prev != cur;
    *prev = cur;
    inverted
}

/// Build smooth Corridor-Bézier segments from beat-anchored pointer samples.
pub fn build_corridor_path(samples: &[MouseSample], idle_gap_beats: u64) -> Vec<BezierSeg> {
    if samples.is_empty() {
        return Vec::new();
    }
    if samples.len() == 1 {
        let p = samples[0].event.point_f64();
        return vec![BezierSeg {
            p0: p,
            p1: p,
            p2: p,
            p3: p,
            start_beat: samples[0].beat,
            end_beat: samples[0].beat,
            start_reason: KnotReason::Start,
            end_reason: KnotReason::End,
        }];
    }

    // Identify knots strictly per Section 6.2.
    let mut knots: Vec<(usize, KnotReason)> = vec![(0, KnotReason::Start)];
    let mut sx = 0i8;
    let mut sy = 0i8;
    for i in 1..samples.len() {
        let prev = samples[i - 1];
        let cur = samples[i];
        let gap = cur.beat.saturating_sub(prev.beat);
        if cur.event.kind.is_discrete() {
            knots.push((i, KnotReason::DiscreteAction));
            sx = 0;
            sy = 0;
            continue;
        }
        if idle_gap_beats > 0 && gap > idle_gap_beats {
            knots.push((i, KnotReason::IdlePause));
            sx = 0;
            sy = 0;
            continue;
        }
        let dx = i32::from(cur.event.col) - i32::from(prev.event.col);
        let dy = i32::from(cur.event.row) - i32::from(prev.event.row);
        let inv_x = updates_sign_and_inverts(&mut sx, dx);
        let inv_y = updates_sign_and_inverts(&mut sy, dy);
        if inv_x || inv_y {
            knots.push((i, KnotReason::AxisInversion));
        }
    }
    let last = samples.len() - 1;
    if knots.last().is_none_or(|&(idx, _)| idx != last) {
        knots.push((last, KnotReason::End));
    }

    let mut out = Vec::new();
    for w in knots.windows(2) {
        let (i0, r0) = w[0];
        let (i1, r1) = w[1];
        emit_corridor_segment(&samples[i0..=i1], r0, r1, false, &mut out);
    }
    out
}

fn emit_corridor_segment(
    span: &[MouseSample],
    r0: KnotReason,
    r1: KnotReason,
    already_split: bool,
    out: &mut Vec<BezierSeg>,
) {
    let p0 = span.first().unwrap().event.point_f64();
    let p3 = span.last().unwrap().event.point_f64();
    // Straightest natural cubic arc between p0 and p3.
    let seg = BezierSeg {
        p0,
        p1: (p0.0 + (p3.0 - p0.0) / 3.0, p0.1 + (p3.1 - p0.1) / 3.0),
        p2: (p0.0 + 2.0 * (p3.0 - p0.0) / 3.0, p0.1 + 2.0 * (p3.1 - p0.1) / 3.0),
        p3,
        start_beat: span.first().unwrap().beat,
        end_beat: span.last().unwrap().beat,
        start_reason: r0,
        end_reason: r1,
    };
    if already_split || span.len() <= 2 || segment_hits_all_corridors(&seg, span) {
        out.push(seg);
        return;
    }
    // Single split at the sample farthest from the straight chord.
    let mut mid = span.len() / 2;
    let mut max_d = -1.0f64;
    for (i, s) in span.iter().enumerate().take(span.len() - 1).skip(1) {
        let p = s.event.point_f64();
        let d = point_line_dist(p, p0, p3);
        if d > max_d {
            max_d = d;
            mid = i;
        }
    }
    emit_corridor_segment(&span[..=mid], r0, KnotReason::CorridorSplit, true, out);
    emit_corridor_segment(&span[mid..], KnotReason::CorridorSplit, r1, true, out);
}

/// True if the cubic intersects every intermediate cell's `[col, col+1] x [row, row+1]` box.
pub fn segment_hits_all_corridors(seg: &BezierSeg, span: &[MouseSample]) -> bool {
    const STEPS: usize = 32;
    let pts: Vec<(f64, f64)> = (0..=STEPS)
        .map(|i| seg.eval(i as f64 / STEPS as f64))
        .collect();
    for s in &span[1..span.len().saturating_sub(1)] {
        let x0 = f64::from(s.event.col);
        let y0 = f64::from(s.event.row);
        let hit = pts.iter().any(|&(x, y)| x >= x0 && x <= x0 + 1.0 && y >= y0 && y <= y0 + 1.0);
        if !hit {
            return false;
        }
    }
    true
}

fn point_line_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= f64::EPSILON {
        return ((p.0 - a.0).powi(2) + (p.1 - a.1).powi(2)).sqrt();
    }
    ((dy * p.0 - dx * p.1 + b.0 * a.1 - b.1 * a.0).abs()) / len
}

/// End-of-beat pointer coalescer anchoring events to the current beat boundary.
#[derive(Clone, Debug, Default)]
pub struct MouseCoalescer {
    pending: Vec<MouseEvent>,
}

impl MouseCoalescer {
    pub fn push(&mut self, ev: MouseEvent) {
        if let Some(last) = self.pending.last_mut() {
            // A terminal can position the pointer immediately before a
            // click. The click itself already carries that exact point.
            if last.kind == MouseKind::Move && (ev.kind == MouseKind::Move ||
                (last.col,last.row,last.subcell_q4,last.mods)==(ev.col,ev.row,ev.subcell_q4,ev.mods)) {
                *last = ev;
                return;
            }
        }
        self.pending.push(ev);
    }

    pub fn take(&mut self) -> Vec<MouseEvent> {
        std::mem::take(&mut self.pending)
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}
