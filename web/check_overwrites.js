'use strict';
const assert = require('node:assert/strict');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);
const bytes = new Uint8Array(require('fs').readFileSync(process.argv[2]));
const r = new Recording([0], () => bytes);
r.enter(0, 0);
// XOR mode is a pen change at ordinal zero. Every subsequent address
// still points to an individual movement or write.
assert.equal(r.rd.b[r.rd.i], 249);
const spin = '|/-\\';
const check = i => {
    // Each placement after the first follows one leftward move.
    r.to(0, 0, 2 * i + 2);
    assert.equal(r.glyphs[r.f.s[0][0][0]], spin[i % spin.length]);
};
for (let i = 0; i < 1536; i++) check(i);
for (let i = 1535; i >= 0; i--) check(i);
bytes[3] = 53;
assert.throws(() => new Recording([0], () => bytes).enter(0, 0), /chunk/);
