// Renders the split-screen Agent Mode view inside web/player.html:
//   - Optional pinned top header (row 0 when (0,0) holds a prompt marker)
//   - Scrollable, soft-wrapping conversation (committed history + live rows)
//   - Optional right side panel (columns splitX+1..cols-1, toggleable)
//   - Edge-to-edge scaled pinned footer canvas (rows splitY..rows-1 + cursor)
const thAgentView = () => {
    'use strict';

    function paintRegion(canvas, f, glyphs, rowStart, rowEnd, colStart, colEnd,
                         cssW, cssH, helpers) {
        const {color, foreground, background, fonts, drawShape, colorEmoji} = helpers;
        const rows = Math.max(1, rowEnd - rowStart);
        const cols = Math.max(1, colEnd - colStart);
        const ratio = window.devicePixelRatio || 1;
        canvas.style.width = cssW + 'px';
        canvas.style.height = cssH + 'px';
        const pxW = Math.max(1, Math.round(cssW * ratio));
        const pxH = Math.max(1, Math.round(cssH * ratio));
        if (canvas.width !== pxW || canvas.height !== pxH) {
            canvas.width = pxW;
            canvas.height = pxH;
        }
        const ctx = canvas.getContext('2d');
        const edgeX = c => Math.round(c * pxW / cols);
        const edgeY = r => Math.round(r * pxH / rows);
        const line = Math.max(1, Math.round(pxH / rows / 16));
        const fontSize = pxH / rows / 1.2;
        const layers = f.s[f.active];
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.fillStyle = background;
        ctx.fillRect(0, 0, pxW, pxH);
        ctx.textBaseline = 'middle';
        ctx.textAlign = 'center';
        let font = '';
        for (let r = 0; r < rows; r++) {
            const srcRow = rowStart + r;
            const y = edgeY(r), h = edgeY(r + 1) - y, first = srcRow * f.cols;
            for (let c = 0; c < cols;) {
                const i = first + colStart + c, rev = layers[3][i] & 16;
                const bg = rev ? color(layers[1][i], foreground) : color(layers[2][i], background);
                let end = c + 1;
                while (end < cols) {
                    const j = first + colStart + end;
                    if (layers[2][j] !== layers[2][i] || layers[1][j] !== layers[1][i] ||
                        (layers[3][j] & 16) !== rev) break;
                    end++;
                }
                if (bg !== background) {
                    ctx.fillStyle = bg;
                    ctx.fillRect(edgeX(c), y, edgeX(end) - edgeX(c), h);
                }
                c = end;
            }
            for (let c = 0; c < cols; c++) {
                const i = first + colStart + c, attr = layers[3][i], flags = attr & 255;
                const underline = (attr >> 8) & 7, text = glyphs[layers[0][i]];
                if ((flags & 32) || (!text && !underline && !(flags & 192))) continue;
                const span = Math.min((attr >> 12 & 3) || 1, cols - c);
                const x = edgeX(c), w = edgeX(c + span) - x;
                const fg = (flags & 16) ? color(layers[2][i], background) : color(layers[1][i], foreground);
                ctx.fillStyle = fg;
                ctx.globalAlpha = (flags & 2) ? 0.6 : 1;
                if (text && text !== ' ' && !drawShape(ctx, text, x, y, w, h, line)) {
                    const next = `${flags & 4 ? 'italic ' : ''}${flags & 1 ? 'bold ' : ''}${fontSize}px ${fonts}`;
                    if (next !== font) ctx.font = font = next;
                    if (text.length === 1 && text < '\x7f') ctx.fillText(text, x + w / 2, y + h / 2);
                    else {
                        if (colorEmoji.test(text)) ctx.fillStyle = foreground;
                        ctx.fillText(text, x + w / 2, y + h / 2, w);
                        ctx.fillStyle = fg;
                    }
                }
                if (underline) {
                    if (layers[4][i]) ctx.fillStyle = color(layers[4][i], foreground);
                    ctx.fillRect(x, y + h - 2 * line, w, line);
                    ctx.fillStyle = fg;
                }
                if (flags & 64) ctx.fillRect(x, y + Math.round(h / 2), w, line);
                if (flags & 128) ctx.fillRect(x, y + line, w, line);
            }
        }
        ctx.globalAlpha = 1;
    }

    function buildRowEl(row, helpers) {
        const {color, foreground, background} = helpers;
        const div = document.createElement('div');
        div.className = 'th-row';
        if (!row.runs.length) {
            div.textContent = '\u00a0';
            return div;
        }
        for (const run of row.runs) {
            const span = document.createElement('span');
            span.textContent = run.text;
            const rev = run.flags & 16;
            const fg = rev ? color(run.bg, background) : color(run.fg, foreground);
            const bg = rev ? color(run.fg, foreground) : color(run.bg, background);
            if (fg !== foreground) span.style.color = fg;
            if (bg !== background) span.style.background = bg;
            if (run.flags & 1) span.style.fontWeight = 'bold';
            if (run.flags & 2) span.style.opacity = '0.6';
            if (run.flags & 4) span.style.fontStyle = 'italic';
            if (run.underline) span.style.textDecoration = 'underline';
            if (run.flags & 64) span.style.textDecoration = 'line-through';
            div.appendChild(span);
        }
        return div;
    }

    return class AgentView {
        constructor(root, helpers) {
            this.helpers = helpers;
            this.el = root.querySelector('[data-agent-view]');
            this.topEl = root.querySelector('[data-agent-top]');
            this.bodyEl = root.querySelector('[data-agent-body]');
            this.scrollEl = root.querySelector('[data-agent-scroll]');
            this.histEl = root.querySelector('[data-agent-hist]');
            this.liveEl = root.querySelector('[data-agent-live]');
            this.sideWrap = root.querySelector('[data-agent-side]');
            this.sideCanvas = this.sideWrap.querySelector('canvas');
            this.footWrap = root.querySelector('[data-agent-footer]');
            this.footCanvas = this.footWrap.querySelector('canvas');
            this.footCursor = this.footWrap.querySelector('[data-cursor]');
            this.renderedHist = 0;
            this.histVersion = -1;
            this.lastLiveKey = '';
            this.lastTopKey = '';
        }

        reset() {
            this.histEl.textContent = '';
            this.liveEl.textContent = '';
            this.topEl.textContent = '';
            this.renderedHist = 0;
            this.histVersion = -1;
            this.lastLiveKey = '';
            this.lastTopKey = '';
        }

        render(f, glyphs, layout, history, visible, hideSide, fontChoice, elapsed, extractRow) {
            const {cellRatio, fonts} = this.helpers;
            const stageW = Math.max(1, this.el.clientWidth);
            const stageH = Math.max(1, this.el.clientHeight);
            const footRows = f.rows - layout.splitY;
            // Footer scales edge-to-edge to fit the player width, capped at 55% height.
            const maxFootH = Math.max(24, stageH * 0.55);
            const footCellH = Math.min(stageW / (f.cols * cellRatio), maxFootH / footRows);
            const footW = f.cols * footCellH * cellRatio;
            const footH = footRows * footCellH;
            paintRegion(this.footCanvas, f, glyphs, layout.splitY, f.rows, 0, f.cols,
                footW, footH, this.helpers);

            // Footer cursor overlay when cursor sits inside the footer rows.
            const shape = f.flags >> 2;
            const inFooter = (f.flags & 1) && f.row >= layout.splitY && f.row < f.rows &&
                f.col < f.cols && !((f.flags & 2) && elapsed % 1 >= 0.5);
            this.footCursor.hidden = !inFooter;
            if (inFooter) {
                const fr = f.row - layout.splitY;
                Object.assign(this.footCursor.style, {
                    left: 100 * f.col / f.cols + '%',
                    top: (fr + (shape === 1 ? 0.85 : 0)) * 100 / footRows + '%',
                    width: (shape === 2 ? 15 : 100) / f.cols + '%',
                    height: (shape === 1 ? 15 : 100) / footRows + '%',
                });
            }

            // Font size for scrollback: either match the scaled footer or override.
            const scrollPx = fontChoice === 'match'
                ? Math.max(9, footCellH / 1.2)
                : Math.max(8, Number(fontChoice) || 14);
            this.scrollEl.style.fontFamily = fonts;
            this.scrollEl.style.fontSize = scrollPx.toFixed(2) + 'px';
            this.topEl.style.fontFamily = fonts;
            this.topEl.style.fontSize = scrollPx.toFixed(2) + 'px';

            // Pinned top header (row 0).
            if (layout.topHeader) {
                const maxCol = layout.splitX > 0 ? layout.splitX : f.cols;
                const topRow = extractRow(f, glyphs, 0, maxCol);
                this.topEl.hidden = false;
                if (topRow.key !== this.lastTopKey) {
                    this.topEl.textContent = '';
                    this.topEl.appendChild(buildRowEl(topRow, this.helpers));
                    this.lastTopKey = topRow.key;
                }
            } else {
                this.topEl.hidden = true;
                this.lastTopKey = '';
            }

            // Keep scroll pinned to bottom only if viewer has not scrolled up.
            const atBottom = this.scrollEl.scrollHeight - this.scrollEl.scrollTop -
                this.scrollEl.clientHeight <= 24;

            // Sync committed scrollback history incrementally.
            if (history.version !== this.histVersion) {
                if (history.committed.length < this.renderedHist) {
                    this.histEl.textContent = '';
                    this.renderedHist = 0;
                }
                const frag = document.createDocumentFragment();
                for (let i = this.renderedHist; i < history.committed.length; i++) {
                    frag.appendChild(buildRowEl(history.committed[i], this.helpers));
                }
                this.histEl.appendChild(frag);
                this.renderedHist = history.committed.length;
                this.histVersion = history.version;
            }

            // Sync live visible conversation rows (topHeader..splitY-1).
            const liveKey = visible.map(r => r.key).join('\n');
            if (liveKey !== this.lastLiveKey) {
                const frag = document.createDocumentFragment();
                for (const row of visible) frag.appendChild(buildRowEl(row, this.helpers));
                this.liveEl.textContent = '';
                this.liveEl.appendChild(frag);
                this.lastLiveKey = liveKey;
            }
            if (atBottom) this.scrollEl.scrollTop = this.scrollEl.scrollHeight;

            // Optional right-hand side panel (e.g. Claude Code diff panel).
            const showSide = layout.splitX > 0 && !hideSide;
            this.sideWrap.hidden = !showSide;
            this.bodyEl.dataset.split = showSide ? '1' : '0';
            if (showSide) {
                const sideCols = f.cols - (layout.splitX + 1);
                const sideRows = layout.splitY;
                const availW = Math.max(1, this.sideWrap.clientWidth || stageW * 0.42);
                const availH = Math.max(1, this.bodyEl.clientHeight || (stageH - footH));
                const sCellH = Math.min(availH / sideRows, availW / (sideCols * cellRatio));
                paintRegion(this.sideCanvas, f, glyphs, 0, layout.splitY, layout.splitX + 1, f.cols,
                    sideCols * sCellH * cellRatio, sideRows * sCellH, this.helpers);
            }
        }
    };
};

if (typeof module !== 'undefined') module.exports = thAgentView;
