// Verifies web/pinot_reader.js decodes Rust-generated PINOT001 archives (incl. Zstd, PNSB, PNIX).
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
const rec = new (thPinotRecording(fzstd.decompress))(bytes);
const expectText = process.argv[3] || '';
const targetBeat = Number(process.argv[4] || 0);
rec.seekBeat(targetBeat);
const f = rec.f;
const cells = f.s[f.active][0];
const lines = [];
for (let r = 0; r < f.rows; r++) {
    let line = '';
    for (let c = 0; c < f.cols; c++) line += rec.glyphs[cells[r * f.cols + c]] || ' ';
    lines.push(line.trimEnd());
}
const joined = lines.join('\n');
if (expectText) {
    assert(joined.includes(expectText), `expected "${expectText}" in:\n${joined}`);
}
console.log('check_pinot: PASS');
