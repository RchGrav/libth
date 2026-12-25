//! Trajectory-Inversion Corridor cubic Bezier pointer timeline for Pinot v2
//! recordings (`BeatOp::Mouse`). Drops intermediate cell-center `Move` samples
//! along straight/staircase motion so playback glides naturally toward clicks,
//! turns, and stops. Matches `src/pinot/mouse.rs` and `web/pinot_pointer.js`.

use super::{
    archive::PinotArchive,
    block::{BeatOp, BeatRecord},
    layers::spatial_flags,
    mouse::{MouseEvent, MouseKind},
    BEAT_NS, BLOCK_BEATS,
};

/// Pause threshold (`4 beats = 250 ms`) matching `build_corridor_path(..., 4)`.
pub const IDLE_GAP_NS: u64 = 4 * BEAT_NS;
/// Minimum post-idle glide (`2 beats = 125 ms`) for short moves after a pause.
pub const MIN_IDLE_GLIDE_NS: u64 = 2 * BEAT_NS;
/// Maximum post-idle glide (`500 ms`) for long re-entries after a pause.
pub const MAX_IDLE_GLIDE_NS: u64 = 500_000_000;
/// Nominal speed (cells/sec) used to scale post-idle re-entry glides.
const IDLE_GLIDE_SPEED: f64 = 80.0;
/// Maximum perpendicular chord deviation (cells) before inserting one split.
const CORRIDOR_DEV_LIMIT: f64 = 1.75;

/// Evaluated pointer sample at an arbitrary playback timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinotMouseAt {
    pub valid: bool,
    pub x: f64,
    pub y: f64,
    pub col: u16,
    pub row: u16,
    pub held: u8,
    pub mods: u8,
    pub last_ctrl: u8,
    pub since_discrete_sec: f64,
}

impl Default for PinotMouseAt {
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
struct RawSample {
    t_ns: u64,
    x: f64,
    y: f64,
    col: u16,
    row: u16,
    held: u8,
    mods: u8,
    kind: MouseKind,
    discrete_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct SplineKnot {
    t_ns: u64,
    valid: bool,
    x: f64,
    y: f64,
    mx: f64,
    my: f64,
    held: u8,
    mods: u8,
    kind: MouseKind,
    is_hold: bool,
    discrete_ns: Option<u64>,
}

#[derive(Clone, Debug)]
enum RawItem {
    Sample(RawSample),
    Cutoff(u64),
}

/// Precomputed corridor-decimated pointer timeline with `O(log K)` evaluation.
#[derive(Clone, Debug, Default)]
pub struct PinotMouseTimeline {
    raw: Vec<RawItem>,
    knots: Vec<SplineKnot>,
    held: u8,
    last_discrete_ns: Option<u64>,
    cur_mouse_mode: u8,
    cur_alt: bool,
    last_valid: bool,
}

impl PinotMouseTimeline {
    pub fn from_archive(archive: &PinotArchive) -> Self {
        let mut tl = Self::default();
        tl.extend_from_archive(archive, 0);
        tl
    }

    pub fn extend_from_archive(&mut self, archive: &PinotArchive, first_beat: u64) {
        let prev_len = self.raw.len();
        let start = archive
            .blocks
            .partition_point(|b| u64::from(b.block_index) < first_beat / u64::from(BLOCK_BEATS));
        for b in &archive.blocks[start..] {
            for r in &b.records {
                let beat =
                    u64::from(b.block_index) * u64::from(BLOCK_BEATS) + u64::from(r.beat_in_block);
                if beat < first_beat {
                    continue;
                }
                self.push_record(beat, r);
            }
        }
        if self.raw.len() > prev_len {
            self.rebuild();
        }
    }

    fn push_record(&mut self, beat: u64, r: &BeatRecord) {
        let prev_mm = self.cur_mouse_mode;
        let prev_alt = self.cur_alt;
        let mut next_mm = prev_mm;
        let mut next_alt = prev_alt;
        if let Some(kf) = &r.keyframe {
            next_mm = kf.mouse_mode;
            next_alt = (kf.spatial_flags & spatial_flags::ALT_SCREEN) != 0;
        } else {
            if let Some(mm) = r.mouse_mode {
                next_mm = mm;
            }
            if let Some(d) = &r.differential {
                next_alt = (d.spatial_flags & spatial_flags::ALT_SCREEN) != 0;
            }
        }
        for op in &r.ops {
            if let BeatOp::SpatialResize { flags, .. } = op {
                next_alt = (*flags & spatial_flags::ALT_SCREEN) != 0;
            }
        }
        let tracking_off = (prev_mm & 7) != 0 && (next_mm & 7) == 0;
        let alt_changed = prev_alt != next_alt;
        if (tracking_off || alt_changed) && self.last_valid {
            self.held = 0;
            self.last_valid = false;
            self.raw.push(RawItem::Cutoff(beat.saturating_mul(BEAT_NS)));
        }
        self.cur_mouse_mode = next_mm;
        self.cur_alt = next_alt;
        if (self.cur_mouse_mode & 7) == 0 {
            return;
        }
        for op in &r.ops {
            if let BeatOp::Mouse(events) = op {
                self.push_beat(beat, events);
            }
        }
    }

    fn push_beat(&mut self, beat: u64, events: &[MouseEvent]) {
        let n = events.len();
        if n == 0 {
            return;
        }
        let base_ns = beat.saturating_mul(BEAT_NS);
        for (i, &ev) in events.iter().enumerate() {
            let dt = ((2 * i + 1) as u128 * u128::from(BEAT_NS)).div_ceil(2 * n as u128);
            let t_ns = base_ns.saturating_add(dt as u64);
            let (x, y) = ev.point_f64();
            if ev.kind == MouseKind::Press {
                self.held = 1;
                self.last_discrete_ns = Some(t_ns);
            } else if ev.kind == MouseKind::Release {
                self.held = 0;
                self.last_discrete_ns = Some(t_ns);
            } else if ev.kind.is_discrete() {
                self.last_discrete_ns = Some(t_ns);
            }
            self.last_valid = true;
            self.raw.push(RawItem::Sample(RawSample {
                t_ns,
                x,
                y,
                col: ev.col,
                row: ev.row,
                held: self.held,
                mods: ev.mods,
                kind: ev.kind,
                discrete_ns: self.last_discrete_ns,
            }));
        }
    }

    fn rebuild(&mut self) {
        self.knots.clear();
        let mut stretch: Vec<RawSample> = Vec::new();
        for item in &self.raw {
            match *item {
                RawItem::Sample(s) => stretch.push(s),
                RawItem::Cutoff(t_ns) => {
                    flush_stretch(&stretch, &mut self.knots);
                    stretch.clear();
                    self.knots.push(SplineKnot {
                        t_ns,
                        valid: false,
                        x: 0.0,
                        y: 0.0,
                        mx: 0.0,
                        my: 0.0,
                        held: 0,
                        mods: 0,
                        kind: MouseKind::Move,
                        is_hold: true,
                        discrete_ns: None,
                    });
                }
            }
        }
        flush_stretch(&stretch, &mut self.knots);
        compute_tangents(&mut self.knots);
    }

    pub fn is_empty(&self) -> bool {
        self.knots.is_empty()
    }

    pub fn sample(&self, elapsed_ns: u64) -> PinotMouseAt {
        if self.knots.first().is_none_or(|k| elapsed_ns < k.t_ns) {
            return PinotMouseAt::default();
        }
        let idx = self.knots.partition_point(|k| k.t_ns <= elapsed_ns).saturating_sub(1);
        let k0 = &self.knots[idx];
        if !k0.valid {
            return PinotMouseAt::default();
        }
        let (x, y) = if idx + 1 < self.knots.len() && self.knots[idx + 1].valid {
            let k1 = &self.knots[idx + 1];
            let h_ns = k1.t_ns.saturating_sub(k0.t_ns);
            if h_ns == 0 {
                (k0.x, k0.y)
            } else {
                let h = h_ns as f64 / 1e9;
                let u = (elapsed_ns.saturating_sub(k0.t_ns) as f64 / h_ns as f64).clamp(0.0, 1.0);
                (
                    bezier(u, h, k0.x, k0.mx, k1.x, k1.mx),
                    bezier(u, h, k0.y, k0.my, k1.y, k1.my),
                )
            }
        } else {
            (k0.x, k0.y)
        };
        let since_discrete_sec = k0
            .discrete_ns
            .map_or(f64::INFINITY, |d| elapsed_ns.saturating_sub(d) as f64 / 1e9);
        PinotMouseAt {
            valid: true,
            x,
            y,
            col: snap_cell(x),
            row: snap_cell(y),
            held: k0.held,
            mods: k0.mods,
            last_ctrl: k0.kind as u8,
            since_discrete_sec,
        }
    }
}

fn flush_stretch(stretch: &[RawSample], out: &mut Vec<SplineKnot>) {
    if stretch.is_empty() {
        return;
    }
    let mut start = 0usize;
    for i in 1..=stretch.len() {
        let split = i == stretch.len()
            || stretch[i].t_ns.saturating_sub(stretch[i - 1].t_ns) > IDLE_GAP_NS;
        if split {
            emit_gesture(&stretch[start..i], out);
            start = i;
        }
    }
}

fn emit_gesture(g: &[RawSample], out: &mut Vec<SplineKnot>) {
    if let Some(&prev) = out.last() {
        let gap = g[0].t_ns.saturating_sub(prev.t_ns);
        if prev.valid && gap > IDLE_GAP_NS {
            let dist = (g[0].x - prev.x).hypot(g[0].y - prev.y);
            let scaled = ((dist / IDLE_GLIDE_SPEED) * 1e9) as u64;
            let glide = scaled.clamp(MIN_IDLE_GLIDE_NS, MAX_IDLE_GLIDE_NS).min(gap);
            out.push(SplineKnot {
                t_ns: g[0].t_ns - glide,
                is_hold: true,
                mx: 0.0,
                my: 0.0,
                ..prev
            });
        }
    }
    let m = g.len();
    let mut anchors: Vec<usize> = vec![0];
    let (mut sx, mut sy) = (0i8, 0i8);
    for i in 1..m {
        if g[i].kind.is_discrete() {
            if anchors.last().copied() != Some(i) {
                anchors.push(i);
            }
            sx = 0;
            sy = 0;
            continue;
        }
        let dx = i32::from(g[i].col) - i32::from(g[i - 1].col);
        let dy = i32::from(g[i].row) - i32::from(g[i - 1].row);
        let inv_x = sign_inverts(&mut sx, dx);
        let inv_y = sign_inverts(&mut sy, dy);
        if (inv_x || inv_y) && anchors.last().copied() != Some(i - 1) {
            anchors.push(i - 1);
        }
    }
    if anchors.last().copied() != Some(m - 1) {
        anchors.push(m - 1);
    }
    let mut selected = Vec::with_capacity(anchors.len() * 2);
    selected.push(anchors[0]);
    for w in anchors.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut best_d = CORRIDOR_DEV_LIMIT;
        let mut best_i = None;
        for (idx, s) in g.iter().enumerate().take(b).skip(a + 1) {
            let d = point_line_dist((s.x, s.y), (g[a].x, g[a].y), (g[b].x, g[b].y));
            if d > best_d {
                best_d = d;
                best_i = Some(idx);
            }
        }
        if let Some(mid) = best_i {
            selected.push(mid);
        }
        selected.push(b);
    }
    for idx in selected {
        let s = g[idx];
        out.push(SplineKnot {
            t_ns: s.t_ns,
            valid: true,
            x: s.x,
            y: s.y,
            mx: 0.0,
            my: 0.0,
            held: s.held,
            mods: s.mods,
            kind: s.kind,
            is_hold: false,
            discrete_ns: s.discrete_ns,
        });
    }
}

fn sign_inverts(prev: &mut i8, delta: i32) -> bool {
    let cur = delta.signum() as i8;
    if cur == 0 {
        return false;
    }
    let inv = *prev != 0 && *prev != cur;
    *prev = cur;
    inv
}

fn point_line_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy);
    if len <= f64::EPSILON {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    (dy * p.0 - dx * p.1 + b.0 * a.1 - b.1 * a.0).abs() / len
}

fn compute_tangents(knots: &mut [SplineKnot]) {
    let n = knots.len();
    for i in 0..n {
        if i == 0 || i + 1 == n {
            knots[i].mx = 0.0;
            knots[i].my = 0.0;
            continue;
        }
        let (a, b, c) = (knots[i - 1], knots[i], knots[i + 1]);
        if !a.valid
            || !b.valid
            || !c.valid
            || b.is_hold
            || b.kind != MouseKind::Move
            || b.t_ns <= a.t_ns
            || c.t_ns <= b.t_ns
        {
            knots[i].mx = 0.0;
            knots[i].my = 0.0;
            continue;
        }
        let dt_ab = (b.t_ns - a.t_ns) as f64 / 1e9;
        let dt_bc = (c.t_ns - b.t_ns) as f64 / 1e9;
        let dt_ac = (c.t_ns - a.t_ns) as f64 / 1e9;
        let slope = |x: f64, y: f64, z: f64| {
            let (l, r) = ((y - x) / dt_ab, (z - y) / dt_bc);
            if l * r <= 0.0 {
                return 0.0;
            }
            let limit = 3.0 * l.abs().min(r.abs());
            ((z - x) / dt_ac).clamp(-limit, limit)
        };
        knots[i].mx = slope(a.x, b.x, c.x);
        knots[i].my = slope(a.y, b.y, c.y);
    }
}

/// Project a recorded PTY pointer row onto the composed viewport row across
/// alt-screen, pinned-bottom hybrid, inline hybrid, and pure console modes.
#[allow(clippy::too_many_arguments)]
pub fn project_y(
    sample_y: f64,
    flags: u8,
    spatial_h: u16,
    term_rows: u16,
    view_rows: u16,
    y_spatial: u16,
    sp_src_top: u16,
    r_wrapped: usize,
    scroll_up: usize,
) -> f64 {
    if (flags & spatial_flags::ALT_SCREEN) != 0 {
        return sample_y;
    }
    let sp_h = f64::from(spatial_h);
    let tr = f64::from(term_rows.max(spatial_h));
    let h = f64::from(view_rows);
    if spatial_h == 0 {
        let shift = if r_wrapped as f64 >= tr { h - tr } else { 0.0 };
        return sample_y + scroll_up as f64 + shift;
    }
    if (flags & spatial_flags::PINNED_BOTTOM) != 0 {
        let rec_sp_top = (tr - sp_h).max(0.0);
        let sp_row = sample_y - rec_sp_top;
        return if sp_row >= 0.0 {
            f64::from(y_spatial) + (sp_row - f64::from(sp_src_top))
        } else {
            let h_log = f64::from(view_rows.saturating_sub(spatial_h));
            sample_y + scroll_up as f64 + (h_log - rec_sp_top)
        };
    }
    let rec_sp_top = (tr - sp_h).max(0.0).min(r_wrapped as f64);
    f64::from(y_spatial) - f64::from(sp_src_top) + (sample_y - rec_sp_top)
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

fn bezier(u: f64, h: f64, p0: f64, m0: f64, p1: f64, m1: f64) -> f64 {
    if p0 == p1 {
        return p0;
    }
    let (b, c) = (p0 + h * m0 / 3.0, p1 - h * m1 / 3.0);
    let v = 1.0 - u;
    v * v * v * p0 + 3.0 * v * u * (v * b + u * c) + u * u * u * p1
}
