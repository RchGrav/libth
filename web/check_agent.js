// Verifies web/agent.js perimeter probe and rolling scrollback against
// synthetic Claude Code, Codex, agy, and plain terminal frames, plus any
// exported HTML recording pages passed on the command line.
'use strict';
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const thAgent = require(path.join(__dirname, 'agent.js'));
const thRecording = require(path.join(__dirname, 'reader.js'));
const fzstd = require(path.join(__dirname, 'fzstd.js'));

const {detectSplit, AgentHistory} = thAgent();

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
