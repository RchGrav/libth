// Read the same primary terminal redraw as tests/rec6_scrollback.rs.
'use strict';
const assert = require('node:assert/strict');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);
const r = new Recording([0], () => new Uint8Array(require('fs').readFileSync(process.argv[2])));
const h = require('./history.js')(r);
r.enter(0, 0);
for (const beat of [1, 2, 4, 2, 1]) {
    r.to(beat, 1);
    h.select(false);
    assert.deepEqual(h.bar(), {count: beat === 4 ? 5 : 4, up: 0});
}
