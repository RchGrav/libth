// Reads recording format 5 and plays it forward and backward.
//
// This is the same reader as src/rec, for a browser. It has no access to a
// page: web/player.js draws what it reads. tests/rec5.rs checks it against
// the Rust reader.
//
// thRecording(inflate) gives a class. `inflate` turns one Zstandard frame
// into its bytes.
const thRecording = inflate => {
    'use strict';
    const SLICE = 240, LAYERS = 6, PAGE = 224;
    const BEAT_NS = 62500000, MAX_CELLS = 1 << 22;
    const utf8 = new TextDecoder();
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
        s: [0, 1].map(() => Array.from({length: LAYERS}, () => new Uint32Array(rows * cols))),
    });
    const clone = f => ({...f, s: f.s.map(layers => layers.map(a => a.slice()))});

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
        else for (let k = op === 233 ? 3 : op === 226 || op === 238 ? 2 : op >= 228 && op <= 236 ? 1 : 0; k > 0; k--) rd.var();
    }

    // One chunk record: 32 bytes of lead-in, then the body and its trailer.
    // Accepts both Format 5 (THK5) and Format 6 (THK6, with scroll index trailer).
    const BLANK_VISIBLE_ATTR = 16 | 64 | (7 << 8);
    function parseChunk(rec) {
        const magic = rec.length >= 4 ? utf8.decode(rec.subarray(0, 4)) : '';
        if (rec.length < 32 || (magic !== 'THK5' && magic !== 'THK6')) throw bad('chunk');
        const version = magic === 'THK6' ? 6 : 5;
        const view = new DataView(rec.buffer, rec.byteOffset, rec.byteLength);
        const start = view.getBigUint64(4, true);
        const base = rec[20] === 255 ? null : {ns: view.getBigUint64(12, true), slice: rec[20]};
        const map = view.getUint16(21, true), rawLength = view.getUint32(23, true);
        const data = rec.subarray(32, 32 + view.getUint32(28, true));
        const raw = rec[27] === 1 ? inflate(data) : rec[27] === 0 ? data : null;
        if (!raw || raw.length !== rawLength || rawLength < 4) throw bad('chunk');
        const end = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
        const bodyLength = rawLength - 4 - end.getUint32(rawLength - 4, true);
        if (bodyLength < 0) throw bad('trailer');
        const t = new Rd(raw, bodyLength, rawLength - 4);
        // Number 0 is the empty cell; 1 to 95 are ASCII 0x20 to 0x7e.
        const glyphs = [''];
        for (let c = 0x20; c < 0x7f; c++) glyphs.push(String.fromCharCode(c));
        for (let n = t.var(); n > 0; n--) glyphs.push(utf8.decode(t.take(t.var())));
        const offsets = [];
        for (let n = t.byte(); n > 0; n--) {
            const offset = end.getUint32(t.i, true);
            t.take(4);
            if (offset > bodyLength) throw bad('trailer');
            offsets.push(offset);
        }
        if (version >= 6) {
            const slen = end.getUint32(t.i, true);
            t.take(4);
            t.take(slen);
        }
        if (!offsets.length || offsets.length > 16 || t.i !== t.end) throw bad('trailer');
        return {version, start, base, map, raw, bodyLength, offsets, glyphs};
    }

    // Tags of the notes: what a move replaced, kept to step backward. A
    // note is words on a stack with its tag last. Tags 0 and 1 are a cell
    // of that screen.
    const N_CURSOR = 2, N_FLAGS = 3, N_SCREEN = 4, N_BIG = 5;

    // `starts`: when each chunk starts, ascending, in nanoseconds from the
    // recording's first moment. `fetch(start)` gives the record of the
    // chunk that starts then.
    return class Recording {
        constructor(starts, fetch) {
            this.starts = starts;
            this.fetch = fetch;
            this.chunks = new Map();
            this.full = null;
            this.index = this.slice = -1;
            this.bells = 0;
            // What changed since the page last drew: every row, or these rows.
            this.all = true;
            this.rows = new Uint8Array(0);
        }

        chunk(index) {
            let c = this.chunks.get(index);
            if (c) this.chunks.delete(index);
            else {
                if (this.chunks.size === 3) this.chunks.delete(this.chunks.keys().next().value);
                c = parseChunk(this.fetch(index));
            }
            this.chunks.set(index, c);
            return c;
        }

        // Terminal width at `seconds`, caching each chunk's keyframes and
        // resize moves on first read without seeking or altering state.
        width(seconds = 0) {
            if (!this.starts.length) return 0;
            if (!this.widths) this.widths = new Map();
            const now = Math.max(0, seconds) * 1e9;
            let start = this.starts[0];
            for (const s of this.starts) if (s <= now) start = s;
            let list = this.widths.get(start);
            if (!list) {
                const c = this.chunk(start);
                list = [];
                for (let s = 0; s < c.offsets.length; s++) {
                    const rd = new Rd(c.raw, c.offsets[s], s + 1 < c.offsets.length ? c.offsets[s + 1] : c.bodyLength);
                    let beat = 0;
                    list.push([start + s * SLICE * BEAT_NS, keyframe(rd, null, true)]);
                    while (rd.i < rd.end) {
                        const op = rd.byte();
                        if (op === 243) break;
                        if (op === 224) beat++;
                        else if (op === 225) beat += rd.var();
                        else if (op === 238) { rd.var(); list.push([start + (s * SLICE + beat) * BEAT_NS, rd.var()]); }
                        else skipOp(rd, op);
                    }
                }
                this.widths.set(start, list);
            }
            let w = list[0][1];
            for (const [t, cols] of list) if (t <= now) w = cols;
            return w;
        }

        // The full keyframe of a slice, kept: the keyframes after it are
        // differences from it.
        fullAt(index, c, slice) {
            const key = index + '/' + slice;
            if (!this.full || this.full.key !== key) {
                if (slice >= c.offsets.length || !(c.map >> slice & 1)) throw bad('no full keyframe');
                const rd = new Rd(c.raw, c.offsets[slice], c.bodyLength);
                this.full = {key, frame: keyframe(rd, null), pos: rd.i};
            }
            return this.full;
        }

        // Starts a slice: its keyframe, before any move.
        enter(index, slice) {
            const c = this.chunk(index);
            let at = slice;
            while (at >= 0 && !(c.map >> at & 1)) at--;
            let full;
            if (at >= 0) full = this.fullAt(index, c, at);
            else {
                if (!c.base) throw bad('no full keyframe');
                const other = index - Number(c.start - c.base.ns);
                full = this.fullAt(other, this.chunk(other), c.base.slice);
            }
            const end = slice + 1 < c.offsets.length ? c.offsets[slice + 1] : c.bodyLength;
            if (at === slice) {
                this.f = clone(full.frame);
                this.rd = new Rd(c.raw, full.pos, end);
            } else {
                this.rd = new Rd(c.raw, c.offsets[slice], end);
                this.f = keyframe(this.rd, full.frame);
            }
            Object.assign(this, {c, index, slice, v6: c.version >= 6, glyphs: c.glyphs, pen: [0, 0, 0, 0, 0, 0], page: 0, last: -1});
            this.notes = new Uint32Array(1024);
            this.n = 0;
            this.big = [];
            this.done = 0;
            this.inside = false;
            this.marks = [this.mark(0)];
            this.damage();
        }

        // Where a beat begins: enough to come back to it.
        mark(beat) {
            return {beat, pos: this.rd.i, n: this.n, big: this.big.length, pen: this.pen.slice(), page: this.page, last: this.last, total: -1};
        }

        damage() {
            this.all = true;
            if (this.rows.length < this.f.rows) this.rows = new Uint8Array(this.f.rows);
        }

        note(...words) {
            if (this.n + words.length > this.notes.length) {
                const next = new Uint32Array(this.notes.length * 2);
                next.set(this.notes);
                this.notes = next;
            }
            for (const w of words) this.notes[this.n++] = w;
        }

        putBlank() {
            const f = this.f;
            if (f.row >= f.rows || f.col >= f.cols) throw bad('write');
            const i = f.row * f.cols + f.col, layers = f.s[f.active], pen = this.pen;
            this.note(i, layers[0][i], layers[1][i], layers[2][i], layers[3][i], layers[4][i], layers[5][i], f.active);
            layers[0][i] = 0;
            layers[1][i] = 0;
            layers[2][i] = pen[2];
            layers[3][i] = 0;
            layers[4][i] = 0;
            layers[5][i] = 0;
            f.col++;
            this.last = -2;
            this.rows[f.row] = 1;
        }

        put(g) {
            const f = this.f;
            if (f.row >= f.rows || f.col >= f.cols) throw bad('write');
            // As in src/rec/play.rs: a number past this chunk's code page,
            // left by the recorder before 4d98304, is drawn as an empty cell.
            if (g >= this.glyphs.length) g = 0;
            const i = f.row * f.cols + f.col, layers = f.s[f.active], pen = this.pen;
            this.note(i, layers[0][i], layers[1][i], layers[2][i], layers[3][i], layers[4][i], layers[5][i], f.active);
            layers[0][i] = g;
            for (let l = 1; l < LAYERS; l++) layers[l][i] = pen[l];
            f.col++;
            this.last = g;
            this.rows[f.row] = 1;
        }

        scroll(top, bottom, k, gone) {
            const f = this.f;
            const a = top * f.cols, b = (bottom + 1) * f.cols, n = Math.abs(k) * f.cols;
            const left = [];
            f.s[f.active].forEach((layer, l) => {
                if (gone) {
                    // Put back what left.
                    if (k > 0) layer.copyWithin(a + n, a, b - n).set(gone[l], a);
                    else layer.copyWithin(a, a + n, b).set(gone[l], b - n);
                } else if (k > 0) {
                    left.push(layer.slice(a, a + n));
                    layer.copyWithin(a, a + n, b).fill(0, b - n, b);
                } else {
                    left.push(layer.slice(b - n, b));
                    layer.copyWithin(a + n, a, b - n).fill(0, a, a + n);
                }
            });
            this.rows.fill(1, top, bottom + 1);
            return left;
        }

        apply(op) {
            const f = this.f, rd = this.rd;
            if (op < PAGE) return this.put(this.page * PAGE + op);
            switch (op) {
            case 226: {
                const row = f.row + rd.zig(), col = f.col + rd.zig();
                if (row < 0 || row >= f.rows || col < 0 || col > f.cols) throw bad('move');
                this.note(f.row, f.col, N_CURSOR);
                f.row = row;
                f.col = col;
                break;
            }
            case 227:
                if (f.row + 1 >= f.rows) throw bad('move');
                this.note(f.row, f.col, N_CURSOR);
                f.row++;
                f.col = 0;
                break;
            case 228: case 229: case 230: case 231: case 232:
                this.pen[op - 227] = rd.var();
                break;
            case 233: {
                const top = rd.var(), bottom = rd.var(), k = rd.zig();
                if (top > bottom || bottom >= f.rows || !k || Math.abs(k) > bottom - top + 1) throw bad('scroll');
                this.big.push({top, bottom, k, gone: this.scroll(top, bottom, k)});
                this.note(f.active, N_BIG);
                break;
            }
            case 234:
                if (this.last === -1) throw bad('repeat');
                for (let n = rd.var(); n > 0; n--) {
                    if (this.last === -2) this.putBlank();
                    else this.put(this.last);
                }
                break;
            case 235:
                this.page = rd.var();
                break;
            case 236:
                this.put(rd.var());
                break;
            case 237: // a character of the code page: the chunk's trailer has them all
                rd.take(rd.var());
                break;
            case 238: {
                const rows = rd.var(), cols = rd.var();
                if (!rows || !cols || rows > 65535 || cols > 65535 || rows * cols > MAX_CELLS) throw bad('size');
                this.big.push({frame: f});
                this.note(0, N_BIG);
                const next = blank(rows, cols);
                const n = Math.min(cols, f.cols);
                for (let s = 0; s < 2; s++) for (let l = 0; l < LAYERS; l++)
                    for (let r = 0; r < Math.min(rows, f.rows); r++)
                        next.s[s][l].set(f.s[s][l].subarray(r * f.cols, r * f.cols + n), r * cols);
                this.f = Object.assign(next, {active: f.active, flags: f.flags, extra: f.extra,
                    row: Math.min(f.row, rows - 1), col: Math.min(f.col, cols - 1)});
                this.damage();
                break;
            }
            case 239:
                this.note(f.flags, N_FLAGS);
                f.flags = rd.byte() & 15;
                break;
            case 240:
                this.bells++;
                break;
            case 241:
                this.note(f.active, N_SCREEN);
                f.active = rd.byte() & 1;
                this.all = true;
                break;
            case 242:
                this.big.push({extra: f.extra});
                this.note(0, N_BIG);
                f.extra = rd.take(rd.var()).slice();
                break;
            case 244: // one change begins or ends
                this.inside = !this.inside;
                break;
            case 245: // Format 6 normalized blank cell preserving pen fg/attr
                this.putBlank();
                break;
            default:
                throw bad('move ' + op);
            }
        }

        // How many moves a beat holds, from where it begins. The moves of
        // one change count as one.
        count(pos) {
            const rd = new Rd(this.rd.b, pos, this.rd.end);
            let n = 0, inside = false;
            while (rd.i < rd.end) {
                const op = rd.byte();
                if (op === 224 || op === 225 || op === 243) break;
                if (op === 244) {
                    inside = !inside;
                    if (inside) n++;
                    continue;
                }
                skipOp(rd, op);
                if (!inside) n++;
            }
            return n;
        }

        // Undoes notes, newest first, back to where a beat began.
        rewind(mark) {
            const notes = this.notes;
            while (this.n > mark.n) {
                const f = this.f, tag = notes[--this.n];
                if (tag < 2) {
                    const i = notes[this.n - 7], layers = f.s[tag];
                    for (let l = 0; l < LAYERS; l++) layers[l][i] = notes[this.n - 6 + l];
                    this.n -= 7;
                    // The write began where the cell is, and moved the cursor on.
                    f.row = Math.floor(i / f.cols);
                    f.col = i % f.cols;
                    this.rows[f.row] = 1;
                    if (tag !== f.active) this.all = true;
                } else if (tag === N_CURSOR) {
                    f.col = notes[--this.n];
                    f.row = notes[--this.n];
                } else if (tag === N_FLAGS) f.flags = notes[--this.n];
                else if (tag === N_SCREEN) {
                    f.active = notes[--this.n];
                    this.all = true;
                } else {
                    const screen = notes[--this.n], was = this.big.pop();
                    if (was.frame) {
                        this.f = was.frame;
                        this.damage();
                    } else if (was.gone) {
                        const active = f.active;
                        f.active = screen;
                        this.scroll(was.top, was.bottom, was.k, was.gone);
                        f.active = active;
                    } else f.extra = was.extra;
                }
            }
            this.rd.i = mark.pos;
            Object.assign(this, {pen: mark.pen.slice(), page: mark.page, last: mark.last, done: 0, inside: false});
        }

        // Brings the slice to a beat: every move of the beats before it,
        // and the first `part` (0 to 1) of the moves of the beat itself, so
        // that a player can spread a beat's moves across the beat's time.
        // It never stops within one change.
        to(beat, part) {
            const marks = this.marks;
            if (marks[marks.length - 1].beat > beat) {
                while (marks.length > 1 && marks[marks.length - 1].beat > beat) marks.pop();
                this.rewind(marks[marks.length - 1]);
            }
            const rd = this.rd;
            for (;;) {
                const top = marks[marks.length - 1];
                if (top.beat > beat) return;
                if (top.beat === beat && part < 1 && !this.inside) {
                    if (top.total < 0) top.total = this.count(top.pos);
                    const want = Math.floor(part * top.total);
                    if (this.done > want) this.rewind(top);
                    if (this.done >= want) return;
                }
                if (rd.i >= rd.end) return;
                const at = rd.i, op = rd.byte();
                if (op === 224 || op === 225) {
                    const next = top.beat + (op === 224 ? 1 : rd.var());
                    if (next > beat) {
                        rd.i = at;
                        return;
                    }
                    marks.push(this.mark(next));
                    this.done = 0;
                    this.inside = false;
                } else if (op === 243) { // the slice ends
                    rd.i = at;
                    return;
                } else {
                    if (!this.inside) this.done++; // one change counts once
                    this.apply(op);
                }
            }
        }

        // Shows the screen at `seconds` after the recording began, in
        // `this.f`. `smooth`: inside a beat, show the part of the beat's
        // moves that the time has reached; without it, the whole beat.
        show(seconds, smooth) {
            const now = Math.max(0, seconds) * 1e9;
            let index = this.starts[0], slice = 0, beat = -1, part = 1;
            for (const start of this.starts) if (start <= now) index = start;
            if (index <= now) {
                const beats = (now - index) / BEAT_NS, whole = Math.floor(beats);
                const slices = this.chunk(index).offsets.length;
                slice = Math.floor(whole / SLICE);
                if (slice >= slices) {
                    // Nothing changed between the chunk's last move and now.
                    slice = slices - 1;
                    beat = SLICE;
                } else {
                    beat = whole % SLICE;
                    part = smooth ? beats - whole : 1;
                }
            }
            if (index !== this.index || slice !== this.slice) this.enter(index, slice);
            this.to(beat, part);
            return this.f;
        }
    };
};
if (typeof module !== 'undefined') module.exports = thRecording;
