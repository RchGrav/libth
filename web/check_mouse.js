// Standalone conformance checks for the mouse codec (`web/mouse.js`, `web/mouse_link.js`).
'use strict';

const assert = require('assert');
const path = require('path');
const thMouse = require(path.join(__dirname, 'mouse.js'));

const hex = bytes => Buffer.from(bytes).toString('hex').toUpperCase().replace(/(..)/g, '$1 ').trim();
const unhex = s => new Uint8Array(s.trim().split(/\s+/).map(b => parseInt(b, 16)));
class Rd {
    constructor(buf, i, end) { this.b = buf; this.i = i; this.end = end; }
    byte() { if (this.i >= this.end) throw new Error('eof'); return this.b[this.i++]; }
    var() {
        let v = 0, shift = 0;
        while (true) {
            const x = this.byte();
            v |= (x & 0x7f) << shift;
            if ((x & 0x80) === 0) return v >>> 0;
            shift += 7;
        }
    }
    take(n) { if (this.i + n > this.end) throw new Error('eof'); const out = this.b.subarray(this.i, this.i + n); this.i += n; return out; }
}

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
    const tx = thMouse.createLink(), rx = thMouse.createLink();
    tx.push('press', 10, 18, 'left');
    tx.push('drag', 11, 18, 'left');
    const b1 = tx.encodePacket ? tx.flushPacket() : tx.flushBatch();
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

runSelfChecks();
console.log('check_mouse: self-checks OK');
