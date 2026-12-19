// Decode the chunk header, keyframes and trailer for the recording player.
const thChunk = (inflate, LAYERS, MAX_CELLS) => {
    const MAX_RAW = 64 * 1024 * 1024;
    const utf8 = new TextDecoder();
    const mouse = typeof thMouse === 'undefined' ? require('./mouse.js') : thMouse;
    const observable = op => !(op >= 228 && op <= 232 || op === 235 || op === 237 || op === 248 || op === 249);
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
            let bits = 0n;
            for (let i = 0; i < 10; i++) {
                const b = this.byte();
                if (i === 9 && b > 1) throw bad('wrap bits');
                bits |= BigInt(b & 127) << BigInt(i * 7);
                if (b < 128) return bits;
            }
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

    // Keep one byte per cell in each occupied plane. Glyphs above 255 and
    // attributes such as width allocate a bank only when first used.
    const access = {
        get(layer, key) {
            if (typeof key === 'string' && key.length && key[0] >= '0' && key[0] <= '9')
                return +key < layer.length ? layer.read(+key) : undefined;
            return layer[key];
        },
        set(layer, key, value) {
            if (typeof key !== 'string' || !Number.isInteger(+key) || +key < 0 || +key >= layer.length)
                throw bad('cell');
            layer.write(+key, value);
            return true;
        }
    };

    class Layer {
        constructor(length, planes = []) {
            this.length = length;
            this.planes = planes;
            return new Proxy(this, access);
        }
        read(i) {
            const p = this.planes;
            if (!p.length) return 0;
            if (p.length === 1) return p[0][i];
            let v = p[0][i] + 256 * p[1][i];
            if (p.length > 2) v += 65536 * p[2][i];
            if (p.length > 3) v += 16777216 * p[3][i];
            return v;
        }
        reserve(count) {
            const p = this.planes;
            while (p.length < count) p.push(new Uint8Array(this.length));
        }
        write(i, value) {
            const p = this.planes;
            if (!value && !p.length) return;
            if (value > 255 || !p.length) this.reserve(Math.ceil((32 - Math.clz32(value)) / 8));
            for (let l = 0; l < p.length; l++) {
                p[l][i] = value;
                value >>>= 8;
            }
        }
        fill(value, from = 0, to = this.length) {
            this.reserve(Math.ceil((32 - Math.clz32(value)) / 8));
            for (const plane of this.planes) {
                plane.fill(value, from, to);
                value >>>= 8;
            }
            return this;
        }
        slice(start = 0, end = this.length) {
            const length = Math.max(0, Math.min(end, this.length) - start);
            return new Layer(length, this.planes.map(p => p.slice(start, end)));
        }
        subarray(start = 0, end = this.length) {
            const length = Math.max(0, Math.min(end, this.length) - start);
            return new Layer(length, this.planes.map(p => p.subarray(start, end)));
        }
        copyWithin(target, start, end) {
            for (const p of this.planes) p.copyWithin(target, start, end);
            return this;
        }
        set(other, start = 0) {
            if (start < 0 || start + other.length > this.length) throw bad('layer');
            if (!other.planes) {
                for (let i = 0; i < other.length; i++) this.write(start + i, other[i]);
                return;
            }
            this.reserve(other.planes.length);
            this.planes.forEach((plane, i) => {
                if (other.planes[i]) plane.set(other.planes[i], start);
                else plane.fill(0, start, start + other.length);
            });
        }
        some(fn) {
            for (let i = 0; i < this.length; i++) if (fn(this.read(i), i, this)) return true;
            return false;
        }
        forEach(fn) {
            for (let i = 0; i < this.length; i++) fn(this.read(i), i, this);
        }
        *[Symbol.iterator]() {
            for (let i = 0; i < this.length; i++) yield this.read(i);
        }
    }

    const blank = (rows, cols) => ({
        rows, cols, active: 0, row: 0, col: 0, flags: 1, extra: new Uint8Array(0),
        mouse: mouse.blankState(),
        s: [0, 1].map(() => Array.from({length: LAYERS}, () => new Layer(rows * cols))),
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
        if (!rows || !cols || rows > 65535 || cols > 65535 || len > MAX_CELLS) throw bad('size');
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
        if (op === 237 || op === 242) rd.take(rd.var());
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
        if (size <= bytes.length || size > Math.min(MAX_RAW, bytes.length * 128 + 65536))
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

    // Seek by beat and operation ordinal. For a scroll inside an atomic
    // update, the byte position disambiguates multiple evictions at once.
    function scrolls(chunk) {
        const refs = [];
        const rd = new Rd(chunk.raw, chunk.offsets[0], chunk.bodyLength);
        let screen = (rd.b[rd.i] >> 1) & 1;
        const sizes = new Rd(rd.b, rd.i + 1, rd.end);
        let height = sizes.var();
        keyframe(rd, null, true);
        let beat = 0, ordinal = 0, inside = false;
        while (rd.i < rd.end) {
            const pos = rd.i, op = rd.byte();
            if (op === 243) break;
            if (op === 224 || op === 225) {
                beat += op === 224 ? 1 : rd.var();
                if (beat >= 3840) throw bad('beat');
                ordinal = 0;
                inside = false;
                continue;
            }
            if (op === 244) {
                inside = !inside;
                if (!inside) ordinal++;
                continue;
            }
            const add = (top, bottom, k, explicit, wraps = 0n) => {
                const move = inside || bottom === 65534 ? 0x80000000 + pos : ordinal;
                refs.push({offset: beat * 62500000, move, screen, top, bottom, k, explicit, wraps});
            };
            switch (op) {
            case 233: case 247: {
                const top = rd.var(), bottom = rd.var(), k = rd.zig();
                if (top > bottom || bottom >= height || !k || Math.abs(k) > bottom - top + 1) throw bad('scroll');
                add(top, bottom, k, true, op === 247 ? rd.wrapBits() : 0n);
                break;
            }
            case 238:
                height = rd.var();
                add(height, 65534, 0, true, BigInt(rd.var()));
                break;
            case 241:
                screen = rd.byte() & 1;
                add(0, 0, 0, true);
                break;
            case 242: {
                const b = rd.take(rd.var());
                if (b.length < 5 || b[0] || b[1] !== 66 || b[2] !== 77 || b[3] !== 54) break;
                const view = new DataView(b.buffer, b.byteOffset, b.length);
                if (b[4] === 65 && b.length === 7) add(view.getUint16(5, true), 65535, 0, false);
                break;
            }
            default:
                skipOp(rd, op);
            }
            if (!inside) ordinal++;
        }
        return refs;
    }

    function parseChunk(rec) {
        const magic = rec.length >= 4 ? utf8.decode(rec.subarray(0, 4)) : '';
        if (rec.length < 32 || magic !== 'THK6') throw bad('chunk');
        const version = 6;
        const view = new DataView(rec.buffer, rec.byteOffset, rec.byteLength);
        const start = view.getBigUint64(4, true);
        const base = rec[20] === 255 ? null : {ns: view.getBigUint64(12, true), slice: rec[20]};
        const map = view.getUint16(21, true), rawLength = view.getUint32(23, true);
        const stored = view.getUint32(28, true);
        if (stored > rawLength || rawLength > MAX_RAW || stored > rec.length - 32) throw bad('chunk size');
        const data = rec.subarray(32, 32 + stored);
        let raw = rec[27] === 1 ? inflate(data, new Uint8Array(rawLength)) : rec[27] === 0 ? data : null;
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
        if (offsets.length !== 1 || t.i !== t.end || map !== (base ? 0 : 1)) throw bad('trailer');
        let history;
        return {version, start, base, map, raw, bodyLength, offsets, glyphs,
            get scrolls() { return history ??= scrolls(this); }};
    }

    return {Rd, bad, blank, clone, keyframe, skipOp, parseChunk, observable};
};
if (typeof module !== 'undefined') module.exports = thChunk;
