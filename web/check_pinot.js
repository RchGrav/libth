// Verifies web/pinot_reader.js decodes Rust-generated PINOT002 archives,
// dynamic width reflow (W_play != W_rec), East Asian wide-grapheme wrapping,
// top-down Y_spatial placement, and (lineId, graphemeOffset) resize anchors.
'use strict';
const assert = require('assert');
const fs = require('fs');
const fzstd = require('./fzstd.js');
const thPinotRecording = require('./pinot_reader.js');

// §13.3 240-byte Stored archive check: bold span on "HELLO" + hidden Logical cursor on "TAIL".
function checkSpec133() {
    const out = new Uint8Array(240);
    const dv = new DataView(out.buffer);
    const putStr = (off, s) => { for (let i = 0; i < s.length; i++) out[off + i] = s.charCodeAt(i); };
    // Header (22 B)
    putStr(0, 'PINOT002');
    out[8] = 2; out[9] = 0;
    dv.setUint16(10, 4, true); dv.setUint16(12, 20, true);
    dv.setBigUint64(14, 1n, true);
    // Block 0 wrapper (9 B @ 22) + PNK2 (100 B @ 31)
    out[22] = 0; dv.setUint32(23, 100, true); dv.setUint32(27, 100, true);
    putStr(31, 'PNK2');
    dv.setUint32(35, 0, true); dv.setBigUint64(39, 0n, true);
    dv.setUint16(47, 20, true); dv.setUint16(49, 0, true);
    const recBytes = [0x01, 0x02, 0x04, 0x01, 0x04, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x12, 0x00, 0x04];
    out.set(recBytes, 51);
    out.set([0x00, 0x14, 0x00], 68); // narrow dir: offset 20
    out[71] = 0x01; // active bitmap bit 0
    out[101] = 0x01; // keyframe bitmap bit 0
    // PNLG (40 B @ 131)
    const pnlg = [0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x10, 0x17, 0x48, 0x45, 0x4c, 0x4c, 0x4f, 0x01, 0x00, 0x05, 0x10, 0x01, 0x10, 0x54, 0x41, 0x49, 0x4c];
    putStr(131, 'PNLG');
    out[135] = 0; dv.setUint32(136, pnlg.length, true); dv.setUint32(140, pnlg.length, true);
    out.set(pnlg, 144);
    // PNUN (13 B @ 171)
    putStr(171, 'PNUN');
    out[175] = 0; dv.setUint32(176, 0, true); dv.setUint32(180, 0, true);
    // PNIX (28 B @ 184)
    putStr(184, 'PNIX');
    dv.setUint32(188, 1, true);
    dv.setUint32(192, 0, true); dv.setBigUint64(196, 22n, true); dv.setBigUint64(204, 22n, true);
    // Trailer (28 B @ 212)
    dv.setBigUint64(212, 131n, true); dv.setBigUint64(220, 171n, true); dv.setBigUint64(228, 184n, true);
    putStr(236, 'PNIX');

    const r = new (thPinotRecording(fzstd.decompress))(out);
    r.seekBeat(0);
    const f = r.f;
    const attrs = f.s[f.active][3];
    for (let c = 0; c < 5; c++) assert.strictEqual(attrs[c], 1, `expected bold attr at col ${c}`);
    assert.strictEqual(attrs[5], 0, 'expected unstyled col 5');
    assert.strictEqual(f.flags, 0, 'hidden cursor flags===0 must be preserved');
    assert.deepStrictEqual(f.cursor, [1, 4, 0], 'logical cursor must project to row 1 col 4 with flags 0');
    // Verify wrap-projected logical cursor and wrap cache reuse on narrow viewport.
    r.resizeViewport(3, 4);
    assert.deepStrictEqual(r.f.cursor, [3, 1, 0], 'wrapped logical cursor must project to row 3 col 1');
    const cached0 = r.wrapCache.get(0);
    r.compose();
    assert.strictEqual(r.wrapCache.get(0), cached0, 'wrapCache must reuse wrapped rows for unchanged (lineId, version, wPlay, clamp)');

    // Verify clipped-prefix wrapped-tail logical cursor: visible rows are "I" and "L" from "TAIL".
    const out2 = out.slice();
    out2[66] = 1; // visible cursor
    out2[67] = 2; // byte_offset = 2 ('I' in "TAIL")
    const r2 = new (thPinotRecording(fzstd.decompress))(out2);
    r2.seekBeat(0);
    r2.resizeViewport(1, 2);
    assert.deepStrictEqual(r2.f.cursor, [0, 0, 1], 'clipped wrapped-tail logical cursor at byte_offset 2 must land on row 0 ("I")');
}

checkSpec133();

const path = process.argv[2];
if (!path) {
    console.log('check_pinot: PASS (spec 13.3)');
    process.exit(0);
}
const bytes = fs.readFileSync(path);
assert.strictEqual(bytes[8], 4);
for (const version of [1, 5]) {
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
