// Verifies web/reader.js and web/history.js against a multi-phase Format 6
// stress chunk (fixed footer, dynamic footer, fixed header, sidebars, dual
// side-by-side panes, dual stacked panes, reverse-scroll & continuation).
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);

const chunkBytes = new Uint8Array(fs.readFileSync(process.argv[2]));
const {starts,sizes,frames:expected} = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
let offset=0;
const chunks=sizes.map(n=>chunkBytes.subarray(offset,offset+=n));
assert.equal(offset,chunkBytes.length);
const rec = new Recording(starts, start=>chunks[starts.indexOf(start)]);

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

function checkFrame(item) {
    rec.show(item.sec, false);
    assert.equal(rec.f.rows, item.rows);
    assert.equal(rec.f.cols, item.cols);
    const full={left:0, right:item.cols-1};
    for(let y=0; y<item.rows; y++)
        assert.equal(extractRectRow(rec,full,y),item.lines[y],item.label+' row '+y);
}

// At each wheel target, compare the entire composed viewport, including the
// prompt, against the known output and the rows displaced by the terminal.
for (const item of expected) {
    checkFrame(item);
    const ownsMouse = Boolean(rec.f.extra.length >= 6 && (rec.f.extra[5] & 2));
    for (const rh of item.targets) {
        const h = require('./history.js')(rec);
        h.select(ownsMouse);
        assert.equal(h.terminal(),item.terminal,item.label);
        const midR = Math.floor((rh.top + rh.bottom) / 2);
        const midC = Math.floor((rh.left + rh.right) / 2);
        const count=rh.evicted.length;
        let up=0;
        for(const delta of [1,-1,count+50]) {
            const next=Math.max(0,Math.min(count,up+delta));
            assert.equal(h.wheel(midR,midC,delta),next!==up,item.label);
            up=next;
            assert.deepEqual(h.bar(),item.terminal?{count,up}:null,item.label);
            const v=h.view();
            if(!item.terminal) assert.equal(v,rec);
            const lines=rh.evicted.slice(count-up).concat(item.lines);
            for(let r=0;r<item.rows;r++)
                assert.equal(extractRectRow(v,{left:0,right:item.cols-1},r),lines[r],
                    item.label+' row '+r+' at '+up+'/'+count);
        }
    }
}

for (let i=expected.length-1; i>=0; i--) checkFrame(expected[i]);
