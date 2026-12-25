// Trajectory-Inversion Corridor cubic Bezier pointer timeline and viewport row
// projection for Pinot v2 recordings. Drops intermediate cell-center Move
// samples along straight/staircase motion so playback glides naturally toward
// clicks, turns, and stops. Matches src/pinot/mouse_spline.rs.
(function (root) {
    'use strict';
    const BLOCK_BEATS = 240;
    const IDLE_GAP_SEC = 4 / 16;
    const MIN_IDLE_GLIDE_SEC = 2 / 16;
    const MAX_IDLE_GLIDE_SEC = 0.5;
    const IDLE_GLIDE_SPEED = 80;
    const CORRIDOR_DEV_LIMIT = 1.75;

    function bezier(u, h, p0, m0, p1, m1) {
        if (p0 === p1) return p0;
        const b = p0 + (h * m0) / 3;
        const c = p1 - (h * m1) / 3;
        const v = 1 - u;
        return v * v * v * p0 + 3 * v * u * (v * b + u * c) + u * u * u * p1;
    }

    function pointLineDist(p, a, b) {
        const dx = b.x - a.x, dy = b.y - a.y;
        const len = Math.hypot(dx, dy);
        if (len <= 1e-12) return Math.hypot(p.x - a.x, p.y - a.y);
        return Math.abs(dy * p.x - dx * p.y + b.x * a.y - b.y * a.x) / len;
    }

    function emitGesture(g, out) {
        if (out.length) {
            const prev = out[out.length - 1];
            const gap = g[0].time - prev.time;
            if (prev.valid && gap > IDLE_GAP_SEC) {
                const dist = Math.hypot(g[0].x - prev.x, g[0].y - prev.y);
                const glide = Math.min(gap, Math.max(MIN_IDLE_GLIDE_SEC, Math.min(MAX_IDLE_GLIDE_SEC, dist / IDLE_GLIDE_SPEED)));
                out.push({ ...prev, time: g[0].time - glide, isHold: true, mx: 0, my: 0 });
            }
        }
        const m = g.length;
        const anchors = [0];
        let sx = 0, sy = 0;
        const inverts = (prev, delta) => {
            const cur = delta > 0 ? 1 : delta < 0 ? -1 : 0;
            if (cur === 0) return [prev, false];
            return [cur, prev !== 0 && prev !== cur];
        };
        for (let i = 1; i < m; i++) {
            if (g[i].kind !== 0) {
                if (anchors[anchors.length - 1] !== i) anchors.push(i);
                sx = 0; sy = 0;
                continue;
            }
            const [nsx, invX] = inverts(sx, g[i].col - g[i - 1].col);
            const [nsy, invY] = inverts(sy, g[i].row - g[i - 1].row);
            sx = nsx; sy = nsy;
            if ((invX || invY) && anchors[anchors.length - 1] !== i - 1) anchors.push(i - 1);
        }
        if (anchors[anchors.length - 1] !== m - 1) anchors.push(m - 1);

        const selected = [anchors[0]];
        for (let w = 0; w + 1 < anchors.length; w++) {
            const a = anchors[w], b = anchors[w + 1];
            let bestD = CORRIDOR_DEV_LIMIT, bestI = -1;
            for (let i = a + 1; i < b; i++) {
                const d = pointLineDist(g[i], g[a], g[b]);
                if (d > bestD) { bestD = d; bestI = i; }
            }
            if (bestI >= 0) selected.push(bestI);
            selected.push(b);
        }
        for (const idx of selected) {
            const s = g[idx];
            out.push({
                time: s.time, valid: true, x: s.x, y: s.y, mx: 0, my: 0,
                held: s.held, mods: s.mods, kind: s.kind, isHold: false,
                discreteTime: s.discreteTime,
            });
        }
    }

    function flushStretch(stretch, out) {
        if (!stretch.length) return;
        let start = 0;
        for (let i = 1; i <= stretch.length; i++) {
            if (i === stretch.length || stretch[i].time - stretch[i - 1].time > IDLE_GAP_SEC) {
                emitGesture(stretch.slice(start, i), out);
                start = i;
            }
        }
    }

    function computeTangents(knots) {
        const n = knots.length;
        const slope = (x, y, z, dab, dbc, dac) => {
            const l = (y - x) / dab, r = (z - y) / dbc;
            if (l * r <= 0) return 0;
            const limit = 3 * Math.min(Math.abs(l), Math.abs(r));
            return Math.max(-limit, Math.min(limit, (z - x) / dac));
        };
        for (let i = 0; i < n; i++) {
            if (i === 0 || i + 1 === n) { knots[i].mx = 0; knots[i].my = 0; continue; }
            const a = knots[i - 1], b = knots[i], c = knots[i + 1];
            const dab = b.time - a.time, dbc = c.time - b.time;
            if (!a.valid || !b.valid || !c.valid || b.isHold || b.kind !== 0 || dab <= 0 || dbc <= 0) {
                b.mx = 0; b.my = 0;
                continue;
            }
            const dac = c.time - a.time;
            b.mx = slope(a.x, b.x, c.x, dab, dbc, dac);
            b.my = slope(a.y, b.y, c.y, dab, dbc, dac);
        }
    }

    function createBuilder() {
        const raw = [];
        const knots = [];
        let held = 0, discreteTime = -Infinity;
        let curMm = 0, curAlt = false, lastValid = false;
        let lastBeat = -1, lastBeatStart = 0, lastBeatHeld = 0, lastBeatDiscrete = -Infinity;
        let lastBeatMm = 0, lastBeatAlt = false, lastBeatValid = false;

        function pushReports(beat, reports) {
            if (!reports || !reports.length) return false;
            for (let i = 0; i < reports.length; i += 8) {
                const kind = reports[i], button = reports[i + 1], q = reports[i + 3];
                if (kind > 6 || button > 3) throw new Error('invalid pointer event');
                if (kind === 1) held |= 1 << button;
                if (kind === 2) held = button === 3 ? 0 : held & ~(1 << button);
                const time = (beat + (i + 4) / reports.length) / 16;
                if (kind) discreteTime = time;
                const col = reports[i + 4] | (reports[i + 5] << 8);
                const row = reports[i + 6] | (reports[i + 7] << 8);
                const x = col + (q ? ((q >> 4) + 0.5) / 16 : 0.5);
                const y = row + (q ? ((q & 15) + 0.5) / 16 : 0.5);
                lastValid = true;
                raw.push({ cutoff: false, time, x, y, col, row, held, mods: reports[i + 2], kind, discreteTime });
            }
            return true;
        }

        function observeRecord(beat, rec) {
            if (!rec) return false;
            const prevMm = curMm, prevAlt = curAlt;
            let nextMm = prevMm, nextAlt = prevAlt;
            if (rec.kf) {
                nextMm = rec.kf.mm ?? nextMm;
                nextAlt = ((rec.kf.spFl || 0) & 1) !== 0;
            } else {
                if (rec.mouseMode !== undefined && rec.mouseMode !== null) nextMm = rec.mouseMode;
                if (rec.differential) nextAlt = ((rec.differential.spFl || 0) & 1) !== 0;
            }
            if (rec.ops) {
                for (const o of rec.ops) {
                    if (o.op === 0x10) nextAlt = ((o.flags || 0) & 1) !== 0;
                }
            }
            let added = false;
            const trackingOff = (prevMm & 7) !== 0 && (nextMm & 7) === 0;
            const altChanged = prevAlt !== nextAlt;
            if ((trackingOff || altChanged) && lastValid) {
                held = 0;
                lastValid = false;
                raw.push({ cutoff: true, time: beat / 16 });
                added = true;
            }
            curMm = nextMm;
            curAlt = nextAlt;
            if (rec.ops && (curMm & 7) !== 0) {
                for (const o of rec.ops) {
                    if (pushReports(beat, o.reports)) added = true;
                }
            }
            return added;
        }

        function rebuild() {
            knots.length = 0;
            let stretch = [];
            for (const item of raw) {
                if (item.cutoff) {
                    flushStretch(stretch, knots);
                    stretch = [];
                    knots.push({ time: item.time, valid: false, x: 0, y: 0, mx: 0, my: 0, held: 0, mods: 0, kind: 0, isHold: true, discreteTime: -Infinity });
                } else {
                    stretch.push(item);
                }
            }
            flushStretch(stretch, knots);
            computeTangents(knots);
        }

        function at(t) {
            if (!knots.length || t < knots[0].time) return null;
            let lo = 0, hi = knots.length;
            while (lo < hi) {
                const mid = (lo + hi) >>> 1;
                if (knots[mid].time <= t) lo = mid + 1; else hi = mid;
            }
            const idx = lo - 1;
            const k0 = knots[idx];
            if (!k0.valid) return null;
            let x = k0.x, y = k0.y;
            if (idx + 1 < knots.length && knots[idx + 1].valid) {
                const k1 = knots[idx + 1];
                const h = k1.time - k0.time;
                if (h > 0) {
                    const u = Math.max(0, Math.min(1, (t - k0.time) / h));
                    x = bezier(u, h, k0.x, k0.mx, k1.x, k1.mx);
                    y = bezier(u, h, k0.y, k0.my, k1.y, k1.my);
                }
            }
            return {
                time: t,
                valid: true,
                x,
                y,
                held: k0.held,
                mods: k0.mods,
                sinceDiscreteSec: k0.discreteTime > -Infinity ? Math.max(0, t - k0.discreteTime) : Infinity,
            };
        }

        function pushBeat(beat, rec) {
            if (!rec) return;
            if (beat < lastBeat) {
                raw.length = 0; knots.length = 0;
                held = 0; discreteTime = -Infinity; curMm = 0; curAlt = false; lastValid = false;
                lastBeat = -1; lastBeatStart = 0; lastBeatHeld = 0; lastBeatDiscrete = -Infinity;
                lastBeatMm = 0; lastBeatAlt = false; lastBeatValid = false;
            }
            if (beat === lastBeat) {
                raw.length = lastBeatStart;
                held = lastBeatHeld;
                discreteTime = lastBeatDiscrete;
                curMm = lastBeatMm;
                curAlt = lastBeatAlt;
                lastValid = lastBeatValid;
            } else {
                lastBeat = beat;
                lastBeatStart = raw.length;
                lastBeatHeld = held;
                lastBeatDiscrete = discreteTime;
                lastBeatMm = curMm;
                lastBeatAlt = curAlt;
                lastBeatValid = lastValid;
            }
            if (observeRecord(beat, rec)) rebuild();
        }

        return { knots, observeRecord, pushBeat, finalize: rebuild, at };
    }

    function pointerTimeline(blocks) {
        const b = createBuilder();
        for (const block of blocks) {
            for (const [bit, rec] of block.map) {
                b.observeRecord(block.index * BLOCK_BEATS + bit, rec);
            }
        }
        b.finalize();
        return b.at;
    }

    function createLivePointer() {
        const b = createBuilder();
        return { pushBeat: b.pushBeat, at: b.at };
    }

    // Project a recorded PTY pointer row onto the composed viewport row across
    // alt-screen, pinned-bottom hybrid, inline hybrid, and pure console modes.
    function projectY(m, f, offset = 0) {
        if (!m || !f) return NaN;
        if (!f.pinot) return m.y - offset;
        if ((f.spFl & 1) !== 0) return m.y;
        const spH = f.spH || 0;
        const tr = Math.max(f.termRows || f.rows, spH);
        const h = f.rows;
        if (spH === 0) {
            const shift = (f.rWrapped || 0) >= tr ? h - tr : 0;
            return m.y + (f.scrollUp || 0) + shift - offset;
        }
        if ((f.spFl & 2) !== 0) {
            const recSpTop = Math.max(0, tr - spH);
            const spRow = m.y - recSpTop;
            if (spRow >= 0) {
                return (f.ySpatial || 0) + (spRow - (f.spSrcTop || 0));
            }
            const hLog = Math.max(0, h - spH);
            return m.y + (f.scrollUp || 0) + (hLog - recSpTop);
        }
        const recSpTop = Math.min(Math.max(0, tr - spH), f.rWrapped || 0);
        return (f.ySpatial || 0) - (f.spSrcTop || 0) + (m.y - recSpTop);
    }

    root.thPinotPointer = { pointerTimeline, createLivePointer, projectY };
    if (typeof module !== 'undefined') module.exports = root.thPinotPointer;
})(typeof globalThis !== 'undefined' ? globalThis : window);
