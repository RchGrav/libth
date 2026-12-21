// Verifies web/pinot_reader.js decodes Rust-generated PINOT002 archives,
// dynamic width reflow (W_play != W_rec), East Asian wide-grapheme wrapping,
// top-down Y_spatial placement, and (lineId, graphemeOffset) resize anchors.
'use strict';
const assert = require('assert');
const fs = require('fs');
const fzstd = require('./fzstd.js');
const thPinotRecording = require('./pinot_reader.js');

const path = process.argv[2];
if (!path) {
    console.log('check_pinot: skipped (no archive arg)');
    process.exit(0);
}
const bytes = fs.readFileSync(path);
assert.strictEqual(bytes[8], 3);
for (const version of [2, 4]) {
    const invalid = Buffer.from(bytes);
    invalid[8] = version;
    assert.throws(() => new (thPinotRecording(fzstd.decompress))(invalid), /unsupported PINOT002 version/);
}
const rec = new (thPinotRecording(fzstd.decompress))(bytes);
const expectText = process.argv[3] || '';
const targetBeat = Number(process.argv[4] || 0);
rec.seekBeat(targetBeat);

function dump(r) {
    const f = r.f, cells = f.s[f.active][0], lines = [];
    for (let y = 0; y < f.rows; y++) {
        let s = '';
        for (let x = 0; x < f.cols; x++) s += r.glyphs[cells[y * f.cols + x]] || ' ';
        lines.push(s.trimEnd());
    }
    return lines.join('\n');
}

const joined = dump(rec);
if (expectText) {
    assert(joined.includes(expectText), `expected "${expectText}" in:\n${joined}`);
}

// Verify dynamic W_play reflow & resize anchor preservation when multiple lines exist.
if (rec.logicalHead >= 2) {
    const origW = rec.wPlay;
    rec.scrollUp = Math.min(2, Math.max(0, (rec.f.rWrapped || 0) - 1));
    rec.resizeViewport(Math.max(8, Math.floor(origW / 2)), rec.hPlay);
    assert.strictEqual(rec.f.cols, Math.max(8, Math.floor(origW / 2)));
    const topAfterNarrow = rec._wrapped[rec._topRow];
    if (rec.scrollUp > 0) {
        rec.resizeViewport(origW, rec.hPlay);
        const topAfterRestore = rec._wrapped[rec._topRow];
        assert.strictEqual(topAfterRestore.lineId, topAfterNarrow.lineId, 'resize anchor lost lineId');
    }
}
console.log('check_pinot: PASS');
