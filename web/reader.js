// Reads Format 6 recordings and plays them forward and backward.
//
// This is the same reader as src/rec, for a browser. It has no access to a
// page: web/player.js draws what it reads. tests/rec6.rs checks it against
// the Rust reader.
//
// thRecording(inflate) gives a class. `inflate` turns one Zstandard frame
// into its bytes.
const thRecording = inflate => {
    'use strict';
    const SLICE = 3840, LAYERS = 6, PAGE = 224;
    const BEAT_NS = 62500000, MAX_CELLS = 1 << 22;
    const decode = typeof thChunk === 'undefined' ? require('./chunk.js') : thChunk;
    const mouse = typeof thMouse === 'undefined' ? require('./mouse.js') : thMouse;
    const {Rd, bad, blank, clone, keyframe, skipOp, parseChunk, observable} = decode(inflate, LAYERS, MAX_CELLS);

    // Tags of the notes: what a move replaced, kept to step backward. A
    // note is a stack of reverse varints with its tag last. Tags 0 and 1 are a cell
    // of that screen.
    const N_CURSOR = 2, N_FLAGS = 3, N_SCREEN = 4, N_BIG = 5;

    // `starts`: when each chunk starts, ascending, in nanoseconds from the
    // recording's first moment. `fetch(start)` gives the record of the
    // chunk that starts then.
    return class Recording {
        constructor(starts, fetch, endNs = Infinity) {
            this.endNs = endNs;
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

        // Decode move boundaries once per cached chunk without playing the moves.
        activity(index) {
            const c = this.chunk(index);
            if (c.activity) return c.activity;
            const times = [];
            for (let s = 0; s < c.offsets.length; s++) {
                const rd = new Rd(c.raw, c.offsets[s], c.offsets[s + 1] ?? c.bodyLength);
                let time = index + s * SLICE * BEAT_NS;
                keyframe(rd, null, true);
                while (rd.i < rd.end) {
                    const op = rd.byte();
                    if (op === 243) break;
                    if (op === 224) time += BEAT_NS;
                    else if (op === 225) time += rd.var() * BEAT_NS;
                    else {
                        if (op !== 237 && op !== 244 && op !== 249 && times[times.length - 1] !== time)
                            times.push(time);
                        skipOp(rd, op);
                    }
                }
            }
            return c.activity = times;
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
            Object.assign(this, {c, index, slice, glyphs: c.glyphs, pen: [0, 0, 0, 0, 0, 0], page: 0, last: -1, xor: false});
            this.mouseSlice = mouse.fromSliceMoves?.(this.f.mouse, Rd, skipOp, c.raw, this.rd.i, end, this, keyframe);
            this.notes = new Uint8Array(1024);
            this.steps = [];
            this.n = 0;
            this.big = [];
            this.done = this.ordinal = 0;
            this.partial = false;
            this.inside = false;
            this.marks = [this.mark(0)];
            this.damage();
        }

        // Where a beat begins: enough to come back to it.
        mark(beat) {
            return {beat, pos: this.rd.i, n: this.n, big: this.big.length, pen: this.pen.slice(), page: this.page, last: this.last, xor: this.xor, total: -1};
        }

        damage() {
            this.all = true;
            if (this.rows.length < this.f.rows) this.rows = new Uint8Array(this.f.rows);
        }

        note(...words) {
            if (this.n + words.length * 5 > this.notes.length) {
                const next = new Uint8Array(this.notes.length * 2);
                next.set(this.notes);
                this.notes = next;
            }
            for (let w of words) {
                this.notes[this.n++] = w & 127;
                while (w >>>= 7) this.notes[this.n++] = 128 | (w & 127);
            }
        }

        pop() {
            let value = 0, b;
            do {
                b = this.notes[--this.n];
                value = 128 * value + (b & 127);
            } while (b & 128);
            return value;
        }

        put(g) {
            const f = this.f;
            if (f.row >= f.rows || f.col >= f.cols) throw bad('write');
            const i = f.row * f.cols + f.col, layers = f.s[f.active], pen = this.pen;
            if (!this.xor) throw bad('missing XOR marker');
            const id = (g ^ layers[0][i]) >>> 0;
            if (id >= this.glyphs.length) throw bad('glyph');
            this.note(i, g, pen[1], pen[2], pen[3], pen[4], pen[5], f.active);
            layers[0][i] = id;
            for (let l = 1; l < LAYERS; l++) layers[l][i] = (layers[l][i] ^ pen[l]) >>> 0;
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
            case 233: case 247: {
                const top = rd.var(), bottom = rd.var(), k = rd.zig();
                if (op === 247) rd.wrapBits();
                if (top > bottom || bottom >= f.rows || !k || Math.abs(k) > bottom - top + 1) throw bad('scroll');
                this.big.push({top, bottom, k, gone: this.scroll(top, bottom, k)});
                this.note(f.active, N_BIG);
                break;
            }
            case 234:
                if (this.last === -1) throw bad('repeat');
                let count = rd.var();
                if (!this.inside) {
                    this.partial = this.done + count > this.limit;
                    count = Math.min(count, this.limit - this.done);
                    this.done += count;
                }
                for (let n = count; n > 0; n--) {
                    this.put(this.last);
                }
                break;
            case 235:
                this.page = rd.var();
                break;
            case 236:
                this.put(rd.var());
                break;
            case 237: { // a character of the code page: trailer has them in sealed chunks; live stream defines inline
                const def = rd.take(rd.var());
                if (this.defining) this.glyphs.push(new TextDecoder().decode(def));
                break;
            }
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
                    mouse: mouse.cloneState(f.mouse),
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
            case 249:
                this.xor = true;
                break;
            case 248:
                this.big.push({mouse: mouse.cloneState(f.mouse)});
                this.note(0, N_BIG);
                mouse.decodeBeat(rd, f.mouse);
                break;
            default:
                throw bad('move ' + op);
            }
        }

        // How many moves a beat holds, from where it begins. The moves of
        // one change count as one.
        count(pos, visit) {
            const rd = new Rd(this.rd.b, pos, this.rd.end);
            let n = 0, inside = false, ordinal = 0;
            while (rd.i < rd.end) {
                const op = rd.byte();
                if (op === 224 || op === 225 || op === 243) break;
                if (!inside && visit) visit(op, ordinal++, op === 226 && rd.b[rd.i] === 0);
                if (op === 244) {
                    inside = !inside;
                    if (inside) n++;
                    continue;
                }
                if (!inside && op === 234) { n += rd.var(); continue; }
                skipOp(rd, op);
                if (!inside && observable(op)) n++;
            }
            return n;
        }

        // Undoes notes, newest first, back to where a beat began.
        rewind(mark) {
            const notes = this.notes;
            while (this.n > mark.n) {
                const f = this.f, tag = notes[--this.n];
                if (tag < 2) {
                    const layers = f.s[tag], cell = this.saved ??= [];
                    for (let l = LAYERS; l-- > 0;) cell[l] = this.pop();
                    const i = this.pop();
                    for (let l = 0; l < LAYERS; l++) layers[l][i] = (layers[l][i] ^ cell[l]) >>> 0;
                    // The write began where the cell is, and moved the cursor on.
                    f.row = Math.floor(i / f.cols);
                    f.col = i % f.cols;
                    this.rows[f.row] = 1;
                    if (tag !== f.active) this.all = true;
                } else if (tag === N_CURSOR) {
                    f.col = this.pop();
                    f.row = this.pop();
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
                    } else if (was.mouse) f.mouse = was.mouse;
                    else f.extra = was.extra;
                }
            }
            if (!mark.ordinal) this.steps.length = 0;
            this.rd.i = mark.pos;
            Object.assign(this, {pen: mark.pen.slice(), page: mark.page, last: mark.last, xor: mark.xor,
                done: mark.done || 0, ordinal: mark.ordinal || 0, partial: false, inside: false});
        }

        // Brings the slice to a beat: every move of the beats before it,
        // and the first `part` (0 to 1) of the moves of the beat itself, so
        // that a player can spread a beat's moves across the beat's time.
        // It never stops within one change.
        to(beat, part, exact) {
            const marks = this.marks;
            const byte = exact >= 0x80000000 ? exact - 0x80000000 : -1;
            if (this.partial || (byte < 0 ? this.inside : this.rd.i > byte)) this.rewind(marks.at(-1));
            if (marks[marks.length - 1].beat > beat) {
                while (marks.length > 1 && marks[marks.length - 1].beat > beat) marks.pop();
                this.rewind(marks[marks.length - 1]);
            }
            const rd = this.rd;
            for (;;) {
                if (this.rd.i === byte) return;
                const top = marks[marks.length - 1];
                if (top.beat > beat) return;
                this.limit = Infinity;
                if (top.beat === beat && part < 1 && !this.inside) {
                    if (top.total < 0) top.total = this.count(top.pos);
                    const want = exact ?? Math.floor(part * top.total);
                    if (exact === undefined) this.limit = want;
                    const done = () => exact === undefined ? this.done : this.ordinal;
                    if (done() > want) {
                        const key = exact === undefined ? 'done' : 'ordinal';
                        while (this.steps.length && this.steps.at(-1)[key] > want) this.steps.pop();
                        this.rewind(this.steps.at(-1) || top);
                    }
                    if (done() >= want) return;
                }
                if (rd.i >= rd.end) return;
                const at = rd.i, op = rd.byte();
                if (op === 224 || op === 225) {
                    const next = top.beat + (op === 224 ? 1 : rd.var());
                    if (next > beat) {
                        rd.i = at;
                        return;
                    }
                    this.steps.length = 0;
                    marks.push(this.mark(next));
                    this.done = this.ordinal = 0;
                    this.inside = false;
                } else if (op === 243) { // the slice ends
                    rd.i = at;
                    return;
                } else {
                    if (!this.inside) {
                        this.ordinal++;
                        if (observable(op) && op !== 234) this.done++;
                    }
                    this.apply(op);
                    // Bound replay work when scrubbing dense output within one beat.
                    if (!(this.ordinal % 64) && !this.inside && !this.partial && this.steps.length < 1024)
                        this.steps.push({...this.mark(top.beat), done: this.done, ordinal: this.ordinal});
                }
            }
        }

        // Shows the screen at `seconds` after the recording began, in
        // `this.f`. `smooth`: inside a beat, show the part of the beat's
        // moves that the time has reached; without it, the whole beat.
        show(seconds, smooth) {
            const now = Math.round(Math.max(0, seconds) * 1e9);
            let index = this.starts[0], slice = 0, beat = -1, part = 1;
            let end = this.endNs;
            for (const start of this.starts) {
                if (start > now) { end = Math.min(end, start); break; }
                index = start;
            }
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
                    // A run or chunk can finish before its last beat ends.
                    const begin = index + whole * BEAT_NS;
                    if (smooth && now < end) part = (now - begin) / Math.min(BEAT_NS, end - begin);
                }
            }
            if (index !== this.index || slice !== this.slice) this.enter(index, slice);
            this.to(beat, part);
            return this.f;
        }

        // Reconstructed sub-cell pointer trajectory and held/modifier state at `seconds`.
        mouseAt(seconds = 0) {
            if (!this.starts.length) return mouse.emptySample();
            const sec = Math.max(0, seconds);
            const now = Math.round(sec * 1e9);
            let index = this.starts[0];
            for (const start of this.starts) if (start <= now) index = start;
            if (now < index) return mouse.emptySample();
            const slices = this.chunk(index).offsets.length;
            const beat = Math.min(Math.floor((now - index) / BEAT_NS), SLICE - 1);
            const slice = Math.min(Math.floor(beat / SLICE), slices - 1);
            if (index !== this.index || slice !== this.slice) this.enter(index, slice);
            return this.mouseSlice.atTime(sec, index + slice * SLICE * BEAT_NS);
        }
    };
};
if (typeof module !== 'undefined') module.exports = thRecording;
