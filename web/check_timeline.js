// Stored fixture bytes supplied by tests/pinot_timeline.rs.
'use strict';
const assert = require('assert');
const Reader = require('./pinot_reader.js')(require('./fzstd.js').decompress);
const [, , scenario, hex] = process.argv;
const bytes = Buffer.from(hex, 'hex');
const direct = new Reader(bytes);
if (scenario === 'changing') {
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
