// Extend the decoder only when this feature ships in the page.
(function(mouse) {
    const {MAX_PER_BEAT,blankState,cloneState,isMotion,isValidCtrl,applyStep,motionCtrl,decodeBeat}=mouse;
    const bad=what=>new Error('Recording: '+what);
    function putVar(out, n) {
        let v = n >>> 0;
        while (v >= 0x80) { out.push((v & 0x7f) | 0x80); v >>>= 7; }
        out.push(v);
    }

    const zigNibble = d => (d >= -7 && d <= 7) ? (((d << 1) ^ (d >> 31)) & 0x0f) : 15;
    function encodeCheckpoint(s) {
        const b0 = (s.valid ? 1 : 0) | ((s.held & 7) << 1) | ((s.mods & 7) << 4);
        const x = s.valid ? (s.x & 0xffff) : 0, y = s.valid ? (s.y & 0xffff) : 0;
        return Uint8Array.of(b0, x & 255, (x >>> 8) & 255, y & 255, (y >>> 8) & 255);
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

    Object.assign(mouse,{encodeCheckpoint,encodeBeat,peekBeatLen,createAcquirer,ctrlFromEvent,createLink});
})(typeof thMouse==='undefined'?require('./mouse.js'):thMouse);
