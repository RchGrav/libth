// Verifies web/stream.js: CRC32C, T6 packet framing, live Format 6 stream decoding,
// and upstream ClientHello + keyboard/mouse/paste/resize backchannel encoding.
'use strict';
const assert = require('assert');
const fs = require('fs');
const fzstd = require('./fzstd.js');
const thStream = require('./stream.js');

// 1. Standard Castagnoli CRC-32C vector ("123456789" -> 0xe3069283)
assert.strictEqual(thStream.crc32c(Buffer.from('123456789')), 0xe3069283);

// 2. If invoked with `<server_stream.bin> <expected_rows.json> <client_backchannel.bin>`,
//    verify 100% Rust <-> JS binary wire parity!
if (process.argv[2]) {
    const serverBytes = fs.readFileSync(process.argv[2]);
    const expected = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
    const outBackchannel = process.argv[4];

    const client = thStream.createClient(fzstd.decompress);
    // Feed in fragmented chunks to verify streaming reassembly across packet boundaries
    for (let i = 0; i < serverBytes.length; i += 17) {
        client.feed(serverBytes.subarray(i, Math.min(serverBytes.length, i + 17)));
    }
    assert(client.getHello(), 'missing ServerHello');
    assert.strictEqual(client.mouseReporting(), expected.mouseReporting);

    const f = client.source.f;
    assert.strictEqual(f.rows, expected.rows);
    assert.strictEqual(f.cols, expected.cols);
    const s = f.s[f.active];
    const actualLines = [];
    for (let r = 0; r < f.rows; r++) {
        let line = '';
        for (let c = 0; c < f.cols; c++) {
            const g = client.source.glyphs[s[0][r * f.cols + c]];
            line += g || ' ';
        }
        actualLines.push(line.replace(/\s+$/, ''));
    }
    assert.deepStrictEqual(actualLines, expected.lines);

    if (outBackchannel) {
        const packets = [
            thStream.encodeClientHello({wantBootstrap: true, readonly: false, rows: 24, cols: 80}),
            thStream.encodeKeyInput('a', {ctrl: true}),
            thStream.encodeKeyInput('ArrowUp', {shift: true}),
            thStream.encodeMouseInput('press', 12, 5, 'left', {alt: false}),
            thStream.encodeMouseInput('wheelUp', 12, 5, 0, {}),
            thStream.encodePasteInput('hello stream'),
            thStream.encodeResizeInput(30, 100),
        ];
        fs.writeFileSync(outBackchannel, Buffer.concat(packets.map((p) => Buffer.from(p))));
    }
}

console.log('check_stream: PASS');
