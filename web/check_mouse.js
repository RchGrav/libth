// Standalone & cross-runtime conformance checks for Format 6 mouse layer (`web/mouse.js`,
// `web/chunk.js`, `web/reader.js`, `web/stream.js`).
//   1. `node web/check_mouse.js` runs codec reference vectors, bounds, live link & spline checks.
//   2. `node web/check_mouse.js PAGE.html WANT_JSON` checks `recording.mouseAt(sec)` against Rust.
'use strict';

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const thMouse = require(path.join(__dirname, 'mouse.js'));
const thChunk = require(path.join(__dirname, 'chunk.js'));
const thRecording = require(path.join(__dirname, 'reader.js'));
const thStream = require(path.join(__dirname, 'stream.js'));
const fzstd = require(path.join(__dirname, 'fzstd.js'));

const hex = bytes => Buffer.from(bytes).toString('hex').toUpperCase().replace(/(..)/g, '$1 ').trim();
const unhex = s => new Uint8Array(s.trim().split(/\s+/).map(b => parseInt(b, 16)));
const {Rd} = thChunk(fzstd.decompress, 6, 1 << 22);

function runSelfChecks() {
    // 1. All 6 exact reference vectors from the protocol specification
    const vectors = [
        {
            prior: thMouse.blankState(),
            steps: [{ctrl: 0x00, x: 10, y: 18}, {ctrl: 0x08, x: 11, y: 18}, {ctrl: 0x04, x: 11, y: 18}],
            hex: '03 00 08 04 2F F0 00 0A 00 12 00',
        },
        {
            prior: {valid: true, held: 0, mods: 0, x: 10, y: 18},
            steps: [{ctrl: 0x00, x: 10, y: 18}, {ctrl: 0x08, x: 11, y: 18}, {ctrl: 0x04, x: 11, y: 18}],
            hex: '03 00 08 04 20 00 00',
        },
        {
            prior: {valid: true, held: 0, mods: 0, x: 10, y: 10},
            steps: [{ctrl: 0x0b, x: 11, y: 40}, {ctrl: 0x0b, x: 300, y: 39}],
            hex: '02 0B 0B F2 1F 28 00 2C 01',
        },
        {
            prior: {valid: true, held: 0, mods: 0, x: 20, y: 20},
            steps: [{ctrl: 0x0b, x: 13, y: 27}],
            hex: '01 0B ED',
        },
        {
            prior: {valid: true, held: 0, mods: 0, x: 20, y: 20},
            steps: [{ctrl: 0x0b, x: 12, y: 28}],
            hex: '01 0B FF 0C 00 1C 00',
        },
        {
            prior: {valid: true, held: 0, mods: 0, x: 9, y: 6},
            steps: [{ctrl: 0x90, x: 9, y: 6}, {ctrl: 0x90, x: 9, y: 6}],
            hex: '02 90 90 00 00',
        },
        // Odd N = 3 cross-X/Y-boundary escape vector
        {
            prior: {valid: true, held: 0, mods: 0, x: 10, y: 10},
            steps: [{ctrl: 0x0b, x: 11, y: 12}, {ctrl: 0x0b, x: 200, y: 13}, {ctrl: 0x0b, x: 201, y: 14}],
            hex: '03 0B 0B 0B F2 42 22 C8 00',
        },
    ];

    for (const v of vectors) {
        const encState = thMouse.cloneState(v.prior);
        const got = thMouse.encodeBeat(encState, v.steps);
        assert.strictEqual(hex(got), v.hex);

        const decState = thMouse.cloneState(v.prior);
        const rd = new Rd(got, 0, got.length);
        const decoded = thMouse.decodeBeat(rd, decState);
        assert.strictEqual(rd.i, got.length);
        assert.deepStrictEqual(decoded, v.steps);
        assert.deepStrictEqual(decState, encState);

        const skipRd = new Rd(got, 0, got.length);
        thMouse.skipBeat(skipRd);
        assert.strictEqual(skipRd.i, got.length);
        assert.strictEqual(thMouse.peekBeatLen(got), got.length);
    }

    // 2. All 256 control byte patterns (14 * 8 = 112 valid, 18 * 8 = 144 invalid)
    const validLow = new Set([0, 1, 2, 4, 5, 6, 8, 9, 10, 11, 16, 17, 18, 19]);
    for (let c = 0; c < 256; c++) {
        assert.strictEqual(thMouse.isValidCtrl(c), validLow.has(c & 0x1f), `ctrl ${c}`);
    }

    // 3. Varint 127 -> 128 transition
    for (const count of [127, 128]) {
        const st = {valid: true, held: 0, mods: 0, x: 5, y: 5};
        const steps = Array.from({length: count}, (_, i) => ({ctrl: 0x0b, x: 5 + (i & 1), y: 5}));
        const enc = thMouse.encodeBeat(thMouse.cloneState(st), steps);
        assert.strictEqual(enc.length, (count >= 128 ? 2 : 1) + 2 * count);
        const decSt = thMouse.cloneState(st);
        assert.deepStrictEqual(thMouse.decodeBeat(new Rd(enc, 0, enc.length), decSt), steps);
    }

    // 4. Malformed payload rejections
    const badPayloads = [
        [thMouse.blankState(), unhex('00')], // N = 0
        [{valid: true, held: 0, mods: 0, x: 5, y: 5}, unhex('01 03 00')], // invalid ctrl 0x03
        [{valid: true, held: 0, mods: 0, x: 5, y: 5}, unhex('01 07 00')], // invalid ctrl 0x07
        [{valid: true, held: 0, mods: 0, x: 5, y: 5}, unhex('01 1C 00')], // invalid wheel+motion
        [thMouse.blankState(), unhex('01 0B 00')], // missing (0xF, 0xF) after reset
        [{valid: true, held: 0, mods: 0, x: 0, y: 0}, unhex('01 0B 01')], // x = -1 underflow
        [{valid: true, held: 0, mods: 0, x: 65535, y: 0}, unhex('01 0B 02')], // x = 65536 overflow
        [thMouse.blankState(), unhex('01 0B FF 0A 00 12')], // truncated escape
    ];
    for (const [initSt, bytes] of badPayloads) {
        assert.throws(() => thMouse.decodeBeat(new Rd(bytes, 0, bytes.length), thMouse.cloneState(initSt)));
    }

    // 5. Acquisition filter: chorded buttons, post-press 0-delta dedup, stationary mod change, wheel
    const acq = thMouse.createAcquirer();
    assert.deepStrictEqual(acq.accept(0x00, 10, 10), {ctrl: 0x00, x: 10, y: 10}); // Left press
    assert.strictEqual(acq.accept(0x08, 10, 10), null); // redundant drag at same cell
    assert.deepStrictEqual(acq.accept(0x28, 10, 10), {ctrl: 0x28, x: 10, y: 10}); // Shift transition!
    assert.deepStrictEqual(acq.accept(0x02, 10, 10), {ctrl: 0x02, x: 10, y: 10}); // Right press while L held
    assert.deepStrictEqual(acq.accept(0x0a, 11, 10), {ctrl: 0x08, x: 11, y: 10}); // canonicalized to L drag (0x08)
    assert.deepStrictEqual(acq.accept(0x04, 11, 10), {ctrl: 0x04, x: 11, y: 10}); // Left release -> R still held
    assert.deepStrictEqual(acq.accept(0x08, 12, 10), {ctrl: 0x0a, x: 12, y: 10}); // canonicalized to R drag (0x0a)
    assert.deepStrictEqual(acq.accept(0x10, 12, 10), {ctrl: 0x10, x: 12, y: 10}); // wheel tick leaves R held
    assert.strictEqual(acq.getState().held, 4);

    // 6. Live fragmented stream reassembly & reconnect reset
    const tx = thStream.createMouseLink(), rx = thMouse.createLink();
    tx.push('press', 10, 18, 'left');
    tx.push('drag', 11, 18, 'left');
    const b1 = tx.flushBatch();
    tx.push('move', 12, 19, 'left');
    const b2 = tx.flushBatch();
    const combined = new Uint8Array(b1.length + b2.length);
    combined.set(b1, 0);
    combined.set(b2, b1.length);
    const reassembled = [];
    for (let i = 0; i < combined.length; i++) {
        reassembled.push(...rx.decodeStream(combined.subarray(i, i + 1)));
    }
    assert.strictEqual(reassembled.length, 3);
    assert.deepStrictEqual(reassembled[2], {ctrl: 0x08, x: 12, y: 19}); // L still held because no release yet!

    // Relaunches can start at a nonintegral number of seconds. The exact
    // end of a full beat must not add another beat to the click pulse.
    const rapid=thMouse.fromBeats(thMouse.blankState(), [
        [0,[{ctrl:0,x:5,y:3},{ctrl:4,x:5,y:3}]],
        [1,[{ctrl:0,x:11,y:6},{ctrl:4,x:11,y:6}]],
        [2,[{ctrl:11,x:19,y:8}]],
    ]);
    for (const ns of [0,188052227,817092347]) {
        const sec=ns/1e9;
        const at=(t,end=.1875)=>rapid.atTime(sec+t,ns,sec+end);
        assert(!at(.062499999).valid);
        assert.strictEqual(at(.0625).sinceDiscreteSec,0);
        assert.strictEqual(at(.125).sinceDiscreteSec,0);
        assert.strictEqual(at(.1875).sinceDiscreteSec,.0625);
        assert.strictEqual(at(.15,.15).x,19.5);
        assert.strictEqual(at(.125).x,11.5);
    }

    // 7. Spline L-turn zero overshoot & >125ms stationary hold
    const slice = thMouse.fromBeats(
        {valid: true, held: 0, mods: 0, x: 10, y: 5},
        [
            [1, [{ctrl: 0x0b, x: 10, y: 8}]],
            [2, [{ctrl: 0x0b, x: 11, y: 8}]],
            [6, [{ctrl: 0x0b, x: 20, y: 8}]], // 4 beats = 250ms > 125ms idle gap!
        ]
    );
    for (let k = 0; k <= 200; k++) {
        const s = slice.at((k / 200) * 0.20);
        assert(s.y <= 8.5 + 1e-12, `overshoot into row 9: y=${s.y}`);
        assert(s.row <= 8, `snapped into row 9: row=${s.row}`);
    }
    // Between beat 2 (0.125s) and beat 6 (0.375s), cursor must hold stationary at (11.5, 8.5)!
    const midIdle = slice.at(0.25);
    assert.strictEqual(midIdle.x, 11.5);
    assert.strictEqual(midIdle.y, 8.5);
}

function runParityAgainstHtml(htmlPath, wantPath) {
    const page = fs.readFileSync(htmlPath, 'utf8');
    const blocks = new Map();
    for (const [, index, data] of page.matchAll(/data-th-chunk="(\d+)">([^<]*)</g)) {
        blocks.set(Number(index), new Uint8Array(Buffer.from(data, 'base64')));
    }
    const Recording = thRecording(fzstd.decompress);
    const rec = new Recording([...blocks.keys()].sort((a, b) => a - b), start => blocks.get(start));
    const want = JSON.parse(fs.readFileSync(wantPath, 'utf8'));
    rec.show(want[0].sec,true);
    const action = rec.mouseSlice.at(0);
    assert.strictEqual(action.lastCtrl,16);
    assert.strictEqual(action.sinceDiscreteSec,0);
    const seam = rec.mouseSlice.at(.5/16);
    assert(Math.abs(seam.x - 127/6) < 1e-10);
    assert(Math.abs(seam.y - 307/24) < 1e-10);
    assert.strictEqual(seam.held,1);

    const orders = [
        ['forward', want],
        ['reverse', [...want].reverse()],
        ['scattered', [...want].sort((a, b) => Math.sin(a.sec * 997) - Math.sin(b.sec * 997))],
    ];
    for (const [label, list] of orders) {
        for (const w of list) {
            rec.show(w.sec, true);
            const got = rec.mouseAt(w.sec);
            assert.strictEqual(got.valid, w.valid, `${label} valid @ ${w.sec}`);
            assert.strictEqual(got.held, w.held, `${label} held @ ${w.sec}`);
            assert.strictEqual(got.mods, w.mods, `${label} mods @ ${w.sec}`);
            assert.strictEqual(got.lastCtrl, w.last_ctrl, `${label} ctrl @ ${w.sec}`);
            if (w.valid) {
                assert(Math.abs(got.x - w.x) < 1e-9, `${label} x @ ${w.sec}: ${got.x} vs ${w.x}`);
                assert(Math.abs(got.y - w.y) < 1e-9, `${label} y @ ${w.sec}: ${got.y} vs ${w.y}`);
                assert.strictEqual(got.col, w.col, `${label} col @ ${w.sec}`);
                assert.strictEqual(got.row, w.row, `${label} row @ ${w.sec}`);
            }
        }
    }
}

runSelfChecks();
if (process.argv.length >= 4) {
    runParityAgainstHtml(process.argv[2], process.argv[3]);
    console.log('check_mouse: self-checks + Rust/JS parity OK');
} else {
    console.log('check_mouse: self-checks OK');
}
