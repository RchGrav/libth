// Extend the decoder only when this feature ships in the page.
(function(mouse) {
    const {BEAT_SEC,IDLE_GAP_SEC,blankState,cloneState,isUnused,applyStep,isMotion,isPress,isRelease,isWheel,decodeBeat}=mouse;
    const bad=what=>new Error('Recording: '+what);
    const emptySample = (held = 0, mods = 0) => ({
        valid: false, x: 0, y: 0, col: 0, row: 0,
        held, mods, lastCtrl: 0, sinceDiscreteSec: Infinity,
    });

    function snapCell(coord) {
        if (coord <= 0) return 0;
        if (coord >= 65535) return 65535;
        return Math.floor(coord);
    }

    function hermite(u, h, p0, m0, p1, m1) {
        const u2 = u * u, u3 = u2 * u;
        const h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
        const h10 = u3 - 2.0 * u2 + u;
        const h01 = -2.0 * u3 + 3.0 * u2;
        const h11 = u3 - u2;
        return h00 * p0 + h10 * (h * m0) + h01 * p1 + h11 * (h * m1);
    }

    function monotoneSlope(d0, d1) {
        if (d0 * d1 <= 0.0) return 0.0;
        const avg = 0.5 * (d0 + d1);
        const lim = 3.0 * Math.min(Math.abs(d0), Math.abs(d1));
        return Math.max(-lim, Math.min(lim, avg));
    }

    function computeChainTangents(knots, a, b) {
        const m = b - a;
        const dx = new Float64Array(m), dy = new Float64Array(m);
        for (let r = 0; r < m; r++) {
            const k0 = knots[a + r], k1 = knots[a + r + 1];
            const dt = k1.tau - k0.tau;
            dx[r] = (k1.px - k0.px) / dt;
            dy[r] = (k1.py - k0.py) / dt;
        }
        knots[a].mx = dx[0];
        knots[a].my = dy[0];
        knots[b].mx = dx[m - 1];
        knots[b].my = dy[m - 1];
        for (let r = 1; r < m; r++) {
            knots[a + r].mx = monotoneSlope(dx[r - 1], dx[r]);
            knots[a + r].my = monotoneSlope(dy[r - 1], dy[r]);
        }
    }

    function fromBeats(initState, beats) {
        const init = cloneState(initState);
        const state = cloneState(init);
        let total = 0;
        for (let i = 0; i < beats.length; i++) total += beats[i][1].length;
        const knots = [];
        if (total > 0) {
            let lastDiscrete = -Infinity;
            if (init.valid) {
                knots.push({
                    tau: 0.0, px: init.x + 0.5, py: init.y + 0.5, mx: 0.0, my: 0.0,
                    glideNext: false, held: init.held, mods: init.mods, ctrl: 0, discreteTau: lastDiscrete,
                });
            }
            for (let bIdx = 0; bIdx < beats.length; bIdx++) {
                const beat = beats[bIdx][0], evs = beats[bIdx][1], n = evs.length;
                if (!n) continue;
                const invN = 1.0 / n;
                for (let i = 0; i < n; i++) {
                    const ev = evs[i];
                    const tau = (beat + i * invN) * BEAT_SEC;
                    applyStep(state, ev.ctrl, ev.x, ev.y);
                    if (isPress(ev.ctrl) || isRelease(ev.ctrl) || isWheel(ev.ctrl)) lastDiscrete = tau;
                    if (knots.length && Math.abs(tau - knots[knots.length - 1].tau) < 1e-12) {
                        const prev = knots[knots.length - 1];
                        prev.px = ev.x + 0.5;
                        prev.py = ev.y + 0.5;
                        prev.held = state.held;
                        prev.mods = state.mods;
                        prev.ctrl = ev.ctrl;
                        prev.discreteTau = lastDiscrete;
                        continue;
                    }
                    knots.push({
                        tau, px: ev.x + 0.5, py: ev.y + 0.5, mx: 0.0, my: 0.0,
                        glideNext: false, held: state.held, mods: state.mods, ctrl: ev.ctrl, discreteTau: lastDiscrete,
                    });
                }
            }
            for (let k = 0; k + 1 < knots.length; k++) {
                const dt = knots[k + 1].tau - knots[k].tau;
                if (isMotion(knots[k + 1].ctrl) && dt > 1e-12 && dt <= IDLE_GAP_SEC + 1e-12) {
                    knots[k].glideNext = true;
                }
            }
            let a = 0;
            while (a < knots.length) {
                let b = a;
                while (b + 1 < knots.length && knots[b].glideNext) b++;
                if (b > a) computeChainTangents(knots, a, b);
                a = b + 1;
            }
        }

        function initSample() {
            if (!init.valid) return emptySample(init.held, init.mods);
            return {
                valid: true, x: init.x + 0.5, y: init.y + 0.5, col: init.x, row: init.y,
                held: init.held, mods: init.mods, lastCtrl: 0, sinceDiscreteSec: Infinity,
            };
        }

        return {
            init,
            end: state,
            isEmpty: () => isUnused(init) && knots.length === 0,
            at(offsetSec) {
                const t = Math.max(0.0, offsetSec);
                if (!knots.length || t < knots[0].tau) return initSample();
                let lo = 0, hi = knots.length;
                while (lo < hi) {
                    const mid = (lo + hi) >>> 1;
                    if (knots[mid].tau <= t) lo = mid + 1;
                    else hi = mid;
                }
                const idx = Math.max(0, lo - 1);
                const k0 = knots[idx];
                const since = Number.isFinite(k0.discreteTau) ? Math.max(0.0, t - k0.discreteTau) : Infinity;
                let x = k0.px, y = k0.py;
                if (k0.glideNext && idx + 1 < knots.length) {
                    const k1 = knots[idx + 1];
                    const h = k1.tau - k0.tau;
                    const u = Math.max(0.0, Math.min(1.0, (t - k0.tau) / h));
                    x = hermite(u, h, k0.px, k0.mx, k1.px, k1.mx);
                    y = hermite(u, h, k0.py, k0.my, k1.py, k1.my);
                }
                return {
                    valid: true, x, y, col: snapCell(x), row: snapCell(y),
                    held: k0.held, mods: k0.mods, lastCtrl: k0.ctrl, sinceDiscreteSec: since,
                };
            },
        };
    }

    function fromSliceMoves(initState, RdClass, skipOp, raw, start, end) {
        const rd = new RdClass(raw, start, end);
        const state = cloneState(initState);
        let beat = 0;
        const beats = [];
        while (rd.i < rd.end) {
            const op = rd.byte();
            if (op === 243) break;
            if (op === 224) beat++;
            else if (op === 225) beat += rd.var();
            else if (op === 248) {
                const evs = decodeBeat(rd, state);
                if (beats.length && beats[beats.length - 1][0] === beat) {
                    const last = beats[beats.length - 1][1];
                    for (let i = 0; i < evs.length; i++) last.push(evs[i]);
                } else {
                    beats.push([beat, evs]);
                }
            } else skipOp(rd, op);
        }
        return fromBeats(initState, beats);
    }

    Object.assign(mouse,{emptySample,fromBeats,fromSliceMoves});
})(typeof thMouse==='undefined'?require('./mouse.js'):thMouse);
