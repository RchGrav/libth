// Verifies Web Player AI View ruler + target reticle, exact `--text --ruler`
// formatter, cell telemetry, CLI/MCP control primitives, live execution, and
// rolling 6-entry telemetry feed.
'use strict';
const assert = require('node:assert/strict');
const thAgentView = require('./agent_view.js');
const {
    thAgentInspector,
    extractRowText,
    formatAgentRulerText,
    extractCellTelemetry,
    buildControlPayloads,
} = require('./agent_inspector.js');

globalThis.thAgentView = thAgentView;

// Build a synthetic 24x8 Pinot terminal frame with styled cells, wide char, cursor, and modes.
function makeMockSource(cols = 24, rows = 8, altScreen = false, mouseMode = 3) {
    const glyphs = ['', ' ', '[', 'R', 'u', 'n', ']', '火', 'O', 'K'];
    const glyphOf = ch => {
        let i = glyphs.indexOf(ch);
        if (i < 0) { i = glyphs.length; glyphs.push(ch); }
        return i;
    };
    const total = cols * rows;
    const gLayer = new Uint32Array(total).fill(1);
    const fgLayer = new Uint32Array(total);
    const bgLayer = new Uint32Array(total);
    const attrLayer = new Uint32Array(total);
    const ulLayer = new Uint32Array(total);

    const putStr = (r, c, str, fg = 0, bg = 0, attr = 0) => {
        let x = c;
        for (const ch of str) {
            if (x >= cols) break;
            const idx = r * cols + x;
            gLayer[idx] = glyphOf(ch);
            fgLayer[idx] = fg;
            bgLayer[idx] = bg;
            attrLayer[idx] = attr;
            if (attr & 2048) {
                x++;
                if (x < cols) attrLayer[r * cols + x] = 0x1000;
            }
            x++;
        }
    };
    putStr(1, 2, '[Run]', 257 + 0x112233, 257 + 0x9df3ce, 1 | 32); // bold + reverse
    putStr(3, 4, 'Status: OK', 257 + 0x34d399, 0, 8); // underline
    putStr(5, 6, '火', 257 + 0xff5500, 0, 2048); // wide char at (6,5), cont at (7,5)

    return {
        glyphs,
        spFl: altScreen ? 1 : 0,
        mouseMode,
        f: {
            pinot: true,
            cols,
            rows,
            col: 14,
            row: 3,
            flags: 1 | (2 << 2), // visible bar cursor
            mouseMode,
            active: 0,
            s: [[gLayer, fgLayer, bgLayer, attrLayer, ulLayer]],
        },
    };
}

const colorFn = (v, def) => (v >= 257 ? '#' + ((v - 257) & 0xffffff).toString(16).padStart(6, '0') : def);

// 1. Verify exact `backmux screenshot --text --ruler` formatting & 5-row excerpt.
{
    const src = makeMockSource(24, 8, true, 3);
    assert.equal(extractRowText(src, src.f, 1), '  [Run]');
    assert.equal(extractRowText(src, src.f, 3), '    Status: OK');
    assert.equal(extractRowText(src, src.f, 5), '      火');

    const fmt = formatAgentRulerText(src, src.f, { col: 3, row: 1 }, { windowRows: 5, centerRow: 3 });
    assert.equal(fmt.headerLines[0], '   0         1         2   ');
    assert.equal(fmt.headerLines[1], '   012345678901234567890123');
    assert.equal(fmt.bodyLines.length, 5);
    assert.equal(fmt.startRow, 1);
    assert.equal(fmt.bodyLines[0], ' 1|  [Run]');
    assert.equal(fmt.bodyLines[2], ' 3|    Status: OK');
    assert.equal(fmt.footer, 'CURSOR: col 14, row 3   SIZE: 24x8   MOUSE: col 3, row 1');
    assert(fmt.fullText.includes(' 0|\n 1|  [Run]\n'));
    assert(fmt.fullText.endsWith(fmt.footer + '\n'));
}

// 2. Verify cell telemetry (reverse FG/BG swap, attributes, wide continuation, modes, cursor).
{
    const src = makeMockSource(24, 8, true, 3);
    const btnCell = extractCellTelemetry(src, src.f, 3, 1, colorFn, '#e5e9eb', '#16181d', { mouseReporting: 'on' });
    assert.equal(btnCell.glyph, 'R');
    assert.equal(btnCell.codepoint, 'U+0052');
    // Reverse swaps rawFg (#112233) and rawBg (#9df3ce)
    assert.equal(btnCell.fgHex, '#9df3ce');
    assert.equal(btnCell.bgHex, '#112233');
    assert.deepEqual(btnCell.attrs, ['bold', 'reverse']);
    assert.equal(btnCell.cursorShape, 'bar');
    assert.equal(btnCell.cursorVisible, 'visible');
    assert(btnCell.modesText.includes('Alt-Screen'));
    assert(btnCell.modesText.includes('Mouse SGR'));

    // Inspecting right half of wide character '火' at (7, 5) resolves '火' + wide (right)
    const wideRight = extractCellTelemetry(src, src.f, 7, 5, colorFn, '#e5e9eb', '#16181d', {});
    assert.equal(wideRight.glyph, '火');
    assert.equal(wideRight.codepoint, 'U+706B');
    assert(wideRight.attrs.includes('wide (right)'));
}

// 3. Verify CLI & MCP control primitive generation.
{
    const p = buildControlPayloads({
        pane: 'tui-demo',
        col: 3,
        row: 1,
        mouseAction: 'click',
        keyName: 'Enter',
        rowText: '  [Run]  ',
    });
    assert.equal(p.cli.screenshot, 'backmux screenshot tui-demo --text --ruler');
    assert.equal(p.cli.mouse, 'backmux send tui-demo --mouse click,3,1');
    assert.equal(p.cli.keys, 'backmux send tui-demo --keys Enter');
    assert.equal(p.cli.wait, 'backmux wait tui-demo --match "[Run]"');
    assert(p.mcp.mouse.includes('"action":"process.send"'));
    assert(p.mcp.mouse.includes('"mouse":"click,3,1"'));
    assert(p.mcp.wait.includes('"match":"[Run]"'));
}

// 4. Verify thAgentView target reticle resolution & footer callout.
{
    const src = makeMockSource(24, 8);
    const t = thAgentView.resolveTarget({ col: 3, row: 1, pinned: true }, src.f);
    assert.deepEqual(t, { col: 3, row: 1, pinned: true });
    assert.equal(thAgentView.resolveTarget({ col: 99, row: 1 }, src.f), null);
    const m = thAgentView.metrics(24, 8, true, true);
    assert(m.totalRows > 8 && m.totalCols >= 24);
    const foot = thAgentView.footerLinesFor(80, 24, {
        curCol: 14, curRow: 3,
        hasMouse: true, mCol: 2, mRow: 1,
        hasTarget: true, tCol: 3, tRow: 1, tPinned: true,
    });
    assert(foot.join(' ').includes('PINNED: col 3, row 1'));
}

// 5. Verify DOM inspector lifecycle: hover, pin/unpin, live Run Click / Send Key, rolling feed.
{
    function makeEl(tag) {
        const listeners = {};
        const attrs = new Map();
        const rawDataset = {};
        const dataset = new Proxy(rawDataset, {
            set(obj, prop, val) {
                obj[prop] = String(val);
                const kebab = 'data-' + String(prop).replace(/[A-Z]/g, c => '-' + c.toLowerCase());
                attrs.set(kebab, String(val));
                return true;
            },
        });
        const el = {
            tagName: tag.toUpperCase(),
            hidden: false,
            dataset,
            style: {},
            value: '',
            textContent: '',
            children: [],
            parentElement: null,
            setAttribute(k, v) { attrs.set(k, String(v)); },
            getAttribute(k) { return attrs.get(k) ?? null; },
            hasAttribute(k) { return attrs.has(k); },
            toggleAttribute(k, force) {
                const on = force === undefined ? !attrs.has(k) : Boolean(force);
                if (on) attrs.set(k, ''); else attrs.delete(k);
                return on;
            },
            appendChild(c) { c.parentElement = el; el.children.push(c); return c; },
            insertBefore(c, ref) {
                c.parentElement = el;
                const i = el.children.indexOf(ref);
                if (i >= 0) el.children.splice(i, 0, c); else el.children.push(c);
                return c;
            },
            replaceChildren(...nodes) { el.children = []; for (const n of nodes) el.appendChild(n); },
            addEventListener(ev, fn) { (listeners[ev] ||= []).push(fn); },
            dispatch(ev, detail) { for (const fn of listeners[ev] || []) fn(detail); },
            set innerHTML(html) {
                el.children = [];
                // Minimal data-* attribute element extractor for unit testing inspector nodes.
                const re = /<(header|section|div|span|strong|small|code|button|select|pre|ul|i)\b([^>]*)>([^<]*)/g;
                let m;
                while ((m = re.exec(html))) {
                    const child = makeEl(m[1]);
                    child.textContent = m[3] || '';
                    const attrRe = /(data-[a-z-]+)(?:="([^"]*)")?/g;
                    let am;
                    while ((am = attrRe.exec(m[2]))) {
                        const val = am[2] ?? '';
                        child.setAttribute(am[1], val);
                        const camel = am[1].slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
                        child.dataset[camel] = val;
                    }
                    if (/\bhidden\b/.test(m[2])) child.hidden = true;
                    el.appendChild(child);
                }
            },
            querySelectorAll(sel) {
                const out = [];
                const match = node => {
                    const m = sel.match(/^\[([a-z-]+)(?:="([^"]*)")?\]$/);
                    if (!m) return node.tagName.toLowerCase() === sel.toLowerCase();
                    if (!node.hasAttribute(m[1])) return false;
                    return m[2] === undefined || node.getAttribute(m[1]) === m[2];
                };
                const walk = node => {
                    for (const c of node.children) {
                        if (match(c)) out.push(c);
                        walk(c);
                    }
                };
                walk(el);
                return out;
            },
            querySelector(sel) { return el.querySelectorAll(sel)[0] || null; },
        };
        return el;
    }

    globalThis.document = { createElement: makeEl };
    const root = makeEl('section');
    const frame = makeEl('div');
    const nav = makeEl('nav');
    root.appendChild(frame);
    root.appendChild(nav);
    root._thCellAt = (x, y) => ({ col: x, row: y });

    let aiEnabled = true;
    const sent = [];
    const liveSession = {
        sendMouse: (kind, col, row) => sent.push(`mouse:${kind}:${col}:${row}`),
        sendKey: (key, mods) => sent.push(`key:${key}:${Boolean(mods?.ctrlKey)}`),
    };
    const src = makeMockSource(24, 8, false, 3);
    const insp = thAgentInspector({
        root, frame,
        head: { pane: 'demo', control: true },
        isEnabled: () => aiEnabled,
        setEnabled: (on) => { aiEnabled = on; insp.sync(src, null); },
        getPalette: () => ({ color: colorFn, fg: '#e5e9eb', bg: '#16181d' }),
        getLiveSession: () => liveSession,
        onTargetChange: () => insp.sync(src, null),
    });

    insp.sync(src, null);
    const panel = root.querySelector('[data-agent-inspector]');
    assert(panel && !panel.hidden, 'inspector must show when AI View is enabled');

    // Hovering previews (3, 1); clicking pins (3, 1)
    frame.dispatch('pointermove', { clientX: 3, clientY: 1 });
    assert.deepEqual(insp.getTarget(), { col: 3, row: 1, pinned: false });
    frame.dispatch('click', { button: 0, clientX: 3, clientY: 1, altKey: true });
    assert.deepEqual(insp.getTarget(), { col: 3, row: 1, pinned: true });
    assert.equal(panel.querySelector('[data-cmd="mouse"]').textContent, 'backmux send demo --mouse click,3,1');

    // Live demo execution buttons dispatch exact mouse & key events into liveSession
    panel.querySelector('[data-run-mouse]').onclick();
    panel.querySelector('[data-run-key]').onclick();
    assert.deepEqual(sent, ['mouse:press:3:1', 'mouse:release:3:1', 'key:Enter:false']);

    // State transitions feed caps at rolling last 6 entries
    for (let i = 0; i < 8; i++) {
        src.f.col = i;
        insp.sync(src, { valid: true, x: i, y: 2, held: i % 2 });
    }
    const feed = insp.getFeed();
    assert.equal(feed.length, 6, 'telemetry feed must cap at rolling last 6 transitions');

    // Unchecking AI View hides panel cleanly
    panel.querySelector('[data-ai-close]').onclick();
    assert.equal(panel.hidden, true);
    assert.equal(root.dataset.aiView, '');
    delete globalThis.document;
}

console.log('check_ai_view: PASS');
