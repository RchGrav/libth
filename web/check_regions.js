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
at(12, 1);
assert(h.wheel(6, 3, 1));
const held = Array.from({length: 7}, (_, y) => row(y));
for (const beat of [14, 13, 12, 14]) {
    r.to(beat - 1, 1);
    h.select(false);
    assert.deepEqual(Array.from({length: 7}, (_, y) => row(y)), held);
    assert.deepEqual(h.bar(), beat === 14 ? {count: 3, up: 2} : {count: 2, up: 1});
}
assert(h.wheel(6, 3, -2));
assert.equal(row(0), 'XXXX');
r.to(12, 0.75);
h.select(false);
const prefix = row(0);
assert.match(prefix, /^X+A+$/);
assert(h.wheel(6, 3, 1));
r.to(13, 1);
h.select(false);
assert.equal(row(1), prefix);

// A three-row window over seven primary rows follows the bottom. Wheel
// through the upper grid rows before entering recorded scrollback.
const windowed = () => {
    const v = h.view(3);
    assert.equal(v.f.rows, 3);
    return [0,4,8].map(i=>v.glyphs[v.f.s[0][0][i]] || ' ').join('');
};
at(18,1);
assert.equal(windowed(), 'FG ');
assert(h.wheel(1,0,2));
assert.equal(windowed(), 'DEF');
at(19,1);
assert.equal(windowed(), 'DEF');
assert(h.wheel(1,0,3));
assert.equal(windowed(), 'ABC');
assert(!h.wheel(1,0,1));
assert(h.wheel(1,0,-3));
assert.equal(windowed(), 'DEF');
assert(h.wheel(1,0,-3));
assert.equal(windowed(), 'G  ');
assert.equal(h.view().f.rows,7);
h.select(true);
assert.equal(h.view(3).f.rows,7);
at(17,1);
assert.equal(h.view(3).f.rows,7);
