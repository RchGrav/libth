// Format 6 compact terminal mouse codec (`OP_MOUSE` = 248, keyframe flag 0x80),
// live per-source batcher, and Fritsch-Carlson monotone cubic Hermite splines.
const thMouse = (function (root) {
    'use strict';

    const MAX_PER_BEAT = 4096;
    const BEAT_SEC = 0.0625;
    const IDLE_GAP_SEC = 2.0 * BEAT_SEC;
    const VALID_BASE_MASK = 0x000f0f77;

    const bad = what => new Error('Recording: ' + what);
    const isValidCtrl = c => ((c & 0xff) === c) && (((VALID_BASE_MASK >>> (c & 0x1f)) & 1) !== 0);
    const isMotion = c => { const b = c & 0x1f; return b >= 0x08 && b <= 0x0b; };
    const isPress = c => (c & 0x1f) <= 0x02;
    const isRelease = c => { const b = c & 0x1f; return b >= 0x04 && b <= 0x06; };
    const isWheel = c => (c & 0x10) !== 0;

    const blankState = () => ({valid: false, held: 0, mods: 0, x: 0, y: 0});
    const cloneState = s => s
        ? {valid: Boolean(s.valid), held: s.held & 7, mods: s.mods & 7, x: s.x & 0xffff, y: s.y & 0xffff}
        : blankState();
    const isUnused = s => !s || (!s.valid && (s.held & 7) === 0 && (s.mods & 7) === 0);

    function motionCtrl(s, mods) {
        const btn = (s.held & 1) ? 0 : (s.held & 2) ? 1 : (s.held & 4) ? 2 : 3;
        return 0x08 | btn | ((mods & 7) << 5);
    }

    function applyStep(s, ctrl, x, y) {
        const base = ctrl & 0x1f;
        if (base <= 0x02) s.held |= (1 << base);
        else if (base >= 0x04 && base <= 0x06) s.held &= ~(1 << (base & 3)) & 7;
        s.mods = (ctrl >>> 5) & 7;
        s.x = x & 0xffff;
        s.y = y & 0xffff;
        s.valid = true;
    }

    function putVar(out, n) {
        let v = n >>> 0;
        while (v >= 0x80) { out.push((v & 0x7f) | 0x80); v >>>= 7; }
        out.push(v);
    }

    const zigNibble = d => (d >= -7 && d <= 7) ? (((d << 1) ^ (d >> 31)) & 0x0f) : 15;
    const unzigNibble = n => (n >>> 1) ^ -(n & 1);

    function encodeCheckpoint(s) {
        const b0 = (s.valid ? 1 : 0) | ((s.held & 7) << 1) | ((s.mods & 7) << 4);
        const x = s.valid ? (s.x & 0xffff) : 0, y = s.valid ? (s.y & 0xffff) : 0;
        return Uint8Array.of(b0, x & 255, (x >>> 8) & 255, y & 255, (y >>> 8) & 255);
    }

    function decodeCheckpoint(rd) {
        const b0 = rd.byte();
        if (b0 & 0x80) throw bad('mouse checkpoint');
        const valid = (b0 & 1) !== 0, held = (b0 >>> 1) & 7, mods = (b0 >>> 4) & 7;
        const raw = rd.take(4);
        const x = raw[0] | (raw[1] << 8), y = raw[2] | (raw[3] << 8);
        if (!valid && (x !== 0 || y !== 0)) throw bad('mouse checkpoint');
        return {valid, held, mods, x, y};
    }

    function encodeBeat(state, steps) {
        const n = steps.length;
        if (n === 0 || n > MAX_PER_BEAT) throw bad('mouse count');
        const out = [];
        putVar(out, n);
        for (let i = 0; i < n; i++) {
            const c = steps[i].ctrl;
            if (!isValidCtrl(c)) throw bad('mouse ctrl');
            out.push(c);
        }
        const nibs = new Uint8Array(2 * n);
        const escapes = [];
        for (let i = 0; i < n; i++) {
            const st = steps[i], x = st.x, y = st.y;
            if (x < 0 || x > 65535 || y < 0 || y > 65535 || !Number.isInteger(x) || !Number.isInteger(y)) {
                throw bad('mouse coord');
            }
            let xn = 15, yn = 15;
            if (state.valid) {
                xn = zigNibble(x - state.x);
                yn = zigNibble(y - state.y);
            }
            if (xn === 15) escapes.push(x);
            if (yn === 15) escapes.push(y);
            nibs[i] = xn;
            nibs[n + i] = yn;
            applyStep(state, st.ctrl, x, y);
        }
        for (let i = 0; i < 2 * n; i += 2) out.push((nibs[i] & 0x0f) | ((nibs[i + 1] & 0x0f) << 4));
        for (let i = 0; i < escapes.length; i++) {
            const v = escapes[i];
            out.push(v & 255, (v >>> 8) & 255);
        }
        return new Uint8Array(out);
    }

    function decodeBeat(rd, state) {
        const n = rd.var();
        if (n === 0 || n > MAX_PER_BEAT || (rd.end - rd.i) < 2 * n) throw bad('mouse beat');
        const ctrls = rd.take(n);
        for (let i = 0; i < n; i++) if (!isValidCtrl(ctrls[i])) throw bad('mouse ctrl');
        const packed = rd.take(n);
        const out = new Array(n);
        for (let i = 0; i < n; i++) {
            const ctrl = ctrls[i];
            const xn = (packed[i >>> 1] >>> ((i & 1) * 4)) & 0x0f;
            const k = n + i;
            const yn = (packed[k >>> 1] >>> ((k & 1) * 4)) & 0x0f;
            if (!state.valid && (xn !== 15 || yn !== 15)) throw bad('mouse reset escape');
            let x, y;
            if (xn === 15) { const b = rd.take(2); x = b[0] | (b[1] << 8); }
            else { x = state.x + unzigNibble(xn); if (x < 0 || x > 65535) throw bad('mouse x'); }
            if (yn === 15) { const b = rd.take(2); y = b[0] | (b[1] << 8); }
            else { y = state.y + unzigNibble(yn); if (y < 0 || y > 65535) throw bad('mouse y'); }
            applyStep(state, ctrl, x, y);
            out[i] = {ctrl, x, y};
        }
        return out;
    }

    function skipBeat(rd) {
        const n = rd.var();
        if (n === 0 || n > MAX_PER_BEAT || (rd.end - rd.i) < 2 * n) throw bad('mouse beat');
        const ctrls = rd.take(n);
        for (let i = 0; i < n; i++) if (!isValidCtrl(ctrls[i])) throw bad('mouse ctrl');
        const packed = rd.take(n);
        let escapes = 0;
        for (let i = 0; i < n; i++) {
            if ((packed[i] & 0x0f) === 15) escapes++;
            if ((packed[i] >>> 4) === 15) escapes++;
        }
        rd.take(2 * escapes);
    }

    function peekBeatLen(bytes) {
        let i = 0, n = 0, m = 1;
        for (;;) {
            if (i >= bytes.length) return bytes.length >= 10 ? -1 : null;
            const b = bytes[i++];
            n += (b & 0x7f) * m;
            if (b < 0x80) break;
            m *= 128;
            if (m > 2 ** 49) return -1;
        }
        if (n === 0 || n > MAX_PER_BEAT) return -1;
        if (bytes.length - i < 2 * n) return null;
        for (let k = 0; k < n; k++) if (!isValidCtrl(bytes[i + k])) return -1;
        let escapes = 0;
        for (let k = 0; k < n; k++) {
            const p = bytes[i + n + k];
            if ((p & 0x0f) === 15) escapes++;
            if ((p >>> 4) === 15) escapes++;
        }
        const total = i + 2 * n + 2 * escapes;
        return bytes.length < total ? null : total;
    }

    function createAcquirer(initial) {
        let state = cloneState(initial);
        return {
            getState: () => cloneState(state),
            setState: s => { state = cloneState(s); },
            reset: () => { state = blankState(); },
            accept(ctrl, x, y) {
                if (!isValidCtrl(ctrl) || x < 0 || x > 65535 || y < 0 || y > 65535) throw bad('mouse arg');
                const mods = (ctrl >>> 5) & 7;
                let stepCtrl = ctrl;
                if (isMotion(ctrl)) {
                    stepCtrl = motionCtrl(state, mods);
                    if (state.valid && state.x === x && state.y === y && state.mods === mods) return null;
                }
                applyStep(state, stepCtrl, x, y);
                return {ctrl: stepCtrl, x, y};
            },
        };
    }

    function ctrlFromEvent(kind, button, mods) {
        const btn = button === 'middle' || button === 1 ? 1 : (button === 'right' || button === 2 ? 2 : 0);
        let base;
        switch (kind) {
        case 'press': case 0: base = btn; break;
        case 'release': case 1: base = 0x04 | btn; break;
        case 'drag': case 2: base = 0x08 | btn; break;
        case 'move': case 3: base = 0x0b; break;
        case 'wheelUp': case 4: base = 0x10; break;
        case 'wheelDown': case 5: base = 0x11; break;
        case 'wheelLeft': case 6: base = 0x12; break;
        case 'wheelRight': case 7: base = 0x13; break;
        default: throw bad('mouse kind');
        }
        const m = !mods ? 0
            : ((mods.shift || mods.shiftKey ? 1 : 0) |
               ((mods.alt || mods.altKey ? 1 : 0) << 1) |
               ((mods.ctrl || mods.ctrlKey ? 1 : 0) << 2));
        return base | (m << 5);
    }

    function createLink() {
        const acq = createAcquirer();
        let txWire = blankState();
        let rxState = blankState();
        const pending = [];
        let rxBuf = new Uint8Array(0);

        function minRd(b, end) {
            return {
                b, i: 0, end,
                byte() { if (this.i >= this.end) throw bad('short'); return this.b[this.i++]; },
                var() {
                    let v = 0, m = 1;
                    for (;;) {
                        const x = this.byte();
                        v += (x & 127) * m;
                        if (x < 128) return v;
                        m *= 128;
                        if (m > 2 ** 49) throw bad('number');
                    }
                },
                take(n) {
                    if (n > this.end - this.i) throw bad('short');
                    this.i += n;
                    return this.b.subarray(this.i - n, this.i);
                },
            };
        }

        return {
            resetTx() { acq.reset(); txWire = blankState(); pending.length = 0; },
            resetRx() { rxState = blankState(); rxBuf = new Uint8Array(0); },
            txState: () => cloneState(txWire),
            rxState: () => cloneState(rxState),
            hasPending: () => pending.length > 0,
            pushStep(ctrl, x, y) {
                const st = acq.accept(ctrl, x | 0, y | 0);
                if (!st) return false;
                pending.push(st);
                return true;
            },
            push(kind, col, row, button, mods) {
                return this.pushStep(ctrlFromEvent(kind, button, mods), col, row);
            },
            flushBatch() {
                if (!pending.length) return null;
                const chunk = pending.splice(0, MAX_PER_BEAT);
                return encodeBeat(txWire, chunk);
            },
            decodeBatch(bytes) {
                const b = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
                const rd = minRd(b, b.length);
                const steps = decodeBeat(rd, rxState);
                if (rd.i !== rd.end) throw bad('mouse trailing');
                return steps;
            },
            decodeStream(chunk) {
                const inc = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
                if (inc.length) {
                    const merged = new Uint8Array(rxBuf.length + inc.length);
                    merged.set(rxBuf, 0);
                    merged.set(inc, rxBuf.length);
                    rxBuf = merged;
                }
                const out = [];
                let off = 0;
                while (off < rxBuf.length) {
                    const sub = rxBuf.subarray(off);
                    const len = peekBeatLen(sub);
                    if (len === null) break;
                    if (len < 0) { rxBuf = rxBuf.subarray(off); throw bad('mouse stream'); }
                    const rd = minRd(sub, len);
                    const steps = decodeBeat(rd, rxState);
                    for (let i = 0; i < steps.length; i++) out.push(steps[i]);
                    off += len;
                }
                if (off > 0) rxBuf = rxBuf.subarray(off);
                return out;
            },
        };
    }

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

    const api = {
        BEAT_SEC,
        IDLE_GAP_SEC,
        MAX_PER_BEAT,
        isValidCtrl,
        isMotion,
        isPress,
        isRelease,
        isWheel,
        blankState,
        cloneState,
        isUnused,
        motionCtrl,
        applyStep,
        encodeCheckpoint,
        decodeCheckpoint,
        encodeBeat,
        decodeBeat,
        skipBeat,
        peekBeatLen,
        createAcquirer,
        ctrlFromEvent,
        createLink,
        emptySample,
        fromBeats,
        fromSliceMoves,
    };

    if (root) root.thMouse = api;
    return api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
if (typeof module !== 'undefined' && module) module.exports = thMouse;
