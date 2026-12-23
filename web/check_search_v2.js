// Verifies whole-recording search (Format 6 & Pinot v2) and selective/LIFO un-exclude.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const htmlPath = process.argv[2];
const pinotPath = process.argv[3];
if (!htmlPath || !pinotPath) {
    console.log('check_search_v2: skipped (no args)');
    process.exit(0);
}

const modules = ['mouse', 'chunk', 'reader', 'pinot_cells', 'pinot_codec', 'pinot_step', 'search_dedup', 'pinot_reader', 'history', 'search_worker'];
const js = modules.map(n => fs.readFileSync(path.join(__dirname, n + '.js'), 'utf8')).join('\n');

function runWorker(source, scope, query) {
    const self = {};
    let last = null, channel;
    class WorkerChannel extends MessageChannel {
        constructor() { super(); channel = this; }
    }
    const start = Date.now();
    vm.runInNewContext(js + '\nthSearchWorker()', {
        self, TextDecoder, TextEncoder, atob, MessageChannel: WorkerChannel,
        fzstd: require('./fzstd.js'),
        postMessage: v => { last = v; },
    });
    const waitDone = () => new Promise((resolve, reject) => {
        const deadline = Date.now() + 8000;
        const poll = () => {
            if (last && last.done) return resolve(last);
            if (Date.now() > deadline) return reject(new Error('search timed out'));
            setTimeout(poll, 5);
        };
        poll();
    });
    self.onmessage({ data: { generation: 1, height: 20, query, scope, source } });
    return { self, channel, waitDone, elapsed: () => Date.now() - start, last: () => last };
}

(async () => {
    // 1. Format 6 whole-recording search on real.html starting at place=0.
    const html = fs.readFileSync(htmlPath, 'utf8');
    const chunks = [];
    const re = /data-th-chunk="(\d+)"[^>]*>([^<]+)<\/script>/g;
    let m;
    while ((m = re.exec(html))) chunks.push([Number(m[1]), m[2]]);
    assert(chunks.length > 0, 'no THK6 chunks in html');
    const endNs = Math.round(9000.018 * 1e9);
    const w6 = runWorker({ chunks }, { start: 0, end: endNs, center: 0, region: null, place: 0, smooth: false }, 'antigravity');
    try {
        const r6 = await w6.waitDone();
        const dt6 = w6.elapsed();
        console.log(`check_search_v2 f6: done in ${dt6}ms, matches=${r6.count}`);
        assert(r6.count > 0, 'expected matches in whole Format 6 recording');
        assert(dt6 < 5000, `Format 6 whole search too slow: ${dt6}ms`);
    } finally {
        w6.channel.port1.close();
        w6.channel.port2.close();
    }

    // 2. Pinot v2 whole-recording search on real.pinot starting at place=0 + selective/LIFO un-exclude.
    const pinotB64 = fs.readFileSync(pinotPath).toString('base64');
    const wp = runWorker({ pinot: pinotB64 }, { start: 0, end: endNs, center: 0, region: null, place: 0, smooth: false }, 'antigravity');
    try {
        const rp0 = await wp.waitDone();
        const dtp = wp.elapsed();
        console.log(`check_search_v2 pinot: done in ${dtp}ms, matches=${rp0.count}`);
        assert(rp0.count > 0, 'expected matches in Pinot v2 archive');
        assert(rp0.rows.some(r => r.at > 60 * 1e9), 'expected Pinot matches after 60s when starting at t=0');
        assert(dtp < 5000, `Pinot whole search too slow: ${dtp}ms`);

        // Exclude two distinct rows, verify selective unexcludeId keeps the other, then LIFO Ctrl-z.
        const first = rp0.rows[0];
        const second = rp0.rows.find(r => r.text !== first.text) || rp0.rows[1];
        assert(first && second, 'need two rows to test exclusions');
        wp.self.onmessage({ data: { generation: 2, height: 20, query: 'antigravity', key: 'Insert', hit: first } });
        const ex1 = wp.last();
        assert.equal(ex1.excluded.length, 1);
        const id1 = ex1.excluded[0].id;
        wp.self.onmessage({ data: { generation: 3, height: 20, query: 'antigravity', key: 'Insert', hit: second } });
        const ex2 = wp.last();
        assert.equal(ex2.excluded.length, 2);
        const id2 = ex2.excluded[1].id;

        // Selectively restore the FIRST exclusion (id1) — id2 must stay!
        wp.self.onmessage({ data: { generation: 4, height: 20, query: 'antigravity', unexcludeId: id1 } });
        const afterSel = wp.last();
        assert.equal(afterSel.excluded.length, 1);
        assert.equal(afterSel.excluded[0].id, id2);

        // Re-add id1, then verify LIFO Ctrl-z removes newest first.
        wp.self.onmessage({ data: { generation: 5, height: 20, query: 'antigravity', key: 'Insert', hit: first } });
        const ex3 = wp.last();
        assert.equal(ex3.excluded.length, 2);
        const newestId = ex3.excluded[1].id;
        wp.self.onmessage({ data: { generation: 6, height: 20, query: 'antigravity', key: 'Ctrl-z' } });
        const afterUndo = wp.last();
        assert.equal(afterUndo.excluded.length, 1);
        assert.notEqual(afterUndo.excluded[0].id, newestId);
    } finally {
        wp.channel.port1.close();
        wp.channel.port2.close();
    }
    console.log('check_search_v2: PASS');
})().catch(e => { console.error(e); process.exitCode = 1; });
