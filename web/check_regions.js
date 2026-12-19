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
for (const n of [0,1,2,4,3]) {
    at(2,n);
    assert(!h.wheel(1,0,1));
    assert(!h.wheel(4,0,1));
    assert.equal(row(1),['BBBB','CCCC','CCCC','    ','    '][n]);
}
for(const [beat,n] of [[3,1],[4,0],[4,1],[5,1],[4,0]]) {
    at(beat,n);
    assert(!h.wheel(6,3,3));
    assert.equal(h.bar()?.count || 0,0);
}
for(const beat of [7,8,9,10,11,8]) {
    r.to(beat-1,1);
    h.select(true);
    for(const [y,x] of [[2,1],[2,2],[3,1],[4,1],[6,3]]) {
        assert(!h.wheel(y,x,1));
        assert(!h.wheel(y,x,-1));
    }
    assert.equal(row(3),'DZYD');
}
r.to(11,1);
h.select(false);
assert(h.wheel(6,3,1));
const held = Array.from({length: 7}, (_, y) => row(y));
for (const beat of [14, 13, 12, 14]) {
    r.to(beat - 1, 1);
    h.select(false);
    assert.deepEqual(Array.from({length: 7}, (_, y) => row(y)), held);
    assert.deepEqual(h.bar(), {count: 1, up: 1});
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
at(15,1);
assert.equal(h.view(3).f.rows,7);
