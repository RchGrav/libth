// Agent / split-screen layout detector and rolling scrollback accumulator
// for HTML playback of agent harness recordings (Claude Code, Codex, agy).
//
// Uses an O(W + H) perimeter probe (with O(1) steady-state recheck):
//   - (0, 0) prompt marker (>, ❯, ›) => pinned sticky top header (topHeader = 1)
//   - col 0, rows ceil(H/2)-1..H-2  => horizontal rule (─, ━, ═) => splitY
//   - row 0, cols ceil(W/2)-1..W-1  => vertical rule (│, ┃, ║)   => splitX
//
// thAgent() returns {detectSplit, AgentHistory, extractRow, rowKey}.
const thAgent = () => {
    'use strict';

    const isHoriz = ch => ch === '─' || ch === '━' || ch === '═';
    const isVert = ch => ch === '│' || ch === '┃' || ch === '║';
    const isPrompt = ch => ch === '>' || ch === '❯' || ch === '›';
    const MAX_HISTORY = 20000;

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

    // Extract one row [0, maxCol) into compact styled runs and a plain text key.
    function extractRow(f, glyphs, row, maxCol) {
        const layers = f.s[f.active];
        const first = row * f.cols;
        let lastNonBlank = -1;
        for (let c = maxCol - 1; c >= 0; c--) {
            const i = first + c;
            const text = glyphs[layers[0][i]] || '';
            const bg = layers[2][i];
            const attr = layers[3][i];
            if ((text && text !== ' ') || bg !== 0 || (attr & 16)) {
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
        return {runs, key: key.trimEnd()};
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
            if (this.prevVisible.length && visible.length) {
                // Find the smallest positive upward scroll shift k where the
                // new top non-blank anchor matches prevVisible[k].
                let anchor = 0;
                while (anchor < visible.length && !visible[anchor].key) anchor++;
                if (anchor < visible.length) {
                    const needle = visible[anchor].key;
                    let shift = 0;
                    for (let k = anchor + 1; k < this.prevVisible.length; k++) {
                        if (this.prevVisible[k].key !== needle) continue;
                        // Verify at least one following row matches (or single-line tail)
                        // so a repeated short line like "{" does not false-trigger.
                        const nextIdx = anchor + 1;
                        if (nextIdx >= visible.length || k + 1 >= this.prevVisible.length ||
                            visible[nextIdx].key === this.prevVisible[k + 1].key) {
                            shift = k - anchor;
                            break;
                        }
                    }
                    if (shift > 0) {
                        for (let i = 0; i < shift; i++) {
                            const row = this.prevVisible[i];
                            const last = this.committed.length ? this.committed[this.committed.length - 1] : null;
                            if (!row.key && (!last || !last.key)) continue;
                            this.committed.push({time, runs: row.runs, key: row.key});
                        }
                        if (this.committed.length > MAX_HISTORY) {
                            this.committed.splice(0, this.committed.length - MAX_HISTORY);
                        }
                        this.version++;
                    }
                }
            }
            this.prevVisible = visible;
            this.lastTime = time;
            return visible;
        }
    }

    return {detectSplit, AgentHistory, extractRow};
};

if (typeof module !== 'undefined') module.exports = thAgent;
