// Checks web/reader.js against the Rust reader. tests/rec5.rs runs it:
//     node web/check.js PAGE.html WANT
// WANT has a line for each moment: seconds, the number the Rust reader's
// screen makes, and 1 if a playing player shows the part of the beat the
// moment has reached (0: the whole beat, as paused). The moments are visited forward, backward and in
// a scattered order, with a part of a beat shown in between, so stepping
// backward from notes is checked as well as playing forward.
'use strict';
const fs = require('fs');
const path = require('path');
const thRecording = require(path.join(__dirname, 'reader.js'));
const fzstd = require(path.join(__dirname, 'fzstd.js'));

const page = fs.readFileSync(process.argv[2], 'utf8');
const blocks = new Map();
for (const [, index, data] of page.matchAll(/data-th-chunk="(\d+)">([^<]*)</g))
    blocks.set(Number(index), new Uint8Array(Buffer.from(data, 'base64')));
const Recording = thRecording(fzstd.decompress);
const recording = new Recording([...blocks.keys()].sort((a, b) => a - b), start => blocks.get(start));

function number(f) {
    let h = 0x811c9dc5;
    const add = w => { h = Math.imul(h ^ w, 0x01000193) >>> 0; };
    [f.rows, f.cols, f.active, f.row, f.col, f.flags].forEach(add);
    for (const layers of f.s) for (const layer of layers) layer.forEach(add);
    return h;
}

const want = fs.readFileSync(process.argv[3], 'utf8').trim().split('\n').map(line => line.split(' ').map(Number));
let seed = 7;
const random = () => (seed = Math.imul(seed, 1103515245) + 12345 >>> 0) / 2 ** 32;
const scattered = want.map(w => [random(), w]).sort((a, b) => a[0] - b[0]).map(pair => pair[1]);
let checked = 0;
for (const [name, order] of [['forward', want], ['backward', [...want].reverse()], ['scattered', scattered]]) {
    for (const [seconds, n, playing] of order) {
        // A part of some beat nearby first: the whole beat must still follow.
        if (random() < 0.3) recording.show(Math.max(0, seconds + (random() - 0.5) * 2), true);
        const got = number(recording.show(seconds, playing === 1));
        if (got !== n) {
            console.error(`${name}: at ${seconds} s the page reader shows ${got}, the Rust reader ${n}`);
            process.exit(1);
        }
        checked++;
    }
}
console.log(`${checked} screens match`);
