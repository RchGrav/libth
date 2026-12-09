// Agent / split-screen layout detector and rolling scrollback accumulator
// for HTML playback of agent harness recordings (Claude Code, Codex, agy).
//
// Uses an O(W + H) perimeter probe (with O(1) steady-state recheck):
//   - (0, 0) prompt marker (>, ❯, ›) => pinned sticky top header (topHeader = 1)
//   - col 0, rows ceil(H/2)-1..H-2  => horizontal rule (─, ━, ═) => splitY
//   - row 0, cols ceil(W/2)-1..W-1  => vertical rule (│, ┃, ║)   => splitX
//
// thAgent() returns {detectSplit, hasFooterStructure, SplitTracker, AgentHistory, extractRow}.
const thAgent = () => {
    'use strict';

    const isHoriz = ch => ch === '─' || ch === '━' || ch === '═';
    const isVert = ch => ch === '│' || ch === '┃' || ch === '║';
    const isPrompt = ch => ch === '>' || ch === '❯' || ch === '›';
    const MAX_HISTORY = 20000;
    const SLICE = 240;
    const BEAT_NS = 62500000;

    function cellText(f, glyphs, row, col) {
        const layers = f.s[f.active];
        return glyphs[layers[0][row * f.cols + col]] || '';
    }

    // Confirm a row is a horizontal divider: at least 60% of cells in
    // [0, maxCol) are horizontal rule chars (handles labels such as
    // "─── ↑ 439 more ───" while rejecting short inline dividers).
    function isHorizRuleRow(f, glyphs, row, maxCol) {
        if (row < 0 || row >= f.rows || maxCol < 8) return false;
        let hits = 0;
        for (let c = 0; c < maxCol; c++) {
            if (isHoriz(cellText(f, glyphs, row, c))) hits++;
        }
        return hits * 10 >= maxCol * 6;
    }

    // Confirm a column is a vertical side-panel divider: at least 75% of
    // rows [0, stopRow) hold a vertical rule char.
    function isVertRuleCol(f, glyphs, col, stopRow) {
        if (col <= 0 || col >= f.cols || stopRow < 4) return false;
        let hits = 0;
        for (let r = 0; r < stopRow; r++) {
            if (isVert(cellText(f, glyphs, r, col))) hits++;
        }
        return hits * 4 >= stopRow * 3;
    }

    function detectSplit(f, glyphs, prev) {
        const none = {active: false, topHeader: 0, splitY: 0, splitX: 0};
        if (!f || f.rows < 8 || f.cols < 20) return none;
        const {rows, cols} = f;
        const r0 = Math.max(1, Math.ceil(rows / 2) - 1);
        const c0 = Math.max(1, Math.ceil(cols / 2) - 1);

        // Always scan col 0 from r0 downward so an upward-expanding prompt
        // or paste box (e.g. row 46 jumping up to row 27) is caught at once.
        let splitY = 0;
        for (let r = r0; r < rows - 1; r++) {
            if (isHoriz(cellText(f, glyphs, r, 0)) && isHorizRuleRow(f, glyphs, r, cols)) {
                splitY = r;
                break;
            }
        }
        if (!splitY) return none;

        const topHeader = isPrompt(cellText(f, glyphs, 0, 0)) ? 1 : 0;

        let splitX = 0;
        if (prev && prev.splitX >= c0 && prev.splitX < cols - 1 &&
            isVert(cellText(f, glyphs, 0, prev.splitX)) &&
            isVertRuleCol(f, glyphs, prev.splitX, splitY)) {
            splitX = prev.splitX;
        } else {
            for (let c = c0; c < cols - 1; c++) {
                if (isVert(cellText(f, glyphs, 0, c)) && isVertRuleCol(f, glyphs, c, splitY)) {
                    splitX = c;
                    break;
                }
            }
        }

        return {active: true, topHeader, splitY, splitX};
    }

    // Confirm a detected split has prompt/footer structure beyond a single
    // transient horizontal rule (sticky prompt, side divider, a prompt marker
    // inside the footer, or a second horizontal rule in the footer).
    function hasFooterStructure(f, glyphs, layout) {
        if (!layout || !layout.active) return false;
        if (layout.topHeader || layout.splitX > 0) return true;
        const maxPromptCol = Math.min(4, f.cols);
        for (let r = layout.splitY + 1; r < f.rows; r++) {
            for (let c = 0; c < maxPromptCol; c++) {
                if (isPrompt(cellText(f, glyphs, r, c))) return true;
            }
            if (isHoriz(cellText(f, glyphs, r, 0)) && isHorizRuleRow(f, glyphs, r, f.cols)) {
                return true;
            }
        }
        return false;
    }

    // Hysteresis wrapper around detectSplit:
    //   - Entry: requires either footer structure confirmation or 2+ distinct
    //     split-positive frames at the SAME splitY (different visible signature
    //     or >= 0.25 s apart) so a transient or scrolling "─" never auto-enables.
    //   - Active: tolerates a single redraw-glitch frame before dropping out.
    class SplitTracker {
        constructor() {
            this.reset();
        }
        reset() {
            this.layout = {active: false, topHeader: 0, splitY: 0, splitX: 0};
            this.hits = 0;
            this.misses = 0;
            this.pendingY = 0;
            this.firstTime = -1;
            this.firstSig = '';
        }
        update(f, glyphs, time) {
            const raw = detectSplit(f, glyphs, this.layout);
            if (raw.active) {
                this.misses = 0;
                if (this.layout.active || hasFooterStructure(f, glyphs, raw)) {
                    this.hits++;
                    this.pendingY = raw.splitY;
                    this.layout = raw;
                    return this.layout;
                }
                const maxCol = raw.splitX > 0 ? raw.splitX : f.cols;
                let sig = '';
                for (let r = raw.topHeader; r < raw.splitY; r++) {
                    if (r > raw.topHeader) sig += '\n';
                    sig += extractRow(f, glyphs, r, maxCol).sig;
                }
                const t = typeof time === 'number' ? time : 0;
                if (this.hits === 0 || raw.splitY !== this.pendingY) {
                    this.hits = 1;
                    this.pendingY = raw.splitY;
                    this.firstTime = t;
                    this.firstSig = sig;
                } else if (sig !== this.firstSig || (typeof time === 'number' && t - this.firstTime >= 0.25)) {
                    this.hits++;
                    this.layout = raw;
                }
                return this.layout;
            }
            this.hits = 0;
            this.pendingY = 0;
            this.firstTime = -1;
            this.firstSig = '';
            if (this.layout.active) {
                const fits = f && this.layout.splitY < f.rows && this.layout.splitX < f.cols;
                this.misses++;
                if (fits && this.misses <= 1) return this.layout;
                this.layout = raw;
            }
            return this.layout;
        }
    }

    // Extract one row [0, maxCol) into compact styled runs, a plain text key,
    // and a style-inclusive signature for redraw and frame-equality checks.
    function extractRow(f, glyphs, row, maxCol) {
        const layers = f.s[f.active];
        const first = row * f.cols;
        let lastNonBlank = -1;
        for (let c = maxCol - 1; c >= 0; c--) {
            const i = first + c;
            const text = glyphs[layers[0][i]] || '';
            const bg = layers[2][i];
            const attr = layers[3][i];
            if ((text && text !== ' ') || bg !== 0 || (attr & 16) || ((attr >> 8) & 7) || (attr & 192)) {
                lastNonBlank = c;
                break;
            }
        }
        const runs = [];
        let key = '';
        for (let c = 0; c <= lastNonBlank; c++) {
            const i = first + c;
            const attr = layers[3][i];
            const flags = attr & 255;
            const text = (flags & 32) ? ' ' : (glyphs[layers[0][i]] || ' ');
            const fg = layers[1][i];
            const bg = layers[2][i];
            const underline = (attr >> 8) & 7;
            const ucolor = layers[4][i];
            key += text;
            const last = runs.length ? runs[runs.length - 1] : null;
            if (last && last.fg === fg && last.bg === bg && last.flags === flags &&
                last.underline === underline && last.ucolor === ucolor) {
                last.text += text;
            } else {
                runs.push({text, fg, bg, flags, underline, ucolor});
            }
            const span = ((attr >> 12) & 3) || 1;
            if (span > 1) c += span - 1;
        }
        let sig = '';
        for (let i = 0; i < runs.length; i++) {
            const r = runs[i];
            if (i > 0) sig += '\x00';
            sig += `${r.fg},${r.bg},${r.flags},${r.underline},${r.ucolor}:${r.text}`;
        }
        return {runs, key: key.trimEnd(), sig};
    }

    function cmpPos(a, b) {
        for (let i = 0; i < 4; i++) {
            if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
        }
        return 0;
    }

    function locateTime(rec, seconds, smooth) {
        const now = Math.max(0, seconds) * 1e9;
        let ci = 0;
        for (let i = 0; i < rec.starts.length; i++) {
            if (rec.starts[i] <= now) ci = i;
            else break;
        }
        const index = rec.starts[ci];
        let slice = 0, beat = -1, part = 1;
        if (index <= now) {
            const beats = (now - index) / BEAT_NS, whole = Math.floor(beats);
            const slices = rec.chunk(index).offsets.length;
            slice = Math.floor(whole / SLICE);
            if (slice >= slices) {
                slice = slices - 1;
                beat = SLICE;
            } else {
                beat = whole % SLICE;
                part = smooth ? beats - whole : 1;
            }
        }
        return {ci, index, slice, beat, part};
    }

    // Exact, lossless scrollback accumulator driven by Recording.onRowScroll
    // (op 233 upward row moves) rather than overlap heuristics or clock sampling.
    // Uses monotonic op positions [chunkStart, slice, beat, opPos] so duplicate
    // captures are impossible across partial-beat replays and slice boundaries.
    class AgentHistory {
        constructor() {
            this.reset();
        }
        reset() {
            this.committed = [];
            this.lastTime = -1;
            this.lastLayout = null;
            this.highWater = [-1, -1, -1, -1];
            this.version = 0;
            this.dropped = 0;
            this.capturing = false;
            this.catchingUp = false;
            this.curChunk = 0;
            this.curSlice = 0;
            this.curBeat = 0;
            this.catchUpTarget = -1;
            this.paused = false;
            this.forceCatchUp = false;
        }
        // Capture stops while the player shows something else (the archive's
        // lines), and the recording moves on without it. On resume the
        // recording goes back to where capture stopped, and a catch-up replays
        // what it missed; highWater keeps the rows already taken from repeating.
        pause() {
            this.capturing = false;
            if (this.lastTime >= 0) this.paused = true;
        }
        resume(rec) {
            if (!this.paused) return;
            this.paused = false;
            this.capturing = false;
            rec.show(this.lastTime, false);
            this.cancelCatchUp();
            this.forceCatchUp = true;
        }
        // One player frame: the recording at `at`, its scrolled rows taken.
        // False while a catch-up has more to do: call again on the next frame.
        advance(rec, at, playing) {
            this.resume(rec);
            if (at < this.lastTime) {
                this.cancelCatchUp();
                this.capturing = false;
                rec.show(at, playing);
                this.trimToPos(rec.cursorPos());
                this.capturing = true;
            } else if (this.catchingUp || this.needsCatchUp(rec, at)) {
                if (!this.catchUpStep(rec, at, 20, playing).done) return false;
                rec.show(at, playing);
            } else {
                this.capturing = true;
                rec.show(at, playing);
            }
            this.lastTime = at;
            return true;
        }
        attach(rec) {
            if (!rec) return;
            rec.onRowScroll = (top, bottom, k, pos, at, f, glyphs) => {
                this.onRowScroll(top, bottom, k, pos, at, f, glyphs);
            };
        }
        cancelCatchUp() {
            this.catchingUp = false;
            this.catchUpTarget = -1;
            this.forceCatchUp = false;
        }
        trimToPos(pos) {
            let keep = this.committed.length;
            while (keep > 0 && cmpPos(this.committed[keep - 1].pos, pos) > 0) keep--;
            if (keep !== this.committed.length) {
                this.committed.length = keep;
                this.version++;
            }
            this.highWater = pos;
        }
        // Called by Recording right before an upward scroll (k > 0) shifts rows
        // [top .. top + k - 1] off the top of [top .. bottom]. Accepts full-screen
        // scrolls (bottom > splitY) as well as margined conversation scrolls.
        onRowScroll(top, bottom, k, pos, atSeconds, f, glyphs) {
            if (!this.capturing || k <= 0) return;
            if (cmpPos(pos, this.highWater) <= 0) return;
            this.highWater = pos;
            const lay = detectSplit(f, glyphs, this.lastLayout);
            if (!lay.active) return;
            if (top > lay.topHeader || bottom < lay.topHeader) return;
            this.lastLayout = lay;
            const maxCol = lay.splitX > 0 ? lay.splitX : f.cols;
            // rows below the conversation (the input bar) are not history
            const endRow = Math.min(bottom, top + k - 1, lay.splitY - 1);
            let added = 0;
            for (let r = top; r <= endRow; r++) {
                if (r === 0 && lay.topHeader === 1 && isPrompt(cellText(f, glyphs, 0, 0))) continue;
                const row = extractRow(f, glyphs, r, maxCol);
                const last = this.committed.length ? this.committed[this.committed.length - 1] : null;
                if (!row.key && (!last || !last.key)) continue;
                this.committed.push({time: atSeconds, pos, runs: row.runs, key: row.key, sig: row.sig});
                added++;
            }
            if (added) {
                if (this.committed.length > MAX_HISTORY) {
                    const excess = this.committed.length - MAX_HISTORY;
                    this.committed.splice(0, excess);
                    this.dropped += excess;
                }
                this.version++;
            }
        }
        // Returns true if reaching targetSeconds requires stepping across
        // chunk/slice boundaries or catching up from an uninitialized state.
        needsCatchUp(rec, targetSeconds) {
            if (!rec || !rec.starts || !rec.starts.length) return false;
            if (this.lastTime < 0 || this.forceCatchUp) return true;
            if (targetSeconds < this.lastTime) return false;
            const want = locateTime(rec, targetSeconds, false);
            return rec.index !== want.index || rec.slice !== want.slice;
        }
        // Resumable, lossless catch-up: advances `rec` beat-by-beat through every
        // slice from `lastTime` to `targetSeconds`, checking `budgetMs` every 16
        // beats so dense 15 s slices yield cleanly without skipping any rows.
        catchUpStep(rec, targetSeconds, budgetMs = 20, smooth = false) {
            if (!rec || !rec.starts || !rec.starts.length) {
                this.cancelCatchUp();
                return {done: true};
            }
            const target = locateTime(rec, targetSeconds, smooth);
            if (!this.catchingUp) {
                if (this.lastTime < 0) {
                    this.capturing = false;
                    rec.enter(rec.starts[0], 0);
                    this.curChunk = 0;
                    this.curSlice = 0;
                    this.curBeat = 0;
                } else {
                    const cur = locateTime(rec, this.lastTime, false);
                    if (rec.index !== cur.index || rec.slice !== cur.slice) {
                        this.capturing = false;
                        rec.show(this.lastTime, false);
                    }
                    this.curChunk = cur.ci;
                    this.curSlice = cur.slice;
                    this.curBeat = Math.max(0, cur.beat);
                }
                this.catchingUp = true;
            }
            this.catchUpTarget = targetSeconds;
            this.capturing = true;
            const startMs = Date.now();
            for (;;) {
                const atTarget = this.curChunk > target.ci ||
                    (this.curChunk === target.ci && this.curSlice === target.slice);
                const endBeat = atTarget ? target.beat : SLICE;
                while (this.curBeat < endBeat) {
                    const nextBeat = Math.min(endBeat, this.curBeat + 16);
                    const part = atTarget && nextBeat === endBeat ? target.part : 1;
                    rec.to(nextBeat, part);
                    this.curBeat = nextBeat;
                    this.lastTime = (rec.starts[this.curChunk] +
                        (this.curSlice * SLICE + Math.min(this.curBeat, SLICE)) * BEAT_NS) / 1e9;
                    if (budgetMs > 0 && Date.now() - startMs >= budgetMs) {
                        if (atTarget && this.curBeat >= endBeat) break;
                        return {done: false};
                    }
                }
                if (atTarget) {
                    rec.to(target.beat, target.part);
                    this.lastTime = targetSeconds;
                    this.cancelCatchUp();
                    return {done: true};
                }
                const slices = rec.chunk(rec.starts[this.curChunk]).offsets.length;
                if (this.curSlice + 1 < slices) {
                    this.curSlice++;
                } else {
                    this.curChunk++;
                    this.curSlice = 0;
                }
                this.curBeat = 0;
                if (this.curChunk >= rec.starts.length) {
                    this.lastTime = targetSeconds;
                    this.cancelCatchUp();
                    return {done: true};
                }
                rec.enter(rec.starts[this.curChunk], this.curSlice);
                this.lastTime = (rec.starts[this.curChunk] + this.curSlice * SLICE * BEAT_NS) / 1e9;
                if (budgetMs > 0 && Date.now() - startMs >= budgetMs) {
                    return {done: false};
                }
            }
        }
        update(time, f, glyphs, layout, curPos) {
            const maxCol = layout.splitX > 0 ? layout.splitX : f.cols;
            const visible = [];
            for (let r = layout.topHeader; r < layout.splitY; r++) {
                visible.push(extractRow(f, glyphs, r, maxCol));
            }
            if (curPos && cmpPos(curPos, this.highWater) < 0) {
                this.trimToPos(curPos);
            } else if (!curPos && time < this.lastTime) {
                let keep = this.committed.length;
                while (keep > 0 && this.committed[keep - 1].time > time) keep--;
                if (keep !== this.committed.length) {
                    this.committed.length = keep;
                    this.version++;
                }
            }
            this.lastLayout = layout;
            this.lastTime = time;
            return visible;
        }
    }

    return {detectSplit, hasFooterStructure, SplitTracker, AgentHistory, extractRow, cmpPos, MAX_HISTORY};
};

if (typeof module !== 'undefined') module.exports = thAgent;
