// Cell XOR is applied in ASCII space. Translate the VT glyph IDs only at
// the boundary so the grid remains directly renderable by the compositor.
(function(root) {
    'use strict';
    const rgb = [32,64,0,128,0];
    const utf8Dec = new TextDecoder('utf-8', { fatal: true });
    function applySpatialXor(grid, payload, defGlyph) {
        if (!payload?.length) return;
        const cells = grid.rows * grid.cols, data = grid.data;
        let i = 0, at = 0, glyph = 0;
        grid.flat = null;
        const invalid = () => { throw new Error('invalid cell instruction'); };
        function byte() { return i < payload.length ? payload[i++] : invalid(); }
        function word() { return byte() + byte() * 256; }
        function number() {
            let v = 0;
            for (let n = 0; n <= 28; n += 7) {
                const b = byte();
                v += (b & 127) * 2 ** n;
                if (b < 128 && v <= 0xffffffff) return v;
            }
            invalid();
        }
        function xor(l, value) {
            data[at*6+l] ^= value;
        }
        function stepOrthogonal(pos) {
            const hdr = byte();
            const dir = hdr >>> 6, lo = hdr & 0x3f;
            const mag = lo < 63 ? lo + 1 : word();
            if (!mag || !grid.cols) invalid();
            const r = Math.floor(pos / grid.cols), c = pos % grid.cols;
            if (dir === 0) { if (mag > r) invalid(); return pos - mag * grid.cols; }
            if (dir === 1) { if (r + mag >= grid.rows) invalid(); return pos + mag * grid.cols; }
            if (dir === 2) { if (mag > c) invalid(); return pos - mag; }
            if (c + mag >= grid.cols) invalid();
            return pos + mag;
        }
        const palette = Array.from({length: 16}, () => [0,0,0,0,0]);
        let active = palette[0], nextSlot = 1;
        while (i < payload.length) {
            const b = byte();
            let count = 0;
            if (b < 128) { glyph = b; count = 1; }
            else if (b < 192) at += b - 127;
            else if (b < 224) count = b - 191;
            else if (b < 240) active = palette[b & 15];
            else if (b === 240) { glyph = 128 + number(); if (glyph > 0xffffffff) invalid(); count = 1; }
            else if (b === 241) at += word();
            else if (b === 242) at = stepOrthogonal(at);
            else if (b === 243) {
                const mask = byte();
                const style = [0,0,0,0,0];
                for (let l=0; l<5; l++) {
                    if (mask & rgb[l]) {
                        if (!(mask & (1 << l))) invalid();
                        style[l] = 257 + word() + byte() * 65536;
                    } else if (mask & (1 << l)) style[l] = number();
                }
                palette[nextSlot] = style;
                nextSlot = (nextSlot + 1) & 15;
                active = style;
            } else if (b === 245 && defGlyph) {
                const lead = byte();
                let s;
                if (lead >= 0xc2 && lead <= 0xf4) {
                    const n = lead >= 0xf0 ? 4 : lead >= 0xe0 ? 3 : 2;
                    const bytes = new Uint8Array(n);
                    bytes[0] = lead;
                    for (let k = 1; k < n; k++) bytes[k] = byte();
                    s = utf8Dec.decode(bytes);
                } else if (lead >= 1 && lead <= 0xc1) {
                    if (i + lead > payload.length) invalid();
                    s = utf8Dec.decode(payload.subarray(i, i + lead));
                    i += lead;
                } else if (lead === 0) {
                    const n = number();
                    if (!n || i + n > payload.length) invalid();
                    s = utf8Dec.decode(payload.subarray(i, i + n));
                    i += n;
                } else invalid();
                glyph = defGlyph(s) + 32;
                count = 1;
            } else if (b === 255 && i === payload.length) return;
            else invalid();
            if (at + count > cells) invalid();
            while (count--) {
                if (glyph) {
                    const old = data[at*6];
                    const w = ((old === 0 ? 0 : old + (old < 96 ? 31 : 32)) ^ glyph) >>> 0;
                    if ((w && w < 32) || w === 127) invalid();
                    xor(0, old ^ (w === 0 ? 0 : w - (w < 128 ? 31 : 32)));
                }
                for (let l = 1; l < 6; l++) if (active[l-1]) xor(l, active[l-1]);
                at++;
            }
        }
        invalid();
    }
    function decodeRunOps(grid, payload) {
        if (!payload?.length) return { ops: [], starts: [] };
        const cells = grid.rows * grid.cols;
        let i = 0, at = 0, glyph = 0;
        const invalid = () => { throw new Error('invalid cell instruction'); };
        function byte() { return i < payload.length ? payload[i++] : invalid(); }
        function word() { return byte() + byte() * 256; }
        function number() {
            let v = 0;
            for (let n = 0; n <= 28; n += 7) {
                const b = byte();
                v += (b & 127) * 2 ** n;
                if (b < 128 && v <= 0xffffffff) return v;
            }
            invalid();
        }
        function stepOrthogonal(pos) {
            const hdr = byte();
            const dir = hdr >>> 6, lo = hdr & 0x3f;
            const mag = lo < 63 ? lo + 1 : word();
            if (!mag || !grid.cols) invalid();
            const r = Math.floor(pos / grid.cols), c = pos % grid.cols;
            if (dir === 0) { if (mag > r) invalid(); return pos - mag * grid.cols; }
            if (dir === 1) { if (r + mag >= grid.rows) invalid(); return pos + mag * grid.cols; }
            if (dir === 2) { if (mag > c) invalid(); return pos - mag; }
            if (c + mag >= grid.cols) invalid();
            return pos + mag;
        }
        const palette = Array.from({length: 16}, () => [0,0,0,0,0]);
        let active = palette[0], nextSlot = 1;
        const ops = [];
        let done = false;
        while (i < payload.length) {
            const b = byte();
            let count = 0;
            if (b < 128) { glyph = b; count = 1; }
            else if (b < 192) at += b - 127;
            else if (b < 224) count = b - 191;
            else if (b < 240) active = palette[b & 15];
            else if (b === 240) { glyph = 128 + number(); if (glyph > 0xffffffff) invalid(); count = 1; }
            else if (b === 241) at += word();
            else if (b === 242) at = stepOrthogonal(at);
            else if (b === 243) {
                const mask = byte();
                const style = [0,0,0,0,0];
                for (let l = 0; l < 5; l++) {
                    if (mask & rgb[l]) {
                        if (!(mask & (1 << l))) invalid();
                        style[l] = 257 + word() + byte() * 65536;
                    } else if (mask & (1 << l)) style[l] = number();
                }
                palette[nextSlot] = style;
                nextSlot = (nextSlot + 1) & 15;
                active = style;
            } else if (b === 255 && i === payload.length) { done = true; break; }
            else invalid();
            if (at + count > cells) invalid();
            while (count--) {
                const st = active;
                ops.push([at++, glyph, st[0], st[1], st[2], st[3], st[4]]);
            }
        }
        if (!done) invalid();
        const starts = [];
        for (let m = 0; m < ops.length;) {
            starts.push(m);
            const wide = (ops[m][4] & 0x0800) !== 0 && m + 1 < ops.length &&
                ops[m + 1][0] === ops[m][0] + 1 && (ops[m + 1][4] & 0x1000) !== 0;
            m += wide ? 2 : 1;
        }
        return { ops, starts };
    }
    applySpatialXor.countRun = function(grid, payload) {
        if (!payload?.length) return 1;
        try { return Math.max(1, decodeRunOps(grid, payload).starts.length); }
        catch { return 1; }
    };
    applySpatialXor.peelRun = function(grid, payload, state) {
        if (!payload?.length) return { stopped: false, changed: false, count: 0 };
        const data = grid.data;
        const { ops, starts } = decodeRunOps(grid, payload);
        const k = starts.length;
        let changed = false;
        for (let j = k - 1; j >= 0; j--) {
            if (state && state.remaining <= 0) return { stopped: true, changed, count: k };
            const end = j + 1 < k ? starts[j + 1] : ops.length;
            for (let m = starts[j]; m < end; m++) {
                const op = ops[m], base = op[0] * 6;
                if (op[1]) {
                    const old = data[base];
                    const w = ((old === 0 ? 0 : old + (old < 96 ? 31 : 32)) ^ op[1]) >>> 0;
                    if ((w && w < 32) || w === 127) throw new Error('invalid cell instruction');
                    data[base] ^= old ^ (w === 0 ? 0 : w - (w < 128 ? 31 : 32));
                }
                for (let l = 1; l < 6; l++) if (op[l + 1]) data[base + l] ^= op[l + 1];
            }
            if (state) state.remaining--;
            grid.flat = null;
            changed = true;
        }
        return { stopped: state ? state.remaining <= 0 : false, changed, count: k };
    };
    root.thPinotCells = applySpatialXor;
    if (typeof module !== 'undefined') module.exports = applySpatialXor;
})(typeof globalThis !== 'undefined' ? globalThis : window);
