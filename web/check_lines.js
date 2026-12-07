// Checks web/lines.js against the archive reader's layout. tests/page_lines.rs
// runs it:
//     node web/check_lines.js PAGE.html WANT
// WANT has a line for each moment and terminal size: seconds, columns,
// rows, 1 if the page shows lines then (0 if a screen), 1 if the page is
// playing (0 if paused), and the number the archive reader's layout makes.
// The moments are visited forward, backward and in a scattered order, so a
// line rebuilt from its first edit is checked as well as one played
// forward.
'use strict';
const fs = require('fs');
const path = require('path');
const thLines = require(path.join(__dirname, 'lines.js'));
const fzstd = require(path.join(__dirname, 'fzstd.js'));

const page = fs.readFileSync(process.argv[2], 'utf8');
const [, kind, data] = /data-th-lines="(\w+)">([^<]*)</.exec(page);
const raw = new Uint8Array(Buffer.from(data, 'base64'));
const lines = new (thLines())(kind === 'zstd' ? fzstd.decompress(raw) : raw);
const utf8 = new TextEncoder();

function number(f) {
    let h = 0x811c9dc5;
    const add = w => { h = Math.imul(h ^ w, 0x01000193) >>> 0; };
    const shown = f.flags & 1;
    [f.rows, f.cols, shown, shown ? f.row : 0, shown ? f.col : 0].forEach(add);
    const layers = f.s[0];
    for (let i = 0; i < f.rows * f.cols; i++) {
        utf8.encode(lines.glyphs[layers[0][i]]).forEach(add);
        [0xffffffff, layers[1][i], layers[2][i], layers[3][i], layers[4][i]].forEach(add);
    }
    return h;
}

const want = fs.readFileSync(process.argv[3], 'utf8').trim().split('\n').map(line => line.split(' ').map(Number));
let seed = 11;
const random = () => (seed = Math.imul(seed, 1103515245) + 12345 >>> 0) / 2 ** 32;
const scattered = want.map(w => [random(), w]).sort((a, b) => a[0] - b[0]).map(pair => pair[1]);
let checked = 0;
for (const [name, order] of [['forward', want], ['backward', [...want].reverse()], ['scattered', scattered]]) {
    for (const [seconds, cols, rows, has, playing, n] of order) {
        const place = lines.place(seconds, [0]);
        if (Number(place.lines) !== has) {
            console.error(`${name}: at ${seconds} s the page shows ${has ? 'a screen' : 'lines'}, the archive holds ${has ? 'lines' : 'a screen'}`);
            process.exit(1);
        }
        if (!has) continue;
        if (lines.cols !== cols || lines.height !== rows) lines.resize(cols, rows);
        const got = number(playing ? lines.show(place.at, true) : lines.show(seconds, false));
        if (got !== n) {
            console.error(`${name}: at ${seconds} s, ${cols}x${rows}${playing ? ', playing' : ''}, the page lays out ${got}, the archive reader ${n}`);
            process.exit(1);
        }
        checked++;
    }
}
console.log(`the page's lines match the archive reader at ${checked} moments`);
