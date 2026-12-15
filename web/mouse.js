// Format 6 mouse decoder. The live link and playback spline are separate modules.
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

    const unzigNibble = n => (n >>> 1) ^ -(n & 1);

    function decodeCheckpoint(rd) {
        const b0 = rd.byte();
        if (b0 & 0x80) throw bad('mouse checkpoint');
        const valid = (b0 & 1) !== 0, held = (b0 >>> 1) & 7, mods = (b0 >>> 4) & 7;
        const raw = rd.take(4);
        const x = raw[0] | (raw[1] << 8), y = raw[2] | (raw[3] << 8);
        if (!valid && (x !== 0 || y !== 0)) throw bad('mouse checkpoint');
        return {valid, held, mods, x, y};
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
        decodeCheckpoint,
        decodeBeat,
        skipBeat,
    };

    if (root) root.thMouse = api;
    return api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
if (typeof module !== 'undefined' && module) {
    module.exports = thMouse;
    require('./mouse_link.js');
    require('./trajectory.js');
}
