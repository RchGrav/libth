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

// 5. Exact move-driven capture (onRowScroll) including >1 screen scrolling
// inside a single 62.5 ms beat (0 rows lost!) + backward seek trimming.
{
    const hist = new AgentHistory();
    hist.capturing = true;
    const rows = 10, cols = 40;
    const mk = start => {
        const lines = Array.from({length: rows}, (_, r) => {
            if (r < 7) return `msg-${start + r}`;
            if (r === 7 || r === 9) return '─'.repeat(cols);
            return '> ';
        });
        return makeFrame(rows, cols, lines);
    };

    // Simulate 10 upward scrolls of 2 rows each (= 20 rows, nearly 3 full
    // 7-row screens!) all inside a single 62.5 ms beat at t=1.0, using
    // full-screen scroll bounds (top=0, bottom=9 > splitY=7).
    for (let step = 0; step < 10; step++) {
        const before = mk(step * 2);
        hist.onRowScroll(0, rows - 1, 2, [0, 0, 16, step * 10], 1.0, before.f, before.glyphs);
    }
    assert.strictEqual(hist.committed.length, 20, 'all 20 scrolled rows inside one beat must be captured');
    assert.strictEqual(hist.committed[0].key, 'msg-0');
    assert.strictEqual(hist.committed[19].key, 'msg-19');
    // Replaying an already-seen op position must produce 0 duplicates.
    hist.onRowScroll(0, rows - 1, 2, [0, 0, 16, 90], 1.0, mk(18).f, mk(18).glyphs);
    assert.strictEqual(hist.committed.length, 20, 'duplicate pos must be ignored');

    // Add 3 more rows at t=2.0, then seek backward via trimToPos -> trims only t=2.0 rows.
    const f2 = mk(20);
    hist.onRowScroll(0, rows - 1, 3, [0, 0, 32, 0], 2.0, f2.f, f2.glyphs);
    const l1 = detectSplit(f2.f, f2.glyphs, null);
    hist.update(2.0, f2.f, f2.glyphs, l1, [0, 0, 32, 1]);
    assert.strictEqual(hist.committed.length, 23);

    hist.update(1.5, f2.f, f2.glyphs, l1, [0, 0, 24, 0]);
    assert.strictEqual(hist.committed.length, 20);
    assert.strictEqual(hist.committed[19].key, 'msg-19');
}

// 5a. Static 10-row code screen with repeated "}" + blank lines run through
// AgentHistory.update 10 times must commit 0 rows.
{
    const hist = new AgentHistory();
    hist.capturing = true;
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

    const edited = baseLines.slice();
    edited[9] = 'spinner: /';
    const fEdit = makeFrame(rows, cols, edited);
    hist.update(6.0, fEdit.f, fEdit.glyphs, layout);
    assert.strictEqual(hist.committed.length, 0, 'bottom-line edit must commit 0 rows');
}

// 5b. 20,000-row cap rollover and incremental backward seek
// in both AgentHistory and AgentView.syncHistory.
{
    function makeMockDom() {
        class MockEl {
            constructor(tag) {
                Object.assign(this, {tag, children: [], style: {}, dataset: {}, _text: '', clears: 0, headRemoves: 0, tailRemoves: 0});
            }
            get childElementCount() { return this.children.length; }
            get firstChild() { return this.children[0] || null; }
            get lastChild() { return this.children[this.children.length - 1] || null; }
            set textContent(v) { this._text = v; if (v === '') { this.children.length = 0; this.clears++; } }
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
                const p = this.parent;
                if (!p) return;
                const idx = p.children.indexOf(this);
                if (idx === 0) p.headRemoves++;
                else if (idx === p.children.length - 1) p.tailRemoves++;
                if (idx >= 0) p.children.splice(idx, 1);
                this.parent = null;
            }
            querySelector() { return new MockEl('canvas'); }
        }
        global.document = {createElement: tag => new MockEl(tag), createDocumentFragment: () => new MockEl('#frag')};
        const nodes = new Map();
        const root = {querySelector: sel => (nodes.has(sel) || nodes.set(sel, new MockEl(sel)), nodes.get(sel))};
        return {root, nodes};
    }

    const hist = new AgentHistory();
    hist.capturing = true;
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

    hist.onRowScroll(0, 4, 2, [0, 0, 100, 0], 100, mk(0).f, mk(0).glyphs);
    hist.onRowScroll(0, 4, 2, [0, 0, 101, 0], 101, mk(2).f, mk(2).glyphs);
    hist.update(101, mk(4).f, mk(4).glyphs, lay, [0, 0, 101, 1]);
    assert.strictEqual(hist.committed.length, MAX_HISTORY);
    assert.strictEqual(hist.dropped, 2);
    assert.strictEqual(hist.committed[hist.committed.length - 1].key, 'row-3');

    view.syncHistory(hist);
    assert.strictEqual(view.histEl.childElementCount, MAX_HISTORY);
    assert.strictEqual(view.histEl.headRemoves, 2, 'rollover must remove 2 dropped head DOM nodes');
    assert.strictEqual(view.histEl.clears, clearsBefore, 'rollover must not clear and rebuild DOM');
    assert.strictEqual(view.histEl.lastChild.children[0].textContent, 'row-3');

    // Backward seek trims the 2 rows added at t=101 incrementally via tail pops.
    hist.update(100, mk(2).f, mk(2).glyphs, lay, [0, 0, 100, 1]);
    assert.strictEqual(hist.committed.length, MAX_HISTORY - 2);
    assert.strictEqual(hist.dropped, 2);
    view.syncHistory(hist);
    assert.strictEqual(view.histEl.childElementCount, MAX_HISTORY - 2);
    assert.strictEqual(view.histEl.tailRemoves, 2, 'backward seek must pop tail DOM nodes');
    assert.strictEqual(view.histEl.clears, clearsBefore, 'backward seek must not clear and rebuild DOM');
    delete global.document;
}

// 5c. Style-only change (same text, different fg/bg/flags/underline/ucolor)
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

// 5d. Resumable multi-step catchUpStep across multiple slices/chunks (0 rows skipped!).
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
    // Mock Recording with 2 chunks x 4 slices (= 120 seconds, 8 slices total).
    // Each slice emits 5 scroll ops of 2 rows each (= 10 rows/slice, 80 rows total).
    const SLICE_NS = 240 * 62500000;
    const mockRec = {
        starts: [0, 4 * SLICE_NS],
        index: -1,
        slice: -1,
        emitted: 0,
        onRowScroll: null,
        chunk() { return {offsets: [0, 1, 2, 3]}; },
        enter(index, slice) {
            this.index = index;
            this.slice = slice;
            this.emitted = 0;
        },
        to(beat) {
            const ci = this.index === 0 ? 0 : 1;
            const globalSlice = ci * 4 + this.slice;
            const targetOps = beat >= 240 ? 5 : Math.min(5, Math.floor(beat / 40) + 1);
            while (this.emitted < targetOps) {
                const rowBase = globalSlice * 10 + this.emitted * 2;
                const built = mk(rowBase);
                this.f = built.f;
                this.glyphs = built.glyphs;
                const opBeat = this.emitted * 40;
                const at = (this.index + (this.slice * 240 + opBeat) * 62500000) / 1e9;
                if (this.onRowScroll) this.onRowScroll(0, rows - 1, 2, [this.index, this.slice, opBeat, this.emitted], at, built.f, built.glyphs);
                this.emitted++;
            }
        },
        show(sec) {
            const built = mk(Math.floor(sec));
            this.f = built.f;
            this.glyphs = built.glyphs;
            return built.f;
        },
    };
    const hist = new AgentHistory();
    hist.attach(mockRec);
    // Use budgetMs = 0? Note: budgetMs > 0 triggers pause; simulate slow clock
    // with Date.now override so catchUpStep MUST pause and resume across multiple steps.
    const realNow = Date.now;
    let fakeNow = 1000;
    Date.now = () => (fakeNow += 25); // exceeds 20 ms budget on every slice!
    let calls = 0;
    let res = {done: false};
    try {
        while (!res.done) {
            calls++;
            res = hist.catchUpStep(mockRec, 119.5, 20);
            assert.ok(calls <= 200, 'catchUpStep must terminate');
        }
    } finally {
        Date.now = realNow;
    }
    assert.ok(calls >= 20, `expected intra-slice resumable catchUp (>=20 steps), got ${calls}`);
    assert.strictEqual(hist.committed.length, 80, `all 80 scrolled rows across 8 slices must be captured, got ${hist.committed.length}`);
    assert.strictEqual(hist.committed[0].key, 'line-0');
    assert.strictEqual(hist.committed[79].key, 'line-79');
}

// 5e. SplitTracker hysteresis: identical transient "─" in 33 ms rejected,
// scrolling "─" moving across different splitY rows rejected, persistent
// same-splitY confirmed, and single redraw-glitch tolerated once active.
{
    const tracker = new SplitTracker();
    const rows = 12, cols = 40;
    const ruleAt = y => makeFrame(rows, cols, Array.from({length: rows}, (_, r) =>
        r === y ? '─'.repeat(cols) : `plain ${r}`
    ));
    const transient = ruleAt(8);
    const plain = makeFrame(rows, cols, Array.from({length: rows}, (_, r) => `plain ${r}`));
    const agentFrame = makeFrame(rows, cols, Array.from({length: rows}, (_, r) => {
        if (r === 8 || r === 10) return '─'.repeat(cols);
        if (r === 9) return '> ';
        return `msg ${r}`;
    }));

    // Identical transient "─" frame drawn twice in 33 ms must NOT auto-enable.
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.0).active, false);
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.033).active, false);
    // Persisting at same splitY >= 0.25 s later confirms a real split.
    assert.strictEqual(tracker.update(transient.f, transient.glyphs, 1.30).active, true);

    // Scrolling "─" rule moving upward across different splitY rows (10 -> 9 -> 8)
    // must NEVER trigger Agent mode.
    tracker.reset();
    assert.strictEqual(tracker.update(ruleAt(10).f, ruleAt(10).glyphs, 2.0).active, false);
    assert.strictEqual(tracker.update(ruleAt(9).f, ruleAt(9).glyphs, 2.3).active, false);
    assert.strictEqual(tracker.update(ruleAt(8).f, ruleAt(8).glyphs, 2.6).active, false);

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

// 6. Real exported HTML recording verification.
if (process.argv[2] === '--real-test') {
    const file = process.argv[3];
    const wantCount = Number(process.argv[4]);
    const multiBeatSec = Number(process.argv[5]);
    const page = fs.readFileSync(file, 'utf8');
    const head = JSON.parse(page.match(/data-th-head>([^<]+)</)[1]);
    const blocks = new Map();
    for (const [, index, data] of page.matchAll(/data-th-chunk="(\d+)">([^<]*)</g)) {
        blocks.set(Number(index), new Uint8Array(Buffer.from(data, 'base64')));
    }
    const Recording = thRecording(fzstd.decompress);
    const makeRec = () => new Recording([...blocks.keys()].sort((a, b) => a - b), s => blocks.get(s));
    // every row once, in the order it scrolled off: row-0, row-1, ...
    const order = Array.from({length: wantCount}, (_, i) => `row-${i}`);
    const rows = h => h.committed.map(x => x.key).filter(k => k.startsWith('row-'));

    // (a) Full-screen scrolls + multi-scroll beat + 2+ slices via catchUpStep.
    const rec1 = makeRec();
    const h1 = new AgentHistory();
    h1.attach(rec1);
    let r = {done: false};
    while (!r.done) r = h1.catchUpStep(rec1, head.to, 5, false);
    assert.deepStrictEqual(rows(h1), order, 'catchUpStep: every row once, in order');

    // (b) Playing forward across the 15 s slice boundary with smooth=true -> 0 duplicates.
    const rec2 = makeRec();
    const h2 = new AgentHistory();
    h2.attach(rec2);
    h2.capturing = true;
    for (let t = head.from; t <= head.to + 0.05; t += 0.05) {
        const at = Math.min(head.to, t);
        if (h2.needsCatchUp(rec2, at)) {
            let sr = {done: false};
            while (!sr.done) sr = h2.catchUpStep(rec2, at, 20, true);
        }
        rec2.show(at, true);
    }
    rec2.show(head.to, false);
    assert.deepStrictEqual(rows(h2), order, 'smooth play across a slice boundary: every row once, in order');

    // (c) Backward seek mid-beat during play trims undone ops and re-playing
    // forward recaptures them with 0 duplicates.
    h2.capturing = false;
    rec2.show(multiBeatSec + 0.02, true); // mid-beat into the multi-scroll beat
    h2.trimToPos(rec2.cursorPos());
    const midCount = h2.committed.map(x => x.key).filter(k => k.startsWith('row-')).length;
    assert.ok(midCount < wantCount, `mid-beat backward seek must trim undone rows (${midCount} < ${wantCount})`);
    h2.capturing = true;
    for (let t = multiBeatSec + 0.02; t <= head.to + 0.05; t += 0.02) {
        const at = Math.min(head.to, t);
        if (h2.needsCatchUp(rec2, at)) {
            let sr = {done: false};
            while (!sr.done) sr = h2.catchUpStep(rec2, at, 20, true);
        }
        rec2.show(at, true);
    }
    rec2.show(head.to, false);
    assert.deepStrictEqual(rows(h2), order, 're-play after a mid-beat seek: every row once, in order');

    // (d) Capture paused while the recording moves on (another view shown),
    // then resumed: the rows scrolled meanwhile are caught up, in order.
    const rec4 = makeRec();
    const h4 = new AgentHistory();
    h4.attach(rec4);
    const third = (head.to - head.from) / 3;
    for (let t = head.from; t <= head.to + 0.05; t += 0.05) {
        const at = Math.min(head.to, t);
        if (at > head.from + third && at < head.from + 2 * third) {
            h4.pause();
            rec4.show(at, true);
            continue;
        }
        while (!h4.advance(rec4, at, true)) { /* a catch-up continues */ }
    }
    assert.deepStrictEqual(rows(h4), order, 'pause and resume: the rows scrolled while paused are caught up, in order');
} else {
    for (const file of process.argv.slice(2)) {
        const page = fs.readFileSync(file, 'utf8');
        const head = JSON.parse(page.match(/data-th-head>([^<]+)</)[1]);
        const blocks = new Map();
        for (const [, index, data] of page.matchAll(/data-th-chunk="(\d+)">([^<]*)</g)) {
            blocks.set(Number(index), new Uint8Array(Buffer.from(data, 'base64')));
        }
        const Recording = thRecording(fzstd.decompress);
        const rec = new Recording([...blocks.keys()].sort((a, b) => a - b), s => blocks.get(s));
        const frame = rec.show(head.to, false);
        const layout = detectSplit(frame, rec.glyphs, null);
        console.log(`${path.basename(file)}: ${frame.cols}x${frame.rows} -> active=${layout.active} topHeader=${layout.topHeader} splitY=${layout.splitY} splitX=${layout.splitX}`);
        assert.strictEqual(layout.active, true, `${file} did not detect Agent mode at end of recording`);
    }
}

console.log('check_agent: PASS');
