// Verifies web/agent.js perimeter probe and rolling scrollback against
// synthetic Claude Code, Codex, agy, and plain terminal frames, plus any
// exported HTML recording pages passed on the command line.
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const thAgent = require(path.join(__dirname, 'agent.js'));
const thAgentView = require(path.join(__dirname, 'agent_view.js'));
const thRecording = require(path.join(__dirname, 'reader.js'));
const fzstd = require(path.join(__dirname, 'fzstd.js'));

const {detectSplit, SplitTracker, AgentHistory, extractRow, MAX_HISTORY} = thAgent();

function makeFrame(rows, cols, lines) {
    const glyphs = [''];
    const map = new Map([['', 0]]);
    const g = new Uint32Array(rows * cols);
    const fg = new Uint32Array(rows * cols);
    const bg = new Uint32Array(rows * cols);
    const attr = new Uint32Array(rows * cols);
    const uc = new Uint32Array(rows * cols);
    for (let r = 0; r < rows && r < lines.length; r++) {
        const s = lines[r] || '';
        let c = 0;
        for (const ch of s) {
            if (c >= cols) break;
            let id = map.get(ch);
            if (id === undefined) {
                id = glyphs.length;
                glyphs.push(ch);
                map.set(ch, id);
            }
            g[r * cols + c] = id;
            c++;
        }
    }
    return {
        f: {rows, cols, active: 0, row: rows - 3, col: 2, flags: 1, s: [[g, fg, bg, attr, uc]]},
        glyphs,
    };
}

// 1. Claude Code: sticky prompt at (0,0), diff divider at col 107, footer at row 46.
{
    const rows = 50, cols = 195;
    const lines = Array.from({length: rows}, (_, r) => {
        if (r === 0) return '❯ prompt header'.padEnd(107) + '│' + ' /diff to close';
        if (r < 46) return `  line ${r}`.padEnd(107) + '│' + ` diff ${r}`;
        if (r === 46 || r === 48) return '─'.repeat(cols);
        if (r === 47) return '❯ ';
        return '  bypass permissions on';
    });
    const {f, glyphs} = makeFrame(rows, cols, lines);
    const layout = detectSplit(f, glyphs, null);
    assert.deepStrictEqual(layout, {active: true, topHeader: 1, splitY: 46, splitX: 107});

    // Dynamic paste expansion: splitY moves from 46 up to 27 with label inside rule.
    lines[27] = '─── ↑ 439 more ' + '─'.repeat(cols - 15);
    const expanded = makeFrame(rows, cols, lines);
    const layout2 = detectSplit(expanded.f, expanded.glyphs, layout);
    assert.strictEqual(layout2.active, true);
    assert.strictEqual(layout2.splitY, 27);
    assert.strictEqual(layout2.splitX, 107);
}

// 2. Codex: no sticky top header, no diff panel, chat bar at row 45 & 47.
{
    const rows = 50, cols = 195;
    const lines = Array.from({length: rows}, (_, r) => {
        if (r < 45) return `  codex line ${r}`;
        if (r === 45 || r === 47) return '─'.repeat(cols);
        if (r === 46) return '› Ask Codex to do anything';
        return '  GPT-6.2-Sol';
    });
    const {f, glyphs} = makeFrame(rows, cols, lines);
    assert.deepStrictEqual(detectSplit(f, glyphs, null), {active: true, topHeader: 0, splitY: 45, splitX: 0});
}

// 3. agy: '>' at (0,0), chat bar at row 46 & 48, no diff panel.
{
    const rows = 50, cols = 195;
    const lines = Array.from({length: rows}, (_, r) => {
        if (r === 0) return '> user prompt';
        if (r < 46) return `  agy output ${r}`;
        if (r === 46 || r === 48) return '─'.repeat(cols);
        if (r === 47) return '>';
        return 'esc to cancel';
    });
    const {f, glyphs} = makeFrame(rows, cols, lines);
    assert.deepStrictEqual(detectSplit(f, glyphs, null), {active: true, topHeader: 1, splitY: 46, splitX: 0});
}

// 4. Plain non-agent screen: must not trigger Agent mode.
{
    const rows = 25, cols = 80;
    const lines = Array.from({length: rows}, (_, r) => `plain line ${r}`);
    const {f, glyphs} = makeFrame(rows, cols, lines);
    assert.deepStrictEqual(detectSplit(f, glyphs, null), {active: false, topHeader: 0, splitY: 0, splitX: 0});
}

// 5. Rolling scrollback accumulation + backward seek trimming.
{
    const hist = new AgentHistory();
    const rows = 10, cols = 40;
    const mk = start => {
        const lines = Array.from({length: rows}, (_, r) => {
            if (r < 7) return `msg-${start + r}`;
            if (r === 7 || r === 9) return '─'.repeat(cols);
            return '> ';
        });
        return makeFrame(rows, cols, lines);
    };
    const f1 = mk(0);
    const l1 = detectSplit(f1.f, f1.glyphs, null);
    hist.update(1.0, f1.f, f1.glyphs, l1);
    assert.strictEqual(hist.committed.length, 0);

    const f2 = mk(3);
    hist.update(2.0, f2.f, f2.glyphs, l1);
    assert.deepStrictEqual(hist.committed.map(x => x.key), ['msg-0', 'msg-1', 'msg-2']);

    const f3 = mk(5);
    hist.update(3.0, f3.f, f3.glyphs, l1);
    assert.deepStrictEqual(hist.committed.map(x => x.key), ['msg-0', 'msg-1', 'msg-2', 'msg-3', 'msg-4']);

    // Backward seek to t=2.0 trims lines added at t=3.0.
    hist.update(2.0, f2.f, f2.glyphs, l1);
    assert.deepStrictEqual(hist.committed.map(x => x.key), ['msg-0', 'msg-1', 'msg-2']);
}

// 5a. Finding 1: Static 10-row code screen with repeated "}" + blank lines
// run through AgentHistory.update 10 times must commit 0 rows, even when a
// bottom status/spinner line changes while the top stays static.
{
    const hist = new AgentHistory();
    const rows = 13, cols = 40;
    const baseLines = [
        '}',
        '',
        'fn alpha() {',
        '    return 1;',
        '}',
        '',
        'fn beta() {',
        '    return 2;',
        '}',
        'spinner: |',
        '─'.repeat(cols),
        '> ',
        '─'.repeat(cols),
    ];
    const staticFrame = makeFrame(rows, cols, baseLines);
    const layout = detectSplit(staticFrame.f, staticFrame.glyphs, null);
    assert.strictEqual(layout.active, true);
    for (let i = 0; i < 10; i++) {
        hist.update(i * 0.5, staticFrame.f, staticFrame.glyphs, layout);
    }
    assert.strictEqual(hist.committed.length, 0, 'static repeated-} screen must commit 0 rows');

    // Bottom-line edit while top repeated "}" + blank stays static -> still 0 commits.
    const edited = baseLines.slice();
    edited[9] = 'spinner: /';
    const fEdit = makeFrame(rows, cols, edited);
    hist.update(6.0, fEdit.f, fEdit.glyphs, layout);
    assert.strictEqual(hist.committed.length, 0, 'bottom-line edit must not false-commit repeated "}"');

    // Mostly-blank 3-row overlap ("}", "", "") when screen has >=2 non-blank rows -> 0 commits.
    const histBlank = new AgentHistory();
    const b1 = makeFrame(10, cols, ['alpha', 'beta', '}', '', '', 'gamma', 'delta', '─'.repeat(cols), '> ', '─'.repeat(cols)]);
    const b2 = makeFrame(10, cols, ['}', '', '', 'omega', 'theta', 'iota', 'kappa', '─'.repeat(cols), '> ', '─'.repeat(cols)]);
    const bLay = detectSplit(b1.f, b1.glyphs, null);
    histBlank.update(1.0, b1.f, b1.glyphs, bLay);
    histBlank.update(2.0, b2.f, b2.glyphs, bLay);
    assert.strictEqual(histBlank.committed.length, 0, '3-row overlap with only 1 non-blank row must not commit');
}

// 5b. Finding 2 & 3: 20,000-row cap rollover and incremental backward seek
// in both AgentHistory and AgentView.syncHistory.
{
    function makeMockDom() {
        class MockEl {
            constructor(tag) {
                this.tag = tag;
                this.children = [];
                this.style = {};
                this.dataset = {};
                this._text = '';
                this.clears = 0;
                this.headRemoves = 0;
                this.tailRemoves = 0;
            }
            get childElementCount() { return this.children.length; }
            get firstChild() { return this.children[0] || null; }
            get lastChild() { return this.children[this.children.length - 1] || null; }
            set textContent(v) {
                this._text = v;
                if (v === '') {
                    this.children.length = 0;
                    this.clears++;
                }
            }
            get textContent() { return this._text; }
            appendChild(node) {
                if (node.tag === '#frag') {
                    for (const ch of node.children) this.appendChild(ch);
                    node.children.length = 0;
                    return node;
                }
                node.parent = this;
                this.children.push(node);
                return node;
            }
            remove() {
                if (!this.parent) return;
                const p = this.parent;
                const idx = p.children.indexOf(this);
                if (idx === 0) p.headRemoves++;
                else if (idx === p.children.length - 1) p.tailRemoves++;
                if (idx >= 0) p.children.splice(idx, 1);
                this.parent = null;
            }
            querySelector() { return new MockEl('canvas'); }
        }
        global.document = {
            createElement: tag => new MockEl(tag),
            createDocumentFragment: () => new MockEl('#frag'),
        };
        const nodes = new Map();
        const root = {
            querySelector: sel => {
                if (!nodes.has(sel)) nodes.set(sel, new MockEl(sel));
                return nodes.get(sel);
            },
        };
        return {root, nodes};
    }

    const hist = new AgentHistory();
    const rows = 8, cols = 30;
    const mk = start => {
        const lines = Array.from({length: rows}, (_, r) => {
            if (r < 5) return `row-${start + r}`;
            if (r === 5 || r === 7) return '─'.repeat(cols);
            return '> ';
        });
        return makeFrame(rows, cols, lines);
    };
    const f0 = mk(0);
    const lay = detectSplit(f0.f, f0.glyphs, null);
    hist.update(0, f0.f, f0.glyphs, lay);
    // Pre-fill near MAX_HISTORY, then scroll past the cap via update().
    for (let i = 0; i < MAX_HISTORY - 2; i++) {
        hist.committed.push({time: 1 + i * 0.001, runs: [{text: `pre-${i}`, fg: 0, bg: 0, flags: 0, underline: 0, ucolor: 0}], key: `pre-${i}`, sig: `pre-${i}`});
    }
    hist.version++;

    const {root} = makeMockDom();
    const AgentView = thAgentView();
    const view = new AgentView(root, {
        color: (_, d) => d, foreground: '#fff', background: '#000',
        fonts: 'monospace', cellRatio: 0.6, drawShape: () => false, colorEmoji: /$^/,
    });
    view.syncHistory(hist);
    assert.strictEqual(view.histEl.childElementCount, MAX_HISTORY - 2);
    const clearsBefore = view.histEl.clears;

    // Scroll by 2 twice -> pushes 4 rows, crossing MAX_HISTORY by 2.
    const f1 = mk(2);
    hist.update(100, f1.f, f1.glyphs, lay);
    const f2 = mk(4);
    hist.update(101, f2.f, f2.glyphs, lay);
    assert.strictEqual(hist.committed.length, MAX_HISTORY);
    assert.strictEqual(hist.dropped, 2);
    assert.strictEqual(hist.committed[hist.committed.length - 1].key, 'row-3');

    view.syncHistory(hist);
    assert.strictEqual(view.histEl.childElementCount, MAX_HISTORY);
    assert.strictEqual(view.histEl.headRemoves, 2, 'rollover must remove 2 dropped head DOM nodes');
    assert.strictEqual(view.histEl.clears, clearsBefore, 'rollover must not clear and rebuild DOM');
    assert.strictEqual(view.histEl.lastChild.children[0].textContent, 'row-3');

    // Backward seek trims the 2 rows added at t=101 incrementally via tail pops.
    hist.update(100, f1.f, f1.glyphs, lay);
    assert.strictEqual(hist.committed.length, MAX_HISTORY - 2);
    assert.strictEqual(hist.dropped, 2);
    view.syncHistory(hist);
    assert.strictEqual(view.histEl.childElementCount, MAX_HISTORY - 2);
    assert.strictEqual(view.histEl.tailRemoves, 2, 'backward seek must pop tail DOM nodes');
    assert.strictEqual(view.histEl.clears, clearsBefore, 'backward seek must not clear and rebuild DOM');
    delete global.document;
}

// 5c. Finding 5: Style-only change (same text, different fg/bg/flags/underline/ucolor)
// produces a different row signature.
{
    const a = makeFrame(2, 20, ['hello world', '']);
    const b = makeFrame(2, 20, ['hello world', '']);
    b.f.s[0][2][0] = 5; // change bg on cell 0
    const ra = extractRow(a.f, a.glyphs, 0, 20);
    const rb = extractRow(b.f, b.glyphs, 0, 20);
    assert.strictEqual(ra.key, rb.key);
    assert.notStrictEqual(ra.sig, rb.sig, 'bg change must alter sig');

    const c = makeFrame(2, 20, ['hello world', '']);
    c.f.s[0][1][2] = 7; // change fg on cell 2
    assert.notStrictEqual(ra.sig, extractRow(c.f, c.glyphs, 0, 20).sig, 'fg change must alter sig');

    const d = makeFrame(2, 20, ['hello world', '']);
    d.f.s[0][3][0] = 1 | (2 << 8); // bold + underline
    d.f.s[0][4][0] = 9; // ucolor
    assert.notStrictEqual(ra.sig, extractRow(d.f, d.glyphs, 0, 20).sig, 'flags/underline/ucolor change must alter sig');
}

// 5d. Finding 4: Forward seek populates history from intermediate frames via catchUp.
{
    const rows = 10, cols = 40;
    const mk = start => {
        const lines = Array.from({length: rows}, (_, r) => {
            if (r < 7) return `line-${start + r}`;
            if (r === 7 || r === 9) return '─'.repeat(cols);
            return '> ';
        });
        return makeFrame(rows, cols, lines);
    };
    const mockRec = {
        glyphs: [''],
        show(t) {
            const step = Math.floor(t);
            const built = mk(step * 2);
            this.glyphs = built.glyphs;
            this.f = built.f;
            return built.f;
        },
    };
    const hist = new AgentHistory();
    const f0 = mockRec.show(0);
    const lay = detectSplit(f0, mockRec.glyphs, null);
    hist.update(0, f0, mockRec.glyphs, lay);
    assert.strictEqual(hist.committed.length, 0);

    // Jump straight from t=0 to t=64.0 (long 64s recording with 1 row scrolled every 0.5s).
    const longRec = {
        glyphs: [''],
        show(t) {
            const built = mk(Math.floor(t * 2));
            this.glyphs = built.glyphs;
            this.f = built.f;
            return built.f;
        },
    };
    const longHist = new AgentHistory();
    const lf0 = longRec.show(0);
    const lLay = detectSplit(lf0, longRec.glyphs, null);
    longHist.update(0, lf0, longRec.glyphs, lLay);
    longHist.catchUp(longRec, 0, 64.0, lLay);
    const lfEnd = longRec.show(64.0);
    longHist.update(64.0, lfEnd, longRec.glyphs, lLay);
    assert.strictEqual(longHist.committed.length, 128, `64s seek should capture all 128 rows, got ${longHist.committed.length}`);
    assert.strictEqual(longHist.committed[0].key, 'line-0');
    assert.strictEqual(longHist.committed[127].key, 'line-127');

    // 4x playback run at 60fps (0.067 s/frame) with 2 rows scrolled per beat (0.0625 s).
    const fastRec = {
        glyphs: [''],
        show(t) {
            const beat = Math.floor(t / 0.0625);
            const built = mk(beat * 2);
            this.glyphs = built.glyphs;
            this.f = built.f;
            return built.f;
        },
    };
    const fastHist = new AgentHistory();
    const ff0 = fastRec.show(0);
    const fLay = detectSplit(ff0, fastRec.glyphs, null);
    fastHist.update(0, ff0, fastRec.glyphs, fLay);
    for (let i = 1; i <= 30; i++) {
        const t = i * 0.067;
        const fromT = fastHist.lastTime;
        if (t - fromT >= 0.0625) fastHist.catchUp(fastRec, fromT, t, fLay);
        const ff = fastRec.show(t);
        fastHist.update(t, ff, fastRec.glyphs, fLay);
    }
    const wantRows = Math.floor((30 * 0.067) / 0.0625) * 2;
    assert.strictEqual(fastHist.committed.length, wantRows, `4x playback should capture ${wantRows} rows, got ${fastHist.committed.length}`);
}

// 5e. Finding 6: SplitTracker hysteresis (no auto-enable on single transient "─"
// or identical transient frame redrawn twice in 33 ms, and tolerates a single
// redraw-glitch frame once active).
{
    const tracker = new SplitTracker();
    const rows = 12, cols = 40;
    const transient = makeFrame(rows, cols, Array.from({length: rows}, (_, r) =>
        r === 8 ? '─'.repeat(cols) : `plain ${r}`
    ));
    const plain = makeFrame(rows, cols, Array.from({length: rows}, (_, r) => `plain ${r}`));
    const agentFrame = makeFrame(rows, cols, Array.from({length: rows}, (_, r) => {
        if (r === 8 || r === 10) return '─'.repeat(cols);
        if (r === 9) return '> ';
        return `msg ${r}`;
    }));

    // Identical transient "─" frame drawn twice in 33 ms must NOT auto-enable.
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.0).active, false);
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.033).active, false);
    // Persisting >= 0.25 s later confirms a real split.
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.30).active, true);
    // Reset and verify single transient followed by plain stays inactive.
    tracker.reset();
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 2.0).active, false);
    assert.strictEqual(tracker.update(plain.f, plain.glyphs, 2.033).active, false);

    // Real agent frame with footer structure activates immediately.
    assert.strictEqual(tracker.update(agentFrame.f, agentFrame.glyphs, 3.0).active, true);
    // Single redraw-glitch frame must be tolerated without flickering out.
    assert.strictEqual(tracker.update(plain.f, plain.glyphs, 3.033).active, true);
    // Recovery frame resets miss counter.
    assert.strictEqual(tracker.update(agentFrame.f, agentFrame.glyphs, 3.066).active, true);
    // Two consecutive non-split frames drop cleanly out of Agent mode.
    assert.strictEqual(tracker.update(plain.f, plain.glyphs, 3.1).active, true);
    assert.strictEqual(tracker.update(plain.f, plain.glyphs, 3.133).active, false);
}

// 6. Optional real exported HTML page verification.
for (const file of process.argv.slice(2)) {
    const page = fs.readFileSync(file, 'utf8');
    const head = JSON.parse(page.match(/data-th-head>([^<]+)</)[1]);
    const blocks = new Map();
    for (const [, index, data] of page.matchAll(/data-th-chunk="(\d+)">([^<]*)</g)) {
        blocks.set(Number(index), new Uint8Array(Buffer.from(data, 'base64')));
    }
    const Recording = thRecording(fzstd.decompress);
    const rec = new Recording([...blocks.keys()].sort((a, b) => a - b), s => blocks.get(s));
    const at = head.to;
    const frame = rec.show(at, false);
    const layout = detectSplit(frame, rec.glyphs, null);
    console.log(`${path.basename(file)}: ${frame.cols}x${frame.rows} -> active=${layout.active} topHeader=${layout.topHeader} splitY=${layout.splitY} splitX=${layout.splitX}`);
    assert.strictEqual(layout.active, true, `${file} did not detect Agent mode at end of recording`);
}

console.log('check_agent: PASS');
