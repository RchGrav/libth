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
    const MIN_CATCHUP_STEP = 0.0625;
    const CATCHUP_BUDGET_MS = 40;
    const MAX_CATCHUP_STEPS = 8000;
    const FALLBACK_CATCHUP_SAMPLES = 120;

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
    //     split-positive frames (different visible signature or >= 0.25 s apart)
    //     so a single transient "─" redrawn twice in 33 ms never auto-enables.
    //   - Active: tolerates a single redraw-glitch frame before dropping out.
    class SplitTracker {
        constructor() {
            this.reset();
        }
        reset() {
            this.layout = {active: false, topHeader: 0, splitY: 0, splitX: 0};
            this.hits = 0;
            this.misses = 0;
            this.firstTime = -1;
            this.firstSig = '';
        }
        update(f, glyphs, time) {
            const raw = detectSplit(f, glyphs, this.layout);
            if (raw.active) {
                this.misses = 0;
                if (this.layout.active || hasFooterStructure(f, glyphs, raw)) {
                    this.hits++;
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
                if (this.hits === 0) {
                    this.hits = 1;
                    this.firstTime = t;
                    this.firstSig = sig;
                } else if (sig !== this.firstSig || (typeof time === 'number' && t - this.firstTime >= 0.25)) {
                    this.hits++;
                    this.layout = raw;
                }
                return this.layout;
            }
            this.hits = 0;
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

    function sameVisible(a, b) {
        if (a.length !== b.length) return false;
        for (let i = 0; i < a.length; i++) {
            if (a[i].sig !== b[i].sig) return false;
        }
        return true;
    }

    // Count consecutive rows matching prevVisible[anchor + shift + d] === visible[anchor + d].
    function matchRun(prev, cur, anchor, shift) {
        let matched = 0, nonBlank = 0;
        while (anchor + matched < cur.length && anchor + shift + matched < prev.length) {
            const k = cur[anchor + matched].key;
            if (prev[anchor + shift + matched].key !== k) break;
            if (k) nonBlank++;
            matched++;
        }
        return {matched, nonBlank};
    }

    // Tracks committed scrollback rows that scroll off the top of the
    // conversation region during forward playback, and trims cleanly on
    // backward seeks.
    class AgentHistory {
        constructor() {
            this.reset();
        }
        reset() {
            this.committed = [];
            this.prevVisible = [];
            this.lastTime = -1;
            this.version = 0;
            this.dropped = 0;
        }
        // Sample intermediate recording moments on forward jumps (seeks, 4x+
        // playback, or enabling Agent mode mid-recording) so scrollback is
        // populated from intermediate frames rather than only drawn frames.
        // Steps by 1 beat (0.0625 s) within a work budget, falling back to
        // even spacing only for multi-hour seeks that would exceed the budget.
        catchUp(rec, fromTime, toTime, prevLayout) {
            let layout = prevLayout || null;
            if (!rec || toTime - fromTime < MIN_CATCHUP_STEP) return layout;
            const startMs = Date.now();
            let step = MIN_CATCHUP_STEP;
            let fallback = false;
            if ((toTime - fromTime) / MIN_CATCHUP_STEP > MAX_CATCHUP_STEPS) {
                step = Math.max(MIN_CATCHUP_STEP, (toTime - fromTime) / FALLBACK_CATCHUP_SAMPLES);
                fallback = true;
            }
            let steps = 0;
            for (let t = fromTime + step; t < toTime - 1e-6; t += step) {
                const frame = rec.show(t, false);
                const lay = detectSplit(frame, rec.glyphs, layout);
                if (lay.active) {
                    layout = lay;
                    this.update(t, frame, rec.glyphs, lay);
                }
                steps++;
                if (!fallback && (steps >= MAX_CATCHUP_STEPS ||
                    ((steps & 15) === 0 && Date.now() - startMs >= CATCHUP_BUDGET_MS))) {
                    step = Math.max(MIN_CATCHUP_STEP, (toTime - t) / FALLBACK_CATCHUP_SAMPLES);
                    fallback = true;
                }
            }
            return layout;
        }
        update(time, f, glyphs, layout) {
            const maxCol = layout.splitX > 0 ? layout.splitX : f.cols;
            const visible = [];
            for (let r = layout.topHeader; r < layout.splitY; r++) {
                visible.push(extractRow(f, glyphs, r, maxCol));
            }
            if (time < this.lastTime) {
                // Backward seek: trim committed lines recorded after `time`.
                let keep = this.committed.length;
                while (keep > 0 && this.committed[keep - 1].time > time) keep--;
                if (keep !== this.committed.length) {
                    this.committed.length = keep;
                    this.version++;
                }
                this.prevVisible = visible;
                this.lastTime = time;
                return visible;
            }
            // Static visible frame: never commit scrollback rows.
            if (this.prevVisible.length && sameVisible(this.prevVisible, visible)) {
                this.lastTime = time;
                return visible;
            }
            if (this.prevVisible.length && visible.length) {
                let anchor = 0;
                while (anchor < visible.length && !visible[anchor].key) anchor++;
                if (anchor < visible.length) {
                    // Check whether the top rows stayed in place (shift === 0).
                    const avail0 = Math.min(visible.length - anchor, this.prevVisible.length - anchor);
                    const min0 = visible.length >= 3 ? Math.min(3, avail0) : avail0;
                    const atTop = avail0 > 0 ? matchRun(this.prevVisible, visible, anchor, 0) : {matched: 0, nonBlank: 0};
                    const stayedAtTop = atTop.matched >= min0 && (visible.length < 3 || atTop.matched >= 2);
                    if (!stayedAtTop) {
                        let visibleNonBlank = 0;
                        for (let i = 0; i < visible.length; i++) if (visible[i].key) visibleNonBlank++;
                        const needNonBlank = visibleNonBlank <= 1 ? 1 : 2;
                        const needle = visible[anchor].key;
                        let shift = 0;
                        for (let k = anchor + 1; k < this.prevVisible.length; k++) {
                            if (this.prevVisible[k].key !== needle) continue;
                            const s = k - anchor;
                            const avail = Math.min(visible.length - anchor, this.prevVisible.length - k);
                            if (visible.length >= 3 && avail < 2) continue;
                            const need = visible.length >= 3 ? Math.min(3, avail) : avail;
                            const run = matchRun(this.prevVisible, visible, anchor, s);
                            if (run.matched >= need && run.nonBlank >= needNonBlank) {
                                shift = s;
                                break;
                            }
                        }
                        if (shift > 0) {
                            for (let i = 0; i < shift; i++) {
                                const row = this.prevVisible[i];
                                const last = this.committed.length ? this.committed[this.committed.length - 1] : null;
                                if (!row.key && (!last || !last.key)) continue;
                                this.committed.push({time, runs: row.runs, key: row.key, sig: row.sig});
                            }
                            if (this.committed.length > MAX_HISTORY) {
                                const excess = this.committed.length - MAX_HISTORY;
                                this.committed.splice(0, excess);
                                this.dropped += excess;
                            }
                            this.version++;
                        }
                    }
                }
            }
            this.prevVisible = visible;
            this.lastTime = time;
            return visible;
        }
    }

    return {detectSplit, hasFooterStructure, SplitTracker, AgentHistory, extractRow, MAX_HISTORY};
};

if (typeof module !== 'undefined') module.exports = thAgent;
