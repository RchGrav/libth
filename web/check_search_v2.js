// Verifies whole-recording frame search (no row-exclusion state), Next/Prev
// episode stepping, 1/8-block match-bar quantization, and scrub gap skipping.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const {
    thQuantizeMatchEighths,
    thSnapMatchSec,
    thStepMatchSec,
} = require('./search_render.js');

const modules = [
    'mouse', 'pinot_cells', 'pinot_codec', 'pinot_pointer', 'pinot_step',
    'search_dedup', 'pinot_reader', 'history', 'search_worker',
];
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
    const BEAT_NS = 62500000;

    // 1. Verify worker frame-search spans, gap exclusion, and dropped click-to-exclude.
    const liveSnapshot = {
        sessionGen: 1,
        endNs: 160 * BEAT_NS,
        rows: 24,
        cols: 80,
        activeBeats: [0, 4, 16, 17, 18, 48, 80, 128, 129, 150],
        lines: [
            { id: 0, thalt: 0, text: 'booting subsystem', at: 0 },
            { id: 1, thalt: 0, text: 'idle heartbeat', at: 48 * BEAT_NS },
        ],
        spatial: [
            { text: 'DEPLOY_TARGET ready on port 8443', startAt: 16 * BEAT_NS, at: 16 * BEAT_NS, endAt: 18 * BEAT_NS, line: 3 },
            { text: 'unrelated status line', startAt: 80 * BEAT_NS, at: 80 * BEAT_NS, endAt: 85 * BEAT_NS, line: 3 },
            { text: 'DEPLOY_TARGET rollout complete', startAt: 128 * BEAT_NS, at: 128 * BEAT_NS, endAt: 129 * BEAT_NS, line: 5 },
        ],
    };
    const scope = { start: 0, end: 160 * BEAT_NS, center: 0, place: 0, smooth: false };
    const w = runWorker({ liveSnapshot }, scope, 'deploytarget');
    try {
        const res = await w.waitDone();
        assert.equal(res.count, 2, 'expected 2 matching spatial episodes');
        assert.equal(res.excluded, undefined, 'click-to-exclude state must be removed');
        assert.equal(res.examples, undefined, 'examples count must be removed');

        // Matching frames cover beats 16..18 and 128..129, skipping 0, 4, 48, 80, 150.
        const beatNums = Array.from(res.frames, f => Math.round(f.at / BEAT_NS));
        assert.deepEqual(beatNums, [16, 17, 18, 128, 129]);
        assert.deepEqual(Array.from(res.onsets), [0, 3], 'expected two distinct episode onsets');

        // Sending legacy Insert / unexcludeId messages does not exclude or drop matches.
        w.self.onmessage({ data: { generation: 2, height: 20, query: 'deploytarget', key: 'Insert', hit: res.rows[0] } });
        assert.equal(w.last().count, 2);
        assert.deepEqual(Array.from(w.last().frames, f => Math.round(f.at / BEAT_NS)), [16, 17, 18, 128, 129]);

        // 2. Verify 1/8-block match-bar quantization lights ONLY matching spans.
        const durationSec = 10.0; // 160 beats
        const q = thQuantizeMatchEighths(res.frames, durationSec, 20);
        // Episode 1 is at 1.0s..1.1875s -> cell 2; Episode 2 is at 8.0s..8.125s -> cell 16.
        assert(q.counts[2] > 0, 'cell covering 1.0s must have non-zero 1/8 blocks');
        assert(q.counts[16] > 0, 'cell covering 8.0s must have non-zero 1/8 blocks');
        assert.equal(q.counts[0], 0, '0.0s intro must have zero 1/8 blocks');
        assert.equal(q.counts[8], 0, '4.0s..4.5s non-match gap must have zero 1/8 blocks');
        assert.equal(q.counts[19], 0, '9.5s..10.0s tail gap must have zero 1/8 blocks');

        const emptyQ = thQuantizeMatchEighths([], durationSec, 20);
        assert.equal(emptyQ.counts.reduce((a, b) => a + b, 0), 0, '0 matches must render empty track');

        // 3. Verify scrub snapping & frame stepping skip all non-matching gaps.
        assert.equal(thSnapMatchSec(res.frames, 0.2).sec, (16 * BEAT_NS) / 1e9, 'scrub before first match snaps to beat 16');
        assert.equal(thSnapMatchSec(res.frames, 3.0).sec, (18 * BEAT_NS) / 1e9, 'scrub in early dead gap snaps to beat 18');
        assert.equal(thSnapMatchSec(res.frames, 6.5).sec, (128 * BEAT_NS) / 1e9, 'scrub in late dead gap snaps to beat 128');

        // Stepping forward from beat 18 jumps straight across the 18..128 gap to beat 128!
        const jumped = thStepMatchSec(res.frames, (18 * BEAT_NS) / 1e9, 1);
        assert.equal(jumped.sec, (128 * BEAT_NS) / 1e9);
        // Stepping backward from beat 128 jumps straight back to beat 18!
        const back = thStepMatchSec(res.frames, (128 * BEAT_NS) / 1e9, -1);
        assert.equal(back.sec, (18 * BEAT_NS) / 1e9);
        // Stepping forward from beat 129 wraps cleanly to beat 16!
        const wrapped = thStepMatchSec(res.frames, (129 * BEAT_NS) / 1e9, 1);
        assert.equal(wrapped.sec, (16 * BEAT_NS) / 1e9);
    } finally {
        w.channel.port1.close();
        w.channel.port2.close();
    }

    // 4. Optional external Pinot archive argument check if supplied on CLI.
    const pinotArg = process.argv[3] || (process.argv[2]?.endsWith('.pinot') ? process.argv[2] : null);
    if (pinotArg && fs.existsSync(pinotArg)) {
        const pinotB64 = fs.readFileSync(pinotArg).toString('base64');
        const endNs = Math.round(9000.018 * 1e9);
        const wp = runWorker({ pinot: pinotB64 }, { start: 0, end: endNs, center: 0, place: 0, smooth: false }, 'antigravity');
        try {
            const rp = await wp.waitDone();
            const dtp = wp.elapsed();
            assert(rp.count > 0, 'expected matches in Pinot archive');
            assert(rp.frames.length > 0, 'expected matching frame timestamps in Pinot archive');
            assert(dtp < 5000, `Pinot whole search too slow: ${dtp}ms`);
        } finally {
            wp.channel.port1.close();
            wp.channel.port2.close();
        }
    }

    console.log('check_search_v2: PASS');
})().catch(e => { console.error(e); process.exitCode = 1; });
