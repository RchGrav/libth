// Stored fixture bytes supplied by tests/pinot_timeline.rs.
'use strict';
const assert = require('assert');
const Reader = require('./pinot_reader.js')(require('./fzstd.js').decompress);
const [, , scenario, hex] = process.argv;
const bytes = Buffer.from(hex, 'hex');
const direct = new Reader(bytes);
if (scenario === 'wheel') {
    direct.seekBeat(0);
    direct.resizeViewport(7,5);
    const expected = direct.spFl & 2 ? ['EFGXY','DEFXY','CDEXY','ABCXY'] : ['EFGXY','DEFGX','CDEFG','ABCDE'];
    for (const [i, up] of [0,1,2,4].entries()) {
        direct.scrollUp = up;
        const f = direct.compose();
        assert.strictEqual(f.cols, 12);
        const rows = Array.from({length:5}, (_,y) => direct.glyphs[f.s[0][0][y*12]] || ' ');
        assert.strictEqual(rows.join(''), expected[i]);
    }
} else if (scenario === 'rotation') {
    for (const beat of [0, 1, 2, 3, 2, 1, 0, 3]) {
        direct.playRate = 1;
        direct.seekBeat(beat);
        const ids = direct.grid.data;
        for (let y = 0; y < 20; y++) for (let x = 0; x < 80; x++) {
            const value = x === 5 && y >= 20 - beat ? 93 : 1 + (x + (y + beat) % 20) % 90;
            assert.strictEqual(ids[(y * 80 + x)*6], value, 'rotation ' + [beat, y, x]);
        }
    }
    const seq = new Reader(bytes);
    for (const blk of seq.arch.blocks) {
        const base = blk.index * 240;
        for (let bit = 0; bit < 240; bit++) {
            const r = blk.map.get(bit);
            if (!r) continue;
            seq.applyRec(r, base + bit);
            seq.compose();
            direct.seekBeat(base + bit);
            assert.deepStrictEqual(seq.grid.data, direct.grid.data, 'seq rotation grid at ' + (base + bit));
            assert.deepStrictEqual(seq.f, direct.f, 'seq rotation frame at ' + (base + bit));
        }
    }
} else if (scenario === 'changing') {
    for (const [beat, col] of [[16, 9], [15, 5]]) {
        const sequential = new Reader(bytes);
        const records = sequential.arch.blocks[0].map;
        sequential.applyRec(records.get(1));
        if (beat === 16) sequential.applyRec(records.get(16));
        sequential.compose();
        direct.seekBeat(beat);
        assert.strictEqual(direct.f.col, col);
        assert.strictEqual(direct.mouseMode, beat === 16 ? 0 : records.get(1).mouseMode);
        assert.deepStrictEqual(direct.f, sequential.f);
    }
} else if (scenario === 'unicode') {
    for (const [beat, expected] of [[0, ''], [1, '界'], [2, '界AB'], [0, '']]) {
        direct.seekBeat(beat);
        assert.strictEqual(direct.tailBytes, Buffer.byteLength(expected));
        for (const width of [2, 20]) {
            direct.resizeViewport(width, 4);
            const cells = direct.f.s[0][0];
            assert.strictEqual(Array.from(cells, id => direct.glyphs[id]).join('').replace(/\s/g, ''), expected);
        }
    }
} else if (scenario === 'tail') {
    for (const [beat, expected] of [[0, 'HEL'], [1, 'HELLO'], [0, 'HEL']]) {
        direct.seekBeat(beat);
        assert.strictEqual(direct.tailBytes, expected.length);
        const cells = direct.f.s[0][0].slice(0, 5);
        assert.strictEqual(Array.from(cells, id => direct.glyphs[id]).join('').trim(), expected);
    }
} else if (scenario === 'reflow') {
    const active = r => {
        const out = [];
        for (let id = 0; id < r.logicalHead; id++) {
            const l = r.getLine(id);
            if (l && !l.truncated) out.push(l.text);
        }
        return out;
    };
    const div80 = '─'.repeat(80), div160 = '─'.repeat(160);
    const initial = [div80];
    for (let i = 0; i < 20; i++) initial.push(`  prefix line ${String(i).padStart(2, '0')} stays unchanged across resize`);
    initial.push('  word wrap paragraph part one that was split at column eighty');
    initial.push('  continuation words moved up when terminal widened');
    initial.push(div80);
    const widened = [div160];
    for (let i = 0; i < 20; i++) widened.push(`  prefix line ${String(i).padStart(2, '0')} stays unchanged across resize`);
    widened.push('  word wrap paragraph part one that was split at column eighty continuation words moved up when terminal widened');
    widened.push(div160);
    widened.push('  new trailing reply after widen');
    direct.seekBeat(1);
    assert.deepStrictEqual(active(direct), widened);
    direct.playRate = 1;
    direct.seekBeat(0);
    assert.deepStrictEqual(active(direct), initial);
    const live = Reader.createLive(24, 80);
    const b1 = direct.arch.blocks[0].map.get(1);
    const step = globalThis.thPinotStep || require('./pinot_step.js');
    const initRec = { kf: null, differential: { lh: initial.length, tb: 0, uo: 1, spW: 80, spH: 0, spFl: 0, diffKf: new Uint8Array(0) },
        flags: 128, cursor: { domain: 0, byteOffset: 0, flags: 1 }, glyphs: null, glyphAdds: [],
        ops: [{ op: 1, lines: initial.map(text => ({ text, spans: [], hardNl: true, version: 0, truncated: false, prevUndo: 0 })) }] };
    step.remember(live, initRec, 0, 0);
    live.applyRec(initRec, 0);
    live.liveBeat = 0;
    const b1Live = { ...b1, ops: b1.ops.map(o => o.op === 5 ? { op: 1, lines: [{ text: widened.at(-1), spans: [], hardNl: true, version: 0, truncated: false, prevUndo: 0 }] } : o) };
    step.remember(live, b1Live, 1, 0);
    live.applyRec(b1Live, 1);
    live.liveBeat = 1;
    assert.deepStrictEqual(active(live), widened);
    assert.strictEqual(live.localSeek(0), true);
    assert.deepStrictEqual(active(live.displaySource()), initial);
    const seq = new Reader(bytes);
    for (const blk of seq.arch.blocks) {
        const base = blk.index * 240;
        for (let bit = 0; bit < 240; bit++) {
            const r = blk.map.get(bit);
            if (!r) continue;
            seq.applyRec(r, base + bit);
            seq.compose();
            direct.seekBeat(base + bit);
            assert.deepStrictEqual(active(seq), active(direct), 'seq reflow lines at ' + (base + bit));
            assert.deepStrictEqual(seq.f, direct.f, 'seq reflow frame at ' + (base + bit));
        }
    }
} else if (scenario === 'multi_reflow') {
    const snap = r => {
        const out = [];
        for (let id = 0; id < r.logicalHead; id++) {
            const l = r.getLine(id);
            if (l && !l.truncated) out.push({ text: l.text, spans: l.spans || [] });
        }
        return out;
    };
    const b0 = new Reader(bytes); b0.seekBeat(0); const s0 = snap(b0);
    const b1 = new Reader(bytes); b1.seekBeat(1); const s1 = snap(b1);
    const b3 = new Reader(bytes); b3.seekBeat(3); const s3 = snap(b3);
    assert.strictEqual(s0[0].text, 'BACKMUX SHELL BANNER');
    assert.strictEqual(s0[0].spans.length, 1);
    assert.strictEqual(s1.length, s0.length); // 2 lines joined (-1) + 1 trailing reply (+1)
    assert.strictEqual(s3.length, s0.length + 2);
    // Joined paragraph at beat 1 must preserve all 4 distinct colored word spans with 0 span bytes in stream.
    const para1 = s1.find(l => l.text.includes('alpha bravo charlie'));
    assert(para1 && para1.spans.length === 4, 'expected 4 word spans on joined paragraph, got ' + JSON.stringify(para1));
    for (const [beat, want] of [[3, s3], [1, s1], [0, s0], [2, s1], [3, s3], [0, s0]]) {
        direct.seekBeat(beat);
        assert.deepStrictEqual(snap(direct), want, 'JS warm seek mismatch at beat ' + beat);
    }
} else if (scenario === 'subbeat_run') {
    const widths = [];
    for (let t = 0; t < 16; t++) {
        for (let f = 0; f < 4; f++) {
            direct.playRate = 1;
            direct.seekSubbeat(0, t, f / 4);
            const frame = direct.compose();
            let s = '';
            for (let c = 0; c < 40; c++) s += direct.glyphs[frame.s[0][0][c]] || '';
            if (s.startsWith('a') && widths.at(-1) !== s.length) widths.push(s.length);
        }
    }
    assert(widths.length >= 4, 'expected progressive widths, got ' + JSON.stringify(widths));
    assert.strictEqual(widths[0], 1);
    assert.strictEqual(widths.at(-1), 40);
} else {
    const sequential = new Reader(bytes);
    for (const beat of [1, 16]) sequential.applyRec(sequential.arch.blocks[0].map.get(beat));
    sequential.compose();
    direct.seekBeat(16);
    assert.strictEqual(direct.f.col, scenario === 'anchor' ? 9 : 5);
    assert.strictEqual(direct.mouseMode, scenario === 'anchor' ? 0 : 3);
    assert.strictEqual(direct.mouseMode, sequential.mouseMode);
    assert.deepStrictEqual(direct.f, sequential.f);
}
