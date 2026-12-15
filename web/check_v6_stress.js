// Verifies web/reader.js and web/history.js against a multi-phase Format 6
// stress chunk (fixed footer, dynamic footer, fixed header, sidebars, dual
// side-by-side panes, dual stacked panes, reverse-scroll & continuation).
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);

const chunkBytes = new Uint8Array(fs.readFileSync(process.argv[2]));
const expected = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const rec = new Recording([0], () => chunkBytes);

function extractRectRow(view, rect, row) {
    const f = view.f, cols = f.cols, layers = f.s[f.active], glyphs = view.glyphs;
    let out = '';
    const maxC = Math.min(rect.right, cols - 1);
    for (let c = rect.left; c <= maxC; c++) {
        const i = row * cols + c;
        if (c > rect.left && ((layers[3][i - 1] >> 12) & 3) === 2 && layers[0][i - 1] !== 0) {
            continue;
        }
        const g = glyphs[layers[0][i]] || '';
        out += g || ' ';
    }
    return out.replace(/ +$/, '');
}

// 1. Forward beat-by-beat check + per-region history check
for (const item of expected) {
    rec.show(item.sec, false);
    assert.equal(rec.f.rows, item.rows);
    assert.equal(rec.f.cols, item.cols);
    const ownsMouse = Boolean(rec.f.extra.length >= 6 && (rec.f.extra[5] & 2));

    for (const rh of item.regions) {
        const h = require('./history.js')(rec);
        h.select(ownsMouse);
        const midR = Math.floor((rh.top + rh.bottom) / 2);
        const midC = Math.floor((rh.left + rh.right) / 2);
        if (!rh.evicted.length) {
            assert.equal(h.wheel(midR, midC, 1), false);
            continue;
        }
        assert.equal(h.wheel(midR, midC, rh.evicted.length + 50), true,
            `beat ${item.label} rect(${rh.top}..${rh.bottom},${rh.left}..${rh.right}) failed to scroll`);
        const v = h.view();
        const checkCount = Math.min(rh.bottom - rh.top + 1, rh.evicted.length);
        for (let k = 0; k < checkCount; k++) {
            const got = extractRectRow(v, rh, rh.top + k);
            assert.equal(got, rh.evicted[k],
                `beat ${item.label} hist_row[${k}] mismatch: got ${JSON.stringify(got)}, want ${JSON.stringify(rh.evicted[k])}`);
        }
        // Check chrome / sibling pane isolation outside rect
        for (let r = 0; r < rec.f.rows; r++) {
            for (let c = 0; c < rec.f.cols; c++) {
                const inside = r >= rh.top && r <= rh.bottom && c >= rh.left && c <= rh.right;
                if (inside && r < rh.top + checkCount) continue;
                const idx = r * rec.f.cols + c;
                const from = inside ? idx - checkCount * rec.f.cols : idx;
                assert.equal(
                    v.glyphs[v.f.s[v.f.active][0][idx]] || '',
                    rec.glyphs[rec.f.s[rec.f.active][0][from]] || '',
                    `isolation failure at (${r},${c}) on ${item.label}`
                );
            }
        }
    }
}

// 2. Reverse playback beat-by-beat
for (let i = expected.length - 1; i >= 0; i--) {
    const item = expected[i];
    rec.show(item.sec, false);
    assert.equal(rec.f.rows, item.rows);
    assert.equal(rec.f.cols, item.cols);
}
