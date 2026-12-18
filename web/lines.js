// Plays the lines of a recording: the moments its archive holds as lines
// of text (logical spans, SPEC.md §1.1), laid out at a terminal size the
// page chooses, 80 columns by 25 rows until it chooses another. The
// tallest is 43 rows: src/rec/page_lines.rs, which writes the block this
// reads, holds enough lines for that.
//
// The layout is the archive reader's (layout_viewport in src/layout.rs,
// with anchor 0): the newest line's last row is the bottom row, as a
// console shows its end, and a line wraps where its next glyph would pass
// the last column. tests/page_lines.rs checks the two against each other.
//
// A screen it gives has the shape of one from web/reader.js, so
// web/player.js draws either. thLines() gives the class.
const thLines = () => {
    'use strict';
    const LAYERS = 6, BEAT_NS = 62500000, MAX_TEXT = 4096;
    const utf8 = new TextDecoder();
    const bad = what => new Error('Lines: ' + what);

    class Rd {
        constructor(b) {
            this.b = b;
            this.i = 0;
        }
        byte() {
            if (this.i >= this.b.length) throw bad('short');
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
        take(n) {
            if (n > this.b.length - this.i) throw bad('short');
            this.i += n;
            return this.b.subarray(this.i - n, this.i);
        }
    }

    // `a` with `removed` items at `start` replaced by `items`. A spread
    // argument list has a limit; a line can be longer.
    function replace(a, start, removed, items) {
        if (items.length < 4096) {
            a.splice(start, removed, ...items);
            return a;
        }
        return a.slice(0, start).concat(Array.from(items), a.slice(start + removed));
    }

    // The first index in `a` (ascending) whose value is not below `v`.
    function lower(a, v, lo = 0, hi = a.length) {
        while (lo < hi) {
            const mid = (lo + hi) >> 1;
            if (a[mid] < v) lo = mid + 1;
            else hi = mid;
        }
        return lo;
    }

    return class Lines {
        constructor(bytes) {
            const rd = new Rd(bytes);
            // [start, end, 0 for lines of text or 1 for a screen], in order.
            this.spans = Array.from({length: rd.var()}, () => {
                const start = rd.var(), end = start + rd.var();
                return [start, end, rd.byte()];
            });
            // Where each run's beats count from, in order.
            this.runs = Array.from({length: rd.var()}, () => rd.var());
            // A screen's glyph 0 is an empty cell; glyph n of the block is n + 1.
            this.width = [0];
            this.glyphs = [''];
            for (let n = rd.var(); n > 0; n--) {
                this.width.push(rd.byte());
                this.glyphs.push(utf8.decode(rd.take(rd.var())));
            }
            this.styles = Array.from({length: rd.var()}, () => [rd.var(), rd.var(), rd.var(), rd.var()]);
            this.edits = [];
            this.lineEdits = Array.from({length: rd.var()}, () => []);
            const count = rd.var();
            this.at = new Float64Array(count);
            let time = 0;
            for (let i = 0; i < count; i++) {
                const line = rd.var();
                time += rd.var();
                const cursor = rd.var(), start = rd.var(), removed = rd.var();
                const n = rd.var(), glyphs = new Uint32Array(n), styles = new Uint32Array(n);
                for (let k = 0; k < n; k++) {
                    const g = rd.var() + 1, s = rd.var();
                    if (g >= this.glyphs.length || s >= this.styles.length) throw bad('number');
                    glyphs[k] = g;
                    styles[k] = s;
                }
                if (line >= this.lineEdits.length) throw bad('line');
                this.at[i] = time;
                this.edits.push({line, cursor, start, removed, glyphs, styles});
                this.lineEdits[line].push(i);
            }
            // Lines begin in the order they are numbered.
            this.begun = Float64Array.from(this.lineEdits, edits => edits.length ? edits[0] : Infinity);
            this.combined = new Map();
            this.cache = new Map();
            this.shown = -1;
            this.partial = 0;
            this.all = true;
            this.f = null;
            this.resize(80, 25);
        }

        // Lays the lines out at `cols` by `rows` from the next show.
        resize(cols, rows) {
            this.plan = [];
            this.cols = cols;
            this.height = rows;
            this.rows = new Uint8Array(rows); // the rows to draw again: see `all`
            this.shown = -1;
            this.partial = 0;
        }

        // The widest line in the recording, in columns (at least 1). Used
        // by Fit when the page holds lines with no stored terminal width.
        maxWidth() {
            if (this.widest !== undefined) return this.widest;
            let max = 1;
            for (let line = 0; line < this.lineEdits.length; line++) {
                let glyphs = [];
                for (const idx of this.lineEdits[line]) {
                    const e = this.edits[idx];
                    glyphs = replace(glyphs, e.start, e.removed, e.glyphs);
                    let w = 0;
                    for (let k = 0; k < glyphs.length; k++) w += this.width[glyphs[k]];
                    if (w > max) max = w;
                }
            }
            return (this.widest = max);
        }

        // Where the beat holding `ns` begins: the lines' beats count from
        // the start of their run (src/played.rs, beat_start).
        beat(ns) {
            let origin = 0;
            for (const start of this.runs) if (start <= ns) origin = start;
            return origin + Math.floor((ns - origin) / BEAT_NS) * BEAT_NS;
        }

        // Which shows the moment `seconds`, the lines or the screen, and the
        // time to show it at. `starts`: the screens' chunk starts, in
        // nanoseconds; the screens' beats count from them, which are on
        // their run's beats. In a beat that a switch divides, each plays
        // its own changes of the beat across its own part of the beat, so
        // none passes while the other is shown (src/played.rs, beat_time).
        place(seconds, starts) {
            const ns = seconds * 1e9;
            let span = null;
            for (const s of this.spans) if (s[0] <= ns) span = s;
            if (!span) return {lines: !starts.length, at: seconds};
            const lines = span[2] === 0 || !starts.length;
            let beat = this.beat(ns);
            if (!lines) {
                let grid = starts[0];
                for (const start of starts) if (start <= ns) grid = start;
                beat = grid + Math.floor((ns - grid) / BEAT_NS) * BEAT_NS;
            }
            const a = Math.max(span[0], beat), b = Math.min(span[1], beat + BEAT_NS);
            if (b <= a || (a === beat && b === beat + BEAT_NS)) return {lines, at: seconds};
            return {lines, at: (beat + Math.min((ns - a) / (b - a), 1 - 1e-9) * BEAT_NS) / 1e9};
        }

        // How many edits are shown at `seconds`. `smooth`: inside a beat,
        // the part of the beat's edits that the time has reached, as
        // web/reader.js spreads a beat's moves; without it, the whole beat
        // (src/played.rs, played_cut).
        progress(seconds, smooth) {
            const ns = Math.max(0, seconds) * 1e9, beat = this.beat(ns);
            const hi = lower(this.at, beat + BEAT_NS);
            if (!smooth) return hi;
            const lo = lower(this.at, beat, 0, hi);
            return lo + (ns - beat) / BEAT_NS * (hi - lo);
        }

        count(seconds, smooth) {
            return Math.floor(this.progress(seconds, smooth));
        }

        // Line `line` after the first `n` edits: its glyphs, styles and cursor.
        content(line, n) {
            const edits = this.lineEdits[line], k = lower(edits, n);
            let c = this.cache.get(line);
            if (!c || c.k > k) {
                if (this.cache.size > 4096) this.cache.clear();
                c = {k: 0, glyphs: [], styles: [], cursor: 0};
                this.cache.set(line, c);
            }
            for (; c.k < k; c.k++) {
                const e = this.edits[edits[c.k]];
                c.glyphs = replace(c.glyphs, e.start, e.removed, e.glyphs);
                c.styles = replace(c.styles, e.start, e.removed, e.styles);
                c.cursor = e.cursor;
            }
            return c;
        }

        // The start of each row of a line: src/text.rs row_starts.
        rowStarts(glyphs) {
            const COLS = this.cols, starts = [0];
            let col = 0;
            glyphs.forEach((g, i) => {
                const w = this.width[g];
                if (!w) return;
                if (col > 0 && col + w > COLS) {
                    starts.push(i);
                    col = 0;
                }
                col += w;
            });
            return starts;
        }

        glyph(text) {
            let g = this.combined.get(text);
            if (g === undefined) {
                g = this.glyphs.length;
                this.glyphs.push(text);
                this.width.push(0);
                this.combined.set(text, g);
            }
            return g;
        }

        // The screen after the first `n` edits.
        layout(n, partial = 0) {
            // Keep the full versions in the cache even when seeking backwards.
            const edit = partial ? this.edits[n - 1] : null;
            let preview;
            if (edit) {
                const prev = this.content(edit.line, n - 1);
                const overlay = key => replace(prev[key].slice(), edit.start,
                    Math.min(edit.removed, partial), edit[key].subarray(0, partial));
                preview = {glyphs: overlay('glyphs'), styles: overlay('styles'),
                    cursor: edit.cursor ? edit.start + partial + 1 : 0};
            }
            const content = line => edit && edit.line === line ? preview : this.content(line, n);
            const COLS = this.cols, ROWS = this.height;
            const f = {rows: ROWS, cols: COLS, active: 0, row: 0, col: 0, flags: 0, extra: new Uint8Array(0),
                s: [0, 1].map(() => Array.from({length: LAYERS}, () => new Uint32Array(ROWS * COLS)))};
            const layers = f.s[0];
            // Reflow only the suffix affected by edits in either direction.
            let line = this.shown < 0 ? 0 : lower(this.begun, n);
            for (let i = Math.min(this.shown, n); i >= 0 && i < Math.max(this.shown, n); i++)
                line = Math.min(line, this.edits[i].line);
            if (this.partial) line = Math.min(line, this.edits[this.shown - 1].line);
            if (edit) line = Math.min(line, edit.line);
            const rows = this.plan;
            while (rows.length && rows.at(-1).line >= line) rows.pop();
            for (const end = lower(this.begun, n); line < end; line++) {
                const c = content(line), starts = this.rowStarts(c.glyphs);
                starts.forEach((start, i) => rows.push({line, start,
                    end: starts[i + 1] ?? c.glyphs.length, last: i + 1 === starts.length}));
            }
            this.max = Math.max(0, rows.length - ROWS);
            const a = this.anchor;
            const pos = a ? rows.findLastIndex(r => r.line === a.line && r.start <= a.start) : -1;
            this.top = pos < 0 ? this.max : Math.min(pos, this.max);
            const plan = rows.slice(this.top, this.top + ROWS).map(r => ({...r, c: content(r.line)}));
            const lines = [...new Set(plan.map(r => r.c))].reverse();
            // The cursor is the last one found on screen, newest line first,
            // as the archive reader finds it.
            for (const c of lines) plan.forEach((r, row) => {
                if (r.c !== c) return;
                const first = row * COLS;
                let col = 0, prev = -1;
                for (let i = r.start; i < r.end; i++) {
                    const g = c.glyphs[i], w = this.width[g], style = this.styles[c.styles[i]];
                    if (!w) {
                        const text = prev >= 0 ? this.glyphs[layers[0][first + prev]] + this.glyphs[g] : '';
                        if (prev >= 0 && text.length <= MAX_TEXT) layers[0][first + prev] = this.glyph(text);
                        continue;
                    }
                    if (col >= COLS) continue; // clipped
                    const wide = w === 2 && col + 1 < COLS;
                    const at = first + col, attr = style[2] & ~(3 << 12);
                    layers[0][at] = g;
                    [layers[1][at], layers[2][at], layers[3][at], layers[4][at]] = [style[0], style[1], attr | (wide ? 2 : 1) << 12, style[3]];
                    if (wide) [layers[1][at + 1], layers[2][at + 1], layers[3][at + 1], layers[4][at + 1]] = [style[0], style[1], attr, style[3]];
                    prev = col;
                    col += wide ? 2 : 1;
                }
                const cursor = c.cursor - 1;
                if (c.cursor && cursor >= r.start && (cursor < r.end || (r.last && cursor === r.end))) {
                    let before = 0;
                    for (let i = r.start; i < cursor; i++) before += this.width[c.glyphs[i]];
                    Object.assign(f, {row, col: Math.min(before, COLS - 1), flags: 3}); // shown, blinking
                }
            });
            if (this.top < this.max) f.flags = 0;
            return f;
        }

        bar() { return {count: this.max, up: this.max - this.top}; }

        wheel(y, x, delta) {
            const top = Math.max(0, Math.min(this.max, this.top - delta));
            this.anchor = top === this.max ? null : this.plan[top];
            return this.dirty = top !== this.top;
        }

        // Shows the lines at `seconds` after the recording began, in `this.f`.
        show(seconds, smooth) {
            const pos = this.progress(seconds, smooth), n = Math.floor(pos);
            const partial = Math.floor((pos - n) * (this.edits[n]?.glyphs.length ?? 0));
            const shown = n + (partial ? 1 : 0);
            if (shown !== this.shown || partial !== this.partial || this.dirty) {
                this.dirty = false;
                this.f = this.layout(shown, partial);
                this.shown = shown;
                this.partial = partial;
                this.all = true;
            }
            return this.f;
        }
    };
};
if (typeof module !== 'undefined') module.exports = thLines;
