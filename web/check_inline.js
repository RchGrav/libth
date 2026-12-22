// Rust-generated primary-screen recording, including a full-width Unicode rule.
'use strict';
const assert = require('assert');
const Reader = require('./pinot_reader.js')(require('./fzstd.js').decompress);
const player = new Reader(new Uint8Array(require('fs').readFileSync(0)));
player.seekBeat(3);
for (const [w, h] of [[5, 1], [30, 40]]) {
    const f = player.resizeViewport(w, h);
    assert.deepStrictEqual([f.cols, f.rows], [12, 14]);
}
player.seekBeat(1);
assert.strictEqual(player.resizeViewport(24, 1).rows, 1);
for (const beat of [4, 2, 1, 0, 1]) {
    player.seekBeat(beat);
    for (const [cols, rows] of [[5, 7], [24, 2], [12, 14]]) {
        const f = player.resizeViewport(cols, rows);
        assert.strictEqual(f.cols, 12);
        assert.strictEqual(f.rows, rows);
        assert.strictEqual(f.visibleSpatial, beat >= 2 ? 1 : 2);
        if (beat !== 1) continue;
        const row = r => Array.from(f.s[0][0].slice(r * 12, r * 12 + 12),
            id => player.glyphs[id] || ' ').join('');
        assert.strictEqual(row(f.ySpatial), '─'.repeat(12));
        assert.strictEqual(row(f.ySpatial + 1), 'input      Z');
        if (rows > 2) assert.strictEqual(row(1).trim(), 'second');
    }
}
