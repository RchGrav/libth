// Compare real embedded screen beats against the native player's view.
const fs = require('fs');
const assert = require('assert');
const Recording = require('./reader.js')(require('./fzstd.js').decompress);
const history = require('./history.js');
const html = fs.readFileSync(process.argv[2], 'utf8');
assert(!html.includes('data-th-lines='));
const chunks=new Map();
for(const [, at, data] of html.matchAll(/data-th-chunk="(\d+)">([^<]+)</g))
    chunks.set(Number(at), Buffer.from(data, 'base64'));
const rec = new Recording([...chunks.keys()], s=>chunks.get(s));
const view = history(rec);
for(const spec of fs.readFileSync(process.argv[3], 'utf8').trim().split('\n')) {
    const [beat,cols,rows,expected] = spec.split(' ');
    rec.show(Number(beat)/16,false);
    view.select(false);
    const src = view.terminal() ? view.view(Number(rows),Number(cols)) : rec;
    const f=src.f, cells=f.s[f.active][0], text=[];
    for(let r=0;r<f.rows;r++){
        let line='';
        for(let c=0;c<f.cols;c++) line+=src.glyphs[cells[r*f.cols+c]]||' ';
        text.push(line.trimEnd());
    }
    assert.strictEqual(text.join('|'),expected,'beat '+beat+' at '+cols+' columns');
}
