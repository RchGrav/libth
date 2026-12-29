// Docked "Agent TUI Debug & Control" Inspector for Web Player AI View.
// Demonstrates Backmux's screen telemetry (`backmux screenshot --text --ruler`),
// cell inspection, CLI & MCP control primitives (`send --mouse`, `send --keys`,
// `wait --match`), live control execution, and rolling state transition feed.
(function (globalScope) {
    'use strict';

    const KEY_MAP = {
        Enter: { key: 'Enter', mods: null },
        Escape: { key: 'Escape', mods: null },
        Tab: { key: 'Tab', mods: null },
        Up: { key: 'ArrowUp', mods: null },
        Down: { key: 'ArrowDown', mods: null },
        'C-Space': { key: ' ', mods: { ctrlKey: true } },
    };

    function extractRowText(source, f, row) {
        if (!source || !f || row < 0 || row >= f.rows) return '';
        const layers = f.s?.[f.active];
        if (!layers) return '';
        const glyphs = source.glyphs || [];
        let out = '', wide = false;
        const base = row * f.cols;
        for (let c = 0; c < f.cols; c++) {
            const i = base + c;
            const attr = layers[3]?.[i] || 0;
            if (f.pinot && (attr & 0x1000)) { wide = false; continue; }
            if (!f.pinot && wide) { wide = false; continue; }
            out += glyphs[layers[0]?.[i]] || ' ';
            wide = f.pinot ? Boolean(attr & 2048) : ((attr >> 12) & 3) === 2;
        }
        return out.replace(/ +$/, '');
    }

    // Exact match to Backmux's `backmux screenshot --text --ruler` (src/screen/snapshot_text.c).
    function formatAgentRulerText(source, f, mousePos, opts) {
        if (!source || !f || !f.cols || !f.rows) {
            return { fullText: '', excerptText: '', headerLines: [], bodyLines: [], startRow: 0, endRow: 0, footer: '' };
        }
        const digits = f.rows > 100 ? 3 : 2;
        const pad = ' '.repeat(digits) + ' ';
        let tens = pad, ones = pad;
        for (let c = 0; c < f.cols; c++) {
            tens += c % 10 === 0 ? String(Math.floor(c / 10) % 10) : ' ';
            ones += String(c % 10);
        }
        const curCol = Math.max(0, Math.min(f.cols - 1, f.col | 0));
        const curRow = Math.max(0, Math.min(f.rows - 1, f.row | 0));
        let footer = `CURSOR: col ${curCol}, row ${curRow}   SIZE: ${f.cols}x${f.rows}`;
        if (mousePos && Number.isInteger(mousePos.col) && Number.isInteger(mousePos.row)) {
            footer += `   MOUSE: col ${mousePos.col}, row ${mousePos.row}`;
        }
        const allRows = [];
        for (let r = 0; r < f.rows; r++) {
            allRows.push(`${String(r).padStart(digits, ' ')}|${extractRowText(source, f, r)}`);
        }
        const fullText = `${tens}\n${ones}\n${allRows.join('\n')}\n${footer}\n`;
        const win = Math.max(1, opts?.windowRows || 5);
        const center = Math.max(0, Math.min(f.rows - 1, opts?.centerRow ?? curRow));
        const startRow = Math.max(0, Math.min(Math.max(0, f.rows - win), center - Math.floor(win / 2)));
        const endRow = Math.min(f.rows, startRow + win);
        const bodyLines = allRows.slice(startRow, endRow);
        const excerptText = `${tens}\n${ones}\n${bodyLines.join('\n')}\n${footer}`;
        return { fullText, excerptText, headerLines: [tens, ones], bodyLines, startRow, endRow, footer, digits };
    }

    function extractCellTelemetry(source, f, col, row, colorFn, fgDef, bgDef, dataset) {
        if (!source || !f || !f.cols || !f.rows) return null;
        const c = Math.max(0, Math.min(f.cols - 1, col | 0));
        const r = Math.max(0, Math.min(f.rows - 1, row | 0));
        const layers = f.s?.[f.active];
        let idx = r * f.cols + c;
        let attr = layers?.[3]?.[idx] || 0;
        const isCont = Boolean(f.pinot && (attr & 0x1000) && c > 0);
        if (isCont) {
            idx = r * f.cols + (c - 1);
            attr = layers?.[3]?.[idx] || 0;
        }
        const rawCh = source.glyphs?.[layers?.[0]?.[idx]] || ' ';
        const codepoint = Array.from(rawCh)
            .map(ch => 'U+' + ch.codePointAt(0).toString(16).toUpperCase().padStart(4, '0'))
            .join(' ');
        const pick = typeof colorFn === 'function' ? colorFn : (_, d) => d;
        const baseFg = fgDef || '#e5e9eb';
        const baseBg = bgDef || '#16181d';
        const reverse = Boolean(f.pinot ? (attr & 32) : (attr & 16));
        const rawFg = pick(layers?.[1]?.[idx] || 0, baseFg);
        const rawBg = pick(layers?.[2]?.[idx] || 0, baseBg);
        const fgHex = reverse ? rawBg : rawFg;
        const bgHex = reverse ? rawFg : rawBg;
        const attrs = [];
        const flags = f.pinot ? attr : (attr & 255);
        if (flags & 1) attrs.push('bold');
        if (flags & 2) attrs.push('dim');
        if (flags & 4) attrs.push('italic');
        if (f.pinot ? (attr & 8) : ((attr >> 8) & 7)) attrs.push('underline');
        if (reverse) attrs.push('reverse');
        if (f.pinot ? (attr & 128) : (flags & 64)) attrs.push('strike');
        if (f.pinot ? (attr & 2048) : (((attr >> 12) & 3) === 2)) attrs.push(isCont ? 'wide (right)' : 'wide');

        const curCol = Math.max(0, Math.min(f.cols - 1, f.col | 0));
        const curRow = Math.max(0, Math.min(f.rows - 1, f.row | 0));
        const cFlags = f.flags ?? f.cursor?.[2] ?? 1;
        const shapeId = (cFlags >> 2) & 3;
        const cursorShape = shapeId === 1 ? 'underline' : shapeId === 2 ? 'bar' : 'block';
        const cursorVisible = (cFlags & 1) ? 'visible' : 'hidden';

        const altScreen = Boolean((source.spFl !== undefined && (source.spFl & 1)) || (source.activeThalt || 0) > 0 || f.active);
        const mm = f.mouseMode ?? source.mouseMode ?? 0;
        const hasSgr = Boolean((mm & 7) || dataset?.mouseReporting === 'on');
        const mouseLabel = hasSgr
            ? ((mm & 4) ? 'Mouse SGR (move)' : (mm & 2) ? 'Mouse SGR (drag)' : 'Mouse SGR')
            : 'Mouse Off';
        const pasteLabel = (mm & 0x30) ? 'Bracketed Paste On' : 'Bracketed Paste';
        return {
            col: c, row: r,
            glyph: rawCh,
            displayGlyph: rawCh === ' ' ? '␣ (space)' : rawCh,
            codepoint,
            fgHex, bgHex,
            attrs: attrs.length ? attrs : ['normal'],
            curCol, curRow, cursorShape, cursorVisible,
            altScreen, hasSgr,
            modesText: `${altScreen ? 'Alt-Screen' : 'Primary'} · ${mouseLabel} · ${pasteLabel}`,
        };
    }

    function sanitizePane(raw) {
        const cleaned = String(raw || 'app').trim().replace(/[^A-Za-z0-9_.:@-]/g, '-').replace(/-+/g, '-');
        return cleaned || 'app';
    }

    function pickWaitSnippet(rowText) {
        const trimmed = String(rowText || '').trim();
        if (!trimmed) return 'Ready';
        return trimmed.slice(0, 32);
    }

    function shellQuoteDouble(s) {
        return '"' + String(s).replace(/([\\"$`])/g, '\\$1') + '"';
    }

    function buildControlPayloads(opts) {
        const pane = sanitizePane(opts?.pane);
        const col = Math.max(0, opts?.col | 0);
        const row = Math.max(0, opts?.row | 0);
        const mouseAction = opts?.mouseAction || 'click';
        const keyName = opts?.keyName || 'Enter';
        const snippet = pickWaitSnippet(opts?.rowText);
        return {
            pane, col, row, snippet,
            cli: {
                screenshot: `backmux screenshot ${pane} --text --ruler`,
                mouse: `backmux send ${pane} --mouse ${mouseAction},${col},${row}`,
                keys: `backmux send ${pane} --keys ${keyName}`,
                wait: `backmux wait ${pane} --match ${shellQuoteDouble(snippet)}`,
            },
            mcp: {
                screenshot: `screenshot ${JSON.stringify({ target: pane, ruler: true })}`,
                mouse: `backmux_call ${JSON.stringify({ action: 'process.send', arguments: { target: pane, mouse: `${mouseAction},${col},${row}` } })}`,
                keys: `backmux_call ${JSON.stringify({ action: 'process.send', arguments: { target: pane, keys: [keyName] } })}`,
                wait: `backmux_call ${JSON.stringify({ action: 'process.wait', arguments: { target: pane, match: snippet } })}`,
            },
        };
    }

    function thAgentInspector(env) {
        const { root, frame, head, isEnabled, setEnabled, getPalette, getLiveSession, onTargetChange } = env;
        let hoverCell = null, pinnedCell = null, modeFormat = 'cli';
        let mouseAction = 'click', keyName = 'Enter', lastFullText = '';
        let prevObs = null;
        const feed = [];

        const panel = document.createElement('aside');
        panel.dataset.agentInspector = '';
        panel.hidden = true;
        panel.setAttribute('aria-label', 'Agent TUI Debug and Control');
        panel.innerHTML =
            '<header data-ai-head>' +
                '<div><strong>Agent TUI Debug &amp; Control</strong><span data-ai-sub>Click cell to pin · Esc unpins</span></div>' +
                '<button type="button" data-ai-close title="Close AI View" aria-label="Close AI View">✕</button>' +
            '</header>' +
            '<section data-ai-sec="telemetry">' +
                '<div data-ai-sec-title><span>1. What the Agent Reads</span><span data-ai-badge>CURSOR</span></div>' +
                '<div data-ai-kv>' +
                    '<div><small>GRID</small><code data-ai-grid>—</code></div>' +
                    '<div><small>CURSOR</small><code data-ai-cursor>—</code></div>' +
                    '<div data-ai-wide><small>MODES</small><code data-ai-modes>—</code></div>' +
                '</div>' +
                '<div data-ai-cell>' +
                    '<div data-ai-cell-head><strong data-ai-coord>(0, 0)</strong><button type="button" data-ai-unpin hidden>Unpin</button></div>' +
                    '<div data-ai-cell-props>' +
                        '<span>Glyph <code data-ai-glyph>␣</code> <code data-ai-cp>U+0020</code></span>' +
                        '<span>FG <i data-ai-fg-sw></i><code data-ai-fg>#e5e9eb</code></span>' +
                        '<span>BG <i data-ai-bg-sw></i><code data-ai-bg>#16181d</code></span>' +
                        '<span>Attrs <code data-ai-attrs>normal</code></span>' +
                    '</div>' +
                '</div>' +
                '<div data-ai-ruler-box>' +
                    '<div data-ai-ruler-bar><span><code>--text --ruler</code> (5-row window)</span>' +
                    '<button type="button" data-ai-copy-full>Copy Full Agent Text</button></div>' +
                    '<pre data-ai-excerpt></pre>' +
                '</div>' +
            '</section>' +
            '<section data-ai-sec="controls">' +
                '<div data-ai-sec-title><span>2. What the Agent Sends</span>' +
                    '<span data-ai-fmt><button type="button" data-fmt="cli" data-active>CLI</button><button type="button" data-fmt="mcp">MCP</button></span>' +
                '</div>' +
                '<div data-ai-cmd-list>' +
                    '<div data-ai-cmd><div data-ai-cmd-bar><span>Capture with coordinates</span><button type="button" data-copy="screenshot">Copy</button></div><code data-cmd="screenshot"></code></div>' +
                    '<div data-ai-cmd><div data-ai-cmd-bar><span>Pointer <select data-ai-mouse-act aria-label="Mouse action">' +
                        '<option value="click" selected>click</option><option value="move">move</option><option value="scroll-down">scroll-down</option>' +
                    '</select></span><span><button type="button" data-run-mouse hidden>Run Click</button><button type="button" data-copy="mouse">Copy</button></span></div><code data-cmd="mouse"></code></div>' +
                    '<div data-ai-cmd><div data-ai-cmd-bar><span>Keystroke <select data-ai-key-sel aria-label="Key selector">' +
                        '<option value="Enter" selected>Enter</option><option value="Escape">Esc</option><option value="Tab">Tab</option>' +
                        '<option value="Up">Up</option><option value="Down">Down</option><option value="C-Space">C-Space</option>' +
                    '</select></span><span><button type="button" data-run-key hidden>Send Key</button><button type="button" data-copy="keys">Copy</button></span></div><code data-cmd="keys"></code></div>' +
                    '<div data-ai-cmd><div data-ai-cmd-bar><span>Event-driven wait (zero sleep)</span><button type="button" data-copy="wait">Copy</button></div><code data-cmd="wait"></code></div>' +
                '</div>' +
            '</section>' +
            '<section data-ai-sec="feed">' +
                '<div data-ai-sec-title><span>3. Live Agent Telemetry Feed</span><small>last 6</small></div>' +
                '<ul data-ai-feed></ul>' +
            '</section>';

        const navEl = root.querySelector('nav');
        if (navEl) root.insertBefore(panel, navEl);
        else root.appendChild(panel);

        const $p = (s) => panel.querySelector(s);
        const unpinBtn = $p('[data-ai-unpin]');
        const runMouseBtn = $p('[data-run-mouse]');
        const runKeyBtn = $p('[data-run-key]');
        const feedEl = $p('[data-ai-feed]');
        let currentPayloads = null, activeTarget = null;

        function pushFeed(kind, text) {
            if (feed.length && feed[0].text === text) return;
            feed.unshift({ kind, text });
            if (feed.length > 6) feed.length = 6;
            feedEl.replaceChildren(...feed.map(item => {
                const li = document.createElement('li');
                li.dataset.feedKind = item.kind;
                li.textContent = item.text;
                return li;
            }));
        }

        function flashCopy(btn, text) {
            if (!text) return;
            try { navigator?.clipboard?.writeText?.(text); } catch {}
            root.dataset.lastCopied = text;
            const prev = btn.textContent;
            btn.textContent = 'Copied';
            setTimeout(() => { btn.textContent = prev; }, 900);
        }

        $p('[data-ai-close]').onclick = () => setEnabled?.(false);
        unpinBtn.onclick = () => { pinnedCell = null; onTargetChange?.(); };
        $p('[data-ai-copy-full]').onclick = (e) => flashCopy(e.currentTarget, lastFullText);
        for (const btn of panel.querySelectorAll('[data-fmt]')) {
            btn.onclick = () => {
                modeFormat = btn.dataset.fmt;
                for (const b of panel.querySelectorAll('[data-fmt]')) b.toggleAttribute('data-active', b === btn);
                renderPayloads();
            };
        }
        $p('[data-ai-mouse-act]').onchange = (e) => {
            mouseAction = e.target.value;
            runMouseBtn.textContent = mouseAction === 'click' ? 'Run Click' : mouseAction === 'move' ? 'Run Move' : 'Run Scroll';
            renderPayloads();
        };
        $p('[data-ai-key-sel]').onchange = (e) => { keyName = e.target.value; renderPayloads(); };
        for (const btn of panel.querySelectorAll('[data-copy]')) {
            btn.onclick = () => {
                const key = btn.dataset.copy;
                const val = currentPayloads?.[modeFormat]?.[key];
                flashCopy(btn, val);
            };
        }

        runMouseBtn.onclick = () => {
            const sess = getLiveSession?.();
            if (!sess || !head?.control || !activeTarget) return;
            const { col, row } = activeTarget;
            if (mouseAction === 'click') {
                sess.sendMouse('press', col, row, 0, {}, 0x88);
                sess.sendMouse('release', col, row, 0, {}, 0x88);
            } else if (mouseAction === 'move') {
                sess.sendMouse('move', col, row, 3, {}, 0x88);
            } else {
                sess.sendMouse('wheelDown', col, row, 3, {}, 0x88);
            }
            pushFeed('send', `agent -> mouse ${mouseAction} @ (${col},${row})`);
        };

        runKeyBtn.onclick = () => {
            const sess = getLiveSession?.();
            if (!sess || !head?.control) return;
            const spec = KEY_MAP[keyName] || { key: keyName, mods: null };
            sess.sendKey(spec.key, spec.mods || {});
            pushFeed('send', `agent -> key ${keyName}`);
        };

        frame.addEventListener('pointermove', (e) => {
            if (!isEnabled() || typeof root._thCellAt !== 'function') return;
            const hit = root._thCellAt(e.clientX, e.clientY);
            const next = hit ? { col: hit.col, row: hit.row } : null;
            if (next?.col === hoverCell?.col && next?.row === hoverCell?.row) return;
            hoverCell = next;
            onTargetChange?.();
        });
        frame.addEventListener('pointerleave', () => {
            if (!hoverCell) return;
            hoverCell = null;
            onTargetChange?.();
        });
        frame.addEventListener('click', (e) => {
            if (!isEnabled() || e.button !== 0 || typeof root._thCellAt !== 'function') return;
            if (getLiveSession?.() && head?.control && !e.altKey && root.dataset.mouseReporting === 'on') return;
            const hit = root._thCellAt(e.clientX, e.clientY);
            if (!hit) return;
            if (pinnedCell && pinnedCell.col === hit.col && pinnedCell.row === hit.row) {
                pinnedCell = null;
            } else {
                pinnedCell = { col: hit.col, row: hit.row };
                pushFeed('pin', `inspect -> pinned (${hit.col},${hit.row})`);
            }
            onTargetChange?.();
        });
        root.addEventListener('keydown', (e) => {
            if (isEnabled() && pinnedCell && e.key === 'Escape') {
                const searchOpen = !root.querySelector('[data-search-ui]')?.hidden;
                const optsOpen = !root.querySelector('[data-options]')?.hidden;
                if (!searchOpen && !optsOpen) {
                    e.preventDefault();
                    e.stopPropagation();
                    pinnedCell = null;
                    onTargetChange?.();
                }
            }
        });

        function renderPayloads() {
            if (!currentPayloads) return;
            const map = currentPayloads[modeFormat];
            for (const k of ['screenshot', 'mouse', 'keys', 'wait']) {
                const el = $p(`[data-cmd="${k}"]`);
                if (el) el.textContent = map[k];
            }
        }

        function currentCanvasTarget() {
            if (!isEnabled()) return null;
            if (pinnedCell) return { col: pinnedCell.col, row: pinnedCell.row, pinned: true };
            if (hoverCell) return { col: hoverCell.col, row: hoverCell.row, pinned: false };
            return null;
        }

        function syncLayout() {
            const on = Boolean(isEnabled());
            panel.hidden = !on;
            root.dataset.aiView = on ? 'on' : '';
            if (!on) hoverCell = null;
        }

        function observeTransitions(f, tel, mPos, mouseRaw) {
            const cur = {
                cols: f.cols, rows: f.rows,
                curCol: tel.curCol, curRow: tel.curRow,
                alt: tel.altScreen, sgr: tel.hasSgr,
                mCol: mPos ? mPos.col : -1, mRow: mPos ? mPos.row : -1,
                mHeld: Boolean(mouseRaw?.held),
            };
            if (!prevObs) {
                prevObs = cur;
                pushFeed('mode', `init -> ${cur.cols}×${cur.rows} (${cur.alt ? 'alt-screen' : 'primary'})`);
                pushFeed('cursor', `cursor -> (${cur.curCol},${cur.curRow})`);
                return;
            }
            if (cur.cols !== prevObs.cols || cur.rows !== prevObs.rows) {
                pushFeed('resize', `resize -> ${cur.cols}×${cur.rows}`);
            }
            if (cur.alt !== prevObs.alt) {
                pushFeed('mode', `mode -> ${cur.alt ? 'alt-screen' : 'primary'}`);
            }
            if (cur.sgr !== prevObs.sgr) {
                pushFeed('mode', `mode -> ${cur.sgr ? 'mouse-sgr' : 'mouse-off'}`);
            }
            if (cur.mCol >= 0 && (cur.mCol !== prevObs.mCol || cur.mRow !== prevObs.mRow || (cur.mHeld && !prevObs.mHeld))) {
                pushFeed('mouse', `mouse ${cur.mHeld ? 'click' : 'move'} @ (${cur.mCol},${cur.mRow})`);
            }
            if (cur.curCol !== prevObs.curCol || cur.curRow !== prevObs.curRow) {
                pushFeed('cursor', `cursor -> (${cur.curCol},${cur.curRow})`);
            }
            prevObs = cur;
        }

        function sync(source, mouse) {
            syncLayout();
            if (!panel || panel.hidden) return;
            const f = source?.f;
            if (!f) return;
            const mPos = typeof globalScope.thAgentView?.resolveMouse === 'function'
                ? globalScope.thAgentView.resolveMouse(mouse, f, source.rowOffset || 0)
                : null;
            let badge = 'CURSOR', tCol = Math.max(0, Math.min(f.cols - 1, f.col | 0)), tRow = Math.max(0, Math.min(f.rows - 1, f.row | 0));
            if (pinnedCell) {
                tCol = Math.min(f.cols - 1, pinnedCell.col);
                tRow = Math.min(f.rows - 1, pinnedCell.row);
                badge = 'PINNED';
            } else if (hoverCell) {
                tCol = Math.min(f.cols - 1, hoverCell.col);
                tRow = Math.min(f.rows - 1, hoverCell.row);
                badge = 'HOVER';
            } else if (mPos) {
                tCol = mPos.col;
                tRow = mPos.row;
                badge = 'MOUSE';
            }
            activeTarget = { col: tCol, row: tRow };
            const pal = getPalette();
            const tel = extractCellTelemetry(source, f, tCol, tRow, pal.color, pal.fg, pal.bg, root.dataset);
            if (!tel) return;
            observeTransitions(f, tel, mPos, mouse);

            $p('[data-ai-badge]').textContent = badge;
            $p('[data-ai-badge]').dataset.kind = badge.toLowerCase();
            unpinBtn.hidden = !pinnedCell;
            $p('[data-ai-grid]').textContent = `${f.cols}×${f.rows}`;
            $p('[data-ai-cursor]').textContent = `col ${tel.curCol}, row ${tel.curRow} (${tel.cursorShape}, ${tel.cursorVisible})`;
            $p('[data-ai-modes]').textContent = tel.modesText;
            $p('[data-ai-coord]').textContent = `Target Cell (${tel.col}, ${tel.row})`;
            $p('[data-ai-glyph]').textContent = tel.displayGlyph;
            $p('[data-ai-cp]').textContent = tel.codepoint;
            $p('[data-ai-fg]').textContent = tel.fgHex;
            $p('[data-ai-fg-sw]').style.background = tel.fgHex;
            $p('[data-ai-bg]').textContent = tel.bgHex;
            $p('[data-ai-bg-sw]').style.background = tel.bgHex;
            $p('[data-ai-attrs]').textContent = tel.attrs.join(', ');

            const ruler = formatAgentRulerText(source, f, mPos, { windowRows: 5, centerRow: tel.row });
            lastFullText = ruler.fullText;
            $p('[data-ai-excerpt]').textContent = ruler.excerptText;

            const rowText = extractRowText(source, f, tel.row);
            currentPayloads = buildControlPayloads({
                pane: head?.pane || head?.title || 'pane',
                col: tel.col, row: tel.row,
                mouseAction, keyName, rowText,
            });
            renderPayloads();

            const liveControllable = Boolean(getLiveSession?.() && head?.control);
            runMouseBtn.hidden = !liveControllable;
            runKeyBtn.hidden = !liveControllable;
        }

        return { sync, syncLayout, getTarget: currentCanvasTarget, getFeed: () => feed.slice() };
    }

    const api = {
        thAgentInspector,
        extractRowText,
        formatAgentRulerText,
        extractCellTelemetry,
        buildControlPayloads,
    };
    Object.assign(globalScope, api);
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
