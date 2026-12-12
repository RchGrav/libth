// tests/rec6_regions.rs supplies the same chunk to both players.
'use strict';
const assert = require('node:assert/strict');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);
const r = new Recording([0], () => new Uint8Array(require('fs').readFileSync(process.argv[2])));
const h = require('./history.js')(r);
r.enter(0, 0);
function at(beat, n) {
    r.to(beat - 1, 0, n);
    h.select(Boolean(r.f.extra[5] & 2));
}
function row(y) {
    const v = h.view();
    return Array.from(v.f.s[0][0].slice(y * 4, y * 4 + 4), g => v.glyphs[g] || ' ').join('');
}
at(2, 0);
assert(!h.wheel(1, 0, 1));
at(2, 1);
assert(h.wheel(1, 0, 1));
assert(!h.wheel(4, 0, 1));
at(2, 2);
assert(h.wheel(4, 0, 1));
at(2, 4);
assert.deepEqual([1, 2, 4, 5].map(row), ['BBBB', 'CCCC', 'EEEE', 'FFFF']);
assert(!h.wheel(3, 1, 1));
at(2, 3);
assert(!h.wheel(4, 0, 1));
at(3, 1);
assert.deepEqual(h.bar(), {count: 4, up: 0});
assert(h.wheel(6, 3, 3));
assert.equal(row(3), 'AAAA');
at(4, 0);
assert.deepEqual(h.bar(), {count: 4, up: 3});
at(4, 1);
assert.deepEqual(h.bar(), {count: 2, up: 1});
at(5, 1);
assert.deepEqual(h.bar(), {count: 0, up: 0});
at(4, 0);
assert.deepEqual(h.bar(), {count: 4, up: 3});
at(7, 1);
assert(h.wheel(2, 1, 1));
assert(!h.wheel(2, 2, 1));
at(7, 2);
assert(h.wheel(2, 2, 1));
at(8, 1);
assert(h.wheel(3, 1, 1));
assert.equal(row(3).slice(1, 3), 'DD');
at(9, 1);
assert.equal(row(4).slice(1, 3), 'DD');
at(10, 1);
assert(!h.wheel(4, 1, -1));
at(11, 1);
assert(h.wheel(4, 1, -1));
at(8, 1);
assert(h.wheel(3, 1, -1));
