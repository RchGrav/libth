// Decode the chunk header, keyframes and trailer for the recording player.
const thChunk = (inflate, LAYERS, MAX_CELLS) => {
    const utf8 = new TextDecoder();
    const mouse = typeof thMouse === 'undefined' ? require('./mouse.js') : thMouse;
    const observable = op => !(op >= 228 && op <= 232 || op === 235 || op === 237 || op === 248);
    const bad = what => new Error('Recording: ' + what);

    // Every read is checked: the bytes are not trusted.
    class Rd {
        constructor(b, i, end) {
            this.b = b;
            this.i = i;
            this.end = end;
        }
        byte() {
            if (this.i >= this.end) throw bad('short');
            return this.b[this.i++];
        }
        var() {
            let v = 0, m = 1;
            for (;;) {
                const x = this.byte();
                v += (x & 127) * m;
                if (x < 128) return v;
                m *= 128;
                if (m > 2 ** 49) throw bad('number');
            }
        }
        wrapBits() {
            for (let i = 0; i < 10; i++) if (this.byte() < 128) return;
            throw bad('wrap bits');
        }
        zig() {
            const v = this.var();
            return v % 2 ? -(v + 1) / 2 : v / 2;
        }
        take(n) {
            if (n > this.end - this.i) throw bad('short');
            this.i += n;
            return this.b.subarray(this.i - n, this.i);
        }
    }

    const blank = (rows, cols) => ({
        rows, cols, active: 0, row: 0, col: 0, flags: 1, extra: new Uint8Array(0),
        mouse: mouse.blankState(),
        s: [0, 1].map(() => Array.from({length: LAYERS}, () => new Uint32Array(rows * cols))),
    });
    const clone = f => ({
        ...f,
        mouse: mouse.cloneState(f.mouse),
        s: f.s.map(layers => layers.map(a => a.slice())),
    });

    function runs(rd, a, i, end) {
        while (i < end) {
            const n = rd.var(), v = rd.var();
            if (!n || n > end - i) throw bad('run');
            if (a) a.fill(v, i, i + n);
            i += n;
        }
    }

    // One keyframe; with `skip`, skips the layers and returns `cols`.
    function keyframe(rd, base, skip) {
        const flags = rd.byte();
        const rows = rd.var(), cols = rd.var(), row = rd.var(), col = rd.var(), len = rows * cols;
        if (rows > 65535 || cols > 65535 || len > MAX_CELLS) throw bad('size');
        let f = null;
        if (!skip) {
            if (flags & 1) f = blank(rows, cols);
            else {
                if (!base || base.rows !== rows || base.cols !== cols) throw bad('keyframe');
                f = clone(base);
            }
            Object.assign(f, {active: flags >> 1 & 1, flags: flags >> 3 & 15, row, col});
        }
        if (flags & 4) { const ex = rd.take(rd.var()); if (f) f.extra = ex.slice(); }
        if (flags & 128) { const m = mouse.decodeCheckpoint(rd); if (f) f.mouse = m; }
        for (let k = 0; k < 2 * LAYERS; k++) {
            const a = f ? f.s[k < LAYERS ? 0 : 1][k % LAYERS] : null;
            if (flags & 1) { runs(rd, a, 0, len); continue; }
            for (let pos = 0; pos < len;) {
                pos += rd.var();
                if (pos > len) throw bad('difference');
                if (pos === len) break;
                const n = rd.var();
                if (!n || n > len - pos) throw bad('difference');
                runs(rd, a, pos, pos + n);
                pos += n;
            }
        }
        return f || cols;
    }

    function skipOp(rd, op) {
        if (op === 237 || op === 242 || op === 246) rd.take(rd.var());
        else if (op === 239 || op === 241) rd.byte();
        else if (op === 247) { skipOp(rd, 233); rd.wrapBits(); }
        else if (op === 248) mouse.skipBeat(rd);
        else for (let k = op === 233 ? 3 : op === 226 || op === 238 ? 2 : op >= 228 && op <= 236 ? 1 : 0; k > 0; k--) rd.var();
    }

    // One chunk record: 32 bytes of lead-in, then the body and its trailer.
    const BLANK_VISIBLE_ATTR = 16 | 64 | (7 << 8);
    // Restore the original move addresses before applying slice and history offsets.
    function overwriteBody(bytes) {
        const rd = new Rd(bytes, 0, bytes.length);
        const size = rd.var();
        if (size <= bytes.length || size > Math.min(2 ** 30, bytes.length * 128 + 65536))
            throw bad('overwrite size');
        const out = new Uint8Array(size);
        let at = 0;
        for (;;) {
            const n = rd.var();
            if (n > size - at) throw bad('overwrite prefix');
            out.set(rd.take(n), at);
            at += n;
            if (rd.i === rd.end) {
                if (at !== size) throw bad('overwrite end');
                return out;
            }
            const count = rd.var(), period = rd.var();
            if (!n || count < 4 || count > (size - at) / 4 || !period || period > count)
                throw bad('overwrite run');
            const deltas = rd.take(period);
            let glyph = out[at - 1];
            for (let i = 0; i < count; i++) {
                glyph ^= deltas[i % period];
                if (glyph >= 224) throw bad('overwrite glyph');
                out[at++] = 226;
                out[at++] = 0;
                out[at++] = 1;
                out[at++] = glyph;
            }
        }
    }

    function parseChunk(rec) {
        const magic = rec.length >= 4 ? utf8.decode(rec.subarray(0, 4)) : '';
        if (rec.length < 32 || magic !== 'THK6') throw bad('chunk');
        const version = 6;
        const view = new DataView(rec.buffer, rec.byteOffset, rec.byteLength);
        const start = view.getBigUint64(4, true);
        const base = rec[20] === 255 ? null : {ns: view.getBigUint64(12, true), slice: rec[20]};
        const map = view.getUint16(21, true), rawLength = view.getUint32(23, true);
        const data = rec.subarray(32, 32 + view.getUint32(28, true));
        let raw = rec[27] === 1 ? inflate(data) : rec[27] === 0 ? data : null;
        if (!raw || raw.length !== rawLength || rawLength < 4) throw bad('chunk');
        const end = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
        let bodyLength = rawLength - 4 - end.getUint32(rawLength - 4, true);
        if (bodyLength < 0) throw bad('trailer');
        const t = new Rd(raw, bodyLength, rawLength - 4);
        // Number 0 is the empty cell; 1 to 95 are ASCII 0x20 to 0x7e.
        const glyphs = [''];
        for (let c = 0x20; c < 0x7f; c++) glyphs.push(String.fromCharCode(c));
        for (let n = t.var(); n > 0; n--) glyphs.push(utf8.decode(t.take(t.var())));
        const offsets = [];
        const slices = t.byte();
        if (slices & 128) {
            raw = overwriteBody(raw.subarray(0, bodyLength));
            bodyLength = raw.length;
        }
        for (let n = slices & 127; n > 0; n--) {
            const offset = end.getUint32(t.i, true);
            t.take(4);
            if (offset > bodyLength) throw bad('trailer');
            offsets.push(offset);
        }
        const slen = end.getUint32(t.i, true);
        t.take(4);
        const scrollBytes = t.take(slen);
        if (!offsets.length || offsets.length > 16 || t.i !== t.end) throw bad('trailer');
        return {version, start, scrollBytes, base, map, raw, bodyLength, offsets, glyphs};
    }

    return {Rd, bad, blank, clone, keyframe, skipOp, parseChunk, observable};
};
if (typeof module !== 'undefined') module.exports = thChunk;
