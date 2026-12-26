// Verifies web/pinot_reader.js decodes Rust-generated PINOT002 archives,
// dynamic width reflow (W_play != W_rec), East Asian wide-grapheme wrapping,
// top-down Y_spatial placement, and (lineId, graphemeOffset) resize anchors.
'use strict';
const assert = require('assert');
const fs = require('fs');
const fzstd = require('./fzstd.js');
const thPinotRecording = require('./pinot_reader.js');

// §13.3 242-byte Stored archive check: bold span on "HELLO" + hidden Logical cursor on "TAIL".
function checkSpec133() {
    const out = new Uint8Array(242);
    const dv = new DataView(out.buffer);
    const putStr = (off, s) => { for (let i = 0; i < s.length; i++) out[off + i] = s.charCodeAt(i); };
    // Header (22 B)
    putStr(0, 'PINOT002');
    out[8] = 8; out[9] = 0;
    dv.setUint16(10, 4, true); dv.setUint16(12, 20, true);
    dv.setBigUint64(14, 1n, true);
    // Block 0 wrapper (9 B @ 22) + PNK2 (102 B @ 31)
    out[22] = 0; dv.setUint32(23, 102, true); dv.setUint32(27, 102, true);
    putStr(31, 'PNK2');
    dv.setUint32(35, 0, true); dv.setBigUint64(39, 0n, true);
    dv.setUint16(47, 20, true); dv.setUint16(49, 0, true);
    const recBytes = [0x01, 0x00, 0x00, 0x02, 0x04, 0x01, 0x00, 0x04, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00];
    out.set(recBytes, 51);
    out.set([0x00, 0x14, 0x00], 70); // narrow dir: offset 20
    out[73] = 0x01; // active bitmap bit 0
    out[103] = 0x01; // keyframe bitmap bit 0
    // PNLG (40 B @ 133)
    const pnlg = [0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x10, 0x2b, 0x48, 0x45, 0x4c, 0x4c, 0x4f, 0x01, 0x00, 0x05, 0x10, 0x01, 0x20, 0x54, 0x41, 0x49, 0x4c];
    putStr(133, 'PNLG');
    out[137] = 0; dv.setUint32(138, pnlg.length, true); dv.setUint32(142, pnlg.length, true);
    out.set(pnlg, 146);
    // PNUN (13 B @ 173)
    putStr(173, 'PNUN');
    out[177] = 0; dv.setUint32(178, 0, true); dv.setUint32(182, 0, true);
    // PNIX (28 B @ 186)
    putStr(186, 'PNIX');
    dv.setUint32(190, 1, true);
    dv.setUint32(194, 0, true); dv.setBigUint64(198, 22n, true); dv.setBigUint64(206, 22n, true);
    // Trailer (28 B @ 214)
    dv.setBigUint64(214, 133n, true); dv.setBigUint64(222, 173n, true); dv.setBigUint64(230, 186n, true);
    putStr(238, 'PNIX');

    const r = new (thPinotRecording(fzstd.decompress))(out);
    r.seekBeat(0);
    const f = r.f;
    const attrs = f.s[f.active][3];
    for (let c = 0; c < 5; c++) assert.strictEqual(attrs[c], 1, `expected bold attr at col ${c}`);
    assert.strictEqual(attrs[5], 0, 'expected unstyled col 5');
    assert.strictEqual(f.flags, 0, 'hidden cursor flags===0 must be preserved');
    assert.deepStrictEqual(f.cursor, [1, 4, 0], 'logical cursor must project to row 1 col 4 with flags 0');
    // Verify wrap-projected logical cursor and wrap cache reuse on narrow viewport.
    r.resizeViewport(3, 4);
    assert.deepStrictEqual(r.f.cursor, [3, 1, 0], 'wrapped logical cursor must project to row 3 col 1');
    const cached0 = r.wrapCache.get(0);
    r.compose();
    assert.strictEqual(r.wrapCache.get(0), cached0, 'wrapCache must reuse wrapped rows for unchanged (lineId, version, wPlay, clamp)');

    // Verify clipped-prefix wrapped-tail logical cursor: visible rows are "I" and "L" from "TAIL".
    const out2 = out.slice();
    out2[67] = 1; // visible cursor
    out2[68] = 2; // byte_offset = 2 ('I' in "TAIL")
    const r2 = new (thPinotRecording(fzstd.decompress))(out2);
    r2.seekBeat(0);
    r2.resizeViewport(1, 2);
    assert.deepStrictEqual(r2.f.cursor, [0, 0, 1], 'clipped wrapped-tail logical cursor at byte_offset 2 must land on row 0 ("I")');
}

checkSpec133();

// Verify bottom-tail preservation when hPlay < spH and smooth scrollback into logical history.
function checkTailAndSearch() {
    const r = thPinotRecording(fzstd.decompress).createLive(8, 12);
    r.arch.logical.lines = [
        {text: 'LOG_A', spans: [], hardNl: true, truncated: false},
        {text: 'LOG_B', spans: [], hardNl: true, truncated: false},
    ];
    r.logicalHead = 2;
    r.tailBytes = 5;
    r.spH = 20;
    r.spFl = 0;
    r.grid = {rows: 20, cols: 12, data: new Uint32Array(20 * 12 * 6)};
    for (let y = 0; y < 20; y++) {
        const label = 'ROW_' + String(y).padStart(2, '0');
        for (let x = 0; x < label.length; x++) {
            r.grid.data[(y * 12 + x) * 6] = r.internGlyph(label[x]);
        }
    }
    r.cursor = {domain: 1, row: 19, col: 2, flags: 1};
    const rowStr = (y) => {
        let s = '';
        for (let x = 0; x < r.f.cols; x++) s += r.glyphs[r.f.s[0][0][y * r.f.cols + x]] || ' ';
        return s.trimEnd();
    };
    r.compose();
    assert.strictEqual(rowStr(0), 'ROW_12');
    assert.strictEqual(rowStr(7), 'ROW_19');
    assert.deepStrictEqual(r.f.cursor, [7, 2, 1]);
    r.scrollUp = 14;
    r.compose();
    assert.strictEqual(rowStr(0), 'LOG_A');
    assert.strictEqual(rowStr(1), 'LOG_B');
    assert.strictEqual(rowStr(2), 'ROW_00');
    assert.strictEqual(r.f.flags, 0);

    // Verify thPinotFocusHit centers a logical hit on screen.
    const {thPinotFocusHit} = require('./search_render.js');
    r.hPlay = 2;
    r.compose();
    thPinotFocusHit(r, {op: 0, line: 0});
    assert.strictEqual(rowStr(0), 'LOG_A');

    // Verify search_worker reads g.data (no g.layers crash), computes logical-line timestamps, and keeps spans.
    const vm = require('vm');
    const swSrc = ['mouse', 'pinot_cells', 'pinot_codec', 'pinot_step', 'search_dedup', 'pinot_reader', 'history', 'search_worker']
        .map(n => fs.readFileSync(__dirname + '/' + n + '.js', 'utf8')).join('\n');
    const swSelf = {}, posted = [];
    let swChan;
    class TestChan extends require('node:worker_threads').MessageChannel { constructor() { super(); swChan = this; } }
    vm.runInNewContext(swSrc + '\nthSearchWorker()', {
        self: swSelf, TextDecoder, TextEncoder, atob, MessageChannel: TestChan,
        fzstd, postMessage: (v) => posted.push(v),
    });
    swSelf.onmessage({data: {generation: 1, height: 10, query: 'late', scope: {start: 0, end: 11 * 62500000, center: 0}, source: {liveSnapshot: {sessionGen: 1, endNs: 11 * 62500000, lines: [{id: 1, text: 'LATE_LOG', spans: [{offset: 0, byteLen: 4, fg: 3, bg: 0, attrs: 1, ul: 0}], at: 10 * 62500000}], spatial: []}}}});
    swChan.port1.close(); swChan.port2.close();
    const res = posted[posted.length - 1];
    assert.strictEqual(res.count, 1);
    assert.strictEqual(res.rows[0].at, 10 * 62500000);
    assert.strictEqual(res.rows[0].spans[0].fg, 3);

    // Alt-screen spinner/timer churn collapses to 1 match with newest spans and case-insensitive match.
    const dedup = require('./search_dedup.js');
    const spinRec = thPinotRecording(fzstd.decompress).createLive(4, 80);
    spinRec.spFl = 1; spinRec.spH = 2;
    const frames = ['⠋', '⠙', '⠹', '⠸', '⠼'];
    for (let i = 0; i < 40; i++) {
        const txt = `${frames[i % frames.length]} Dynamic UI text replacement... ${Math.floor(i / 10)}s`;
        spinRec.grid = {rows: 2, cols: 80, data: new Uint32Array(2 * 80 * 6)};
        for (let c = 0; c < txt.length; c++) {
            const b = c * 6;
            spinRec.grid.data[b] = spinRec.internGlyph(txt[c]);
            spinRec.grid.data[b + 1] = 1 + (i % 6);
        }
        if (i === 39) {
            const end = 'Distinct summary row ready';
            for (let c = 0; c < end.length; c++) spinRec.grid.data[(80 + c) * 6] = spinRec.internGlyph(end[c]);
        }
        spinRec.recordSpatialSearch(i);
    }
    const spinSnap = spinRec.exportSearchSnapshot();
    assert.strictEqual(spinSnap.spatial.length, 2, '40 spinner beats + 1 distinct row must yield 2 entries');
    assert.strictEqual(spinSnap.spatial[0].spans[0].fg, 1 + (39 % 6), 'newest span color must be preserved');
    assert(spinSnap.spatial[0].text.endsWith('3s'));
    const dSelf = {}, dPosted = [];
    let dChan;
    class DChan extends require('node:worker_threads').MessageChannel { constructor() { super(); dChan = this; } }
    vm.runInNewContext(swSrc + '\nthSearchWorker()', {
        self: dSelf, TextDecoder, TextEncoder, atob, MessageChannel: DChan,
        fzstd, postMessage: (v) => dPosted.push(v),
    });
    dSelf.onmessage({data: {generation: 1, height: 10, query: 'dynamic ui', scope: {start: 0, end: 40 * 62500000, center: 0}, source: {liveSnapshot: spinSnap}}});
    dChan.port1.close(); dChan.port2.close();
    assert.strictEqual(dPosted[dPosted.length - 1].count, 1);
    assert.deepStrictEqual(
        dedup.dedupProfile('\x1b[31mCom\x1b[32mpiling\x1b[0m 日本語 250ms'),
        dedup.dedupProfile('compiling 日本語 1s'),
    );
}
checkTailAndSearch();

function checkInlineGlyphsAndReverseStep() {
    const codec = require('./pinot_codec.js');
    const applySpatialXor = require('./pinot_cells.js');
    const stepMod = require('./pinot_step.js');
    const grid = {rows: 1, cols: 4, data: new Uint32Array(4 * 6)};
    const glyphs = ['', ...codec.ASCII];
    // 0xF5 + 3-byte UTF-8 '★' (0xe2 0x98 0x85) at cell 0, repeat 1 (0xc0) at cell 1, 0xFF end.
    const snap = new Uint8Array([0xf5, 0xe2, 0x98, 0x85, 0xc0, 0xff]);
    applySpatialXor(grid, snap, (s) => { glyphs.push(s); return glyphs.length - 1; });
    assert.strictEqual(glyphs[96], '★');
    assert.strictEqual(grid.data[0], 96);
    assert.strictEqual(grid.data[6], 96);

    // Live player with KF at beat 0 ('★') and LIVE_STEP newcomer ('⚡', slot 1 -> L_GLYPH 97) at beat 1.
    const r = thPinotRecording(fzstd.decompress).createLive(2, 4);
    r.playRate = 1;
    r.arch.kfNewcomers = [['⚡']];
    const kfRec = {
        beatInBlock: 0, flags: 1, kfOrd: 0, cursor: {domain: 1, row: 0, col: 1, flags: 1},
        kf: {lh: 0, tb: 0, uo: 1, termRows: 2, termCols: 4, spH: 1, spFl: 0, mm: 0, snap},
        differential: null, glyphs: null, glyphAdds: [], ops: [],
    };
    // Beat 1 skips 2 cells (0x81 = 127 + 2), XORs cell 2 to slot 1 (0xf0, 0x01), 0xff end.
    const diffRec = {
        beatInBlock: 1, flags: 2 | 128, cursor: {domain: 1, row: 0, col: 3, flags: 1},
        kf: null, differential: {lh: 0, tb: 0, uo: 1, spW: 4, spH: 1, spFl: 0, diffKf: new Uint8Array(0)},
        glyphs: null, glyphAdds: [[97, '⚡']],
        ops: [{op: 17, payload: new Uint8Array([0x81, 0xf0, 0x01, 0xff])}],
    };
    const activeBm = new Uint8Array(30), kfBm = new Uint8Array(30);
    activeBm[0] = 0x03; kfBm[0] = 0x01;
    const blk = {index: 0, previousFull: -1, activeBm, kfBm, records: [kfRec, diffRec], map: new Map([[0, kfRec], [1, diffRec]])};
    r.arch.blocks = [blk];
    r.byBlock.set(0, blk);
    r.arch.totalBeats = 2;
    r.seekBeat(1);
    assert.strictEqual(r.glyphs[r.f.s[0][0][0]], '★');
    assert.strictEqual(r.glyphs[r.f.s[0][0][2]], '⚡');
    assert.strictEqual(stepMod.step(r, 0), true, 'reverse step across glyphAdds must succeed in O(1)');
    assert.strictEqual(r.glyphs[r.f.s[0][0][0]], '★');
    assert.strictEqual(r.f.s[0][0][2], 0);
}
checkInlineGlyphsAndReverseStep();

function checkCatchupSpinnerDeSpamAndTimeWidth() {
    const thJog = require('./jog.js');
    // 1. Fixed-width tabular timecode formatting never changes length across 0s..999m.
    const t0 = thJog.formatTimePair(4, 232 * 60 + 16, 1);
    const t1 = thJog.formatTimePair(232 * 60 + 16, 232 * 60 + 16, 1);
    assert.strictEqual(t0.length, t1.length, `timecode width jittered: "${t0}" vs "${t1}"`);

    // 2. Primary/inline-hybrid spatial spinner updates overwrite in-place instead of accumulating 200 search rows.
    const r = thPinotRecording(fzstd.decompress).createLive(4, 20);
    r.spH = 1; r.spFl = 0;
    r.grid = {rows: 1, cols: 20, data: new Uint32Array(20 * 6)};
    for (let b = 0; b < 200; b++) {
        const label = 'Working ' + (b % 10) + 's';
        for (let x = 0; x < label.length; x++) r.grid.data[x * 6] = r.internGlyph(label[x]);
        r.recordSpatialSearch(b);
    }
    const snap = r.exportSearchSnapshot();
    assert.strictEqual(snap.spatial.length, 1, `expected 1 inline spatial row, got ${snap.spatial.length}`);
    assert.strictEqual(snap.spatial[0].text, 'Working 9s');

    // 3. 1024x + 1/16s IdleSkip catch-up steps across a 10-hour idle gap in O(active beats).
    r.received = [
        {r: {ops: []}, at: 0, lines: new Map(), replace: {rows: 1, cols: 20, data: new Uint32Array(20 * 6)}, oldH: 1, oldW: 20, oldFl: 0, cursor: r.cursor, mouse: 0, head: 0, tail: 0, dict: r.glyphs.slice(), adds: [], len: r.glyphs.length},
        {r: {ops: [], kf: null, differential: {lh: 0, tb: 0, uo: 1, spW: 20, spH: 1, spFl: 0, diffKf: new Uint8Array(0)}, flags: 130, cursor: r.cursor, glyphAdds: []}, at: 576000, lines: new Map(), replace: null, oldH: 1, oldW: 20, oldFl: 0, cursor: r.cursor, mouse: 0, head: 0, tail: 0, dict: null, adds: [], len: r.glyphs.length},
    ];
    r.liveBeat = 576000;
    const step = thJog.catchupStep(r, 0, 0.016);
    assert(step && step.done, '1024x + 1/16s IdleSkip must skip 10-hour idle gap in one frame');
    assert.strictEqual(step.sec, 576000 / 16);
}
checkCatchupSpinnerDeSpamAndTimeWidth();

function checkWireGlyphIsolationAndLiveResync() {
    const Reader = thPinotRecording(fzstd.decompress);
    const r = Reader.createLive(4, 20);
    const lineText = '•─…▶';
    r.lineOv.set(0, { hardNl: true, truncated: false, version: 0, text: lineText, spans: [] });
    r.logicalHead = 1;
    r.tailBytes = Buffer.byteLength(lineText, 'utf8');
    r.compose();
    assert.strictEqual(r.wireGlyphs.length, 96, 'composeViewport polluted wireGlyphs');
    assert(r.glyphs.length > 96, 'display glyphs missing logical non-ASCII chars');
    // Apply a live record carrying wire glyphAdd at slot 96
    const t = Buffer.from('★', 'utf8');
    const recBytes = Uint8Array.from([
        0x86, // DIFFERENTIAL | HAS_GLYPHS | LIVE_STEP
        0, // base_kf_major=0
        1, 0, 1, 20, 0, 1, 0, 0, 0, // diff hdr: lh=1 tb=0 uo=1 spW=20 spH=1 spFl=0 diffLen=0
        0, 0, // cursor logical off=0
        0, 1, 96, t.length, ...t, // glyphAdds: id=96 -> ★
        0, // 0 ops
    ]);
    r.ingestTimedFrame({ kind: 0, absTick: 0, snapshotGen: 1, dictBytes: new Uint8Array(0), frameBytes: recBytes });
    assert.strictEqual(r.wireGlyphs[96], '★', 'wire glyphAdd lost');
    assert.strictEqual(r.glyphs[96], '★', 'display glyph table did not reflect wire glyphAdd');
    assert(r.glyphs.includes('•'), 'logical non-ASCII glyph missing after compose');
    // LIVE_RESYNC arriving after > 2 idle beats must preserve received history for catch-up!
    const beforeLen = r.received.length;
    assert(beforeLen >= 1);
    r.ingestTimedFrame({ kind: 2, absTick: 10 * 16, snapshotGen: 2, dictBytes: new Uint8Array(0), frameBytes: recBytes });
    assert(r.received.length > beforeLen, 'LIVE_RESYNC wiped catch-up received history across idle gap');
    // LIVE_RESYNC arriving at the SAME beat replaces tail instead of duplicating.
    const lenAt10 = r.received.length;
    r.ingestTimedFrame({ kind: 2, absTick: 10 * 16, snapshotGen: 3, dictBytes: new Uint8Array(0), frameBytes: recBytes });
    assert.strictEqual(r.received.length, lenAt10, 'same-beat LIVE_RESYNC duplicated tail entry');
    // thJog.liveStep advances across idle gap and reports atLiveEdge.
    const thJog = require('./jog.js');
    const idleEl = { value: '0' }; // 1/16s
    const s = thJog.liveStep(r, 0, 0.2, idleEl);
    assert(s.atLiveEdge || s.elapsed > 0.2, 'liveStep failed to advance past idle gap');
}
checkWireGlyphIsolationAndLiveResync();

function checkPointerSplineAndAgentView() {
    const ptr = require('./pinot_pointer.js');
    const av = require('./agent_view.js');
    const ev = (kind, col, row) => {
        const b = new Uint8Array(8);
        b[0] = kind; b[1] = kind === 0 ? 3 : 0;
        b[4] = col & 255; b[5] = col >> 8;
        b[6] = row & 255; b[7] = row >> 8;
        return b;
    };
    const mkBlock = (entries) => ({
        index: 0,
        map: new Map(entries.map(([bit, reports, mouseMode = 4]) => [bit, { mouseMode, ops: [{ reports }] }])),
    });
    const at = ptr.pointerTimeline([
        mkBlock([
            [0, ev(0, 79, 1), 0],
            [1, ev(0, 79, 2), 8],
            [2, ev(0, 2, 4), 4],
            [3, ev(0, 10, 4), 4],
            [4, ev(0, 10, 12), 4],
            [14, ev(0, 20, 12), 4],
        ]),
    ]);
    assert.strictEqual(at(0.5 / 16), null, 'mouseMode=0 scrollback must not emit pointer');
    assert.strictEqual(at(1.5 / 16), null, '?1006h-only mouseMode=8 must not emit pointer');
    const startActive = at(2.5 / 16);
    assert(startActive && startActive.valid && Math.abs(startActive.x - 2.5) < 1e-6 && Math.abs(startActive.y - 4.5) < 1e-6, 'scrollback event pulled active pointer');
    const mid = at(3 / 16);
    assert(mid && mid.valid);
    assert(mid.x > 4 && mid.x < 9.5, `expected interpolated x, got ${mid.x}`);
    assert(mid.y >= 4.4 && mid.y <= 5.5, `L-turn overshot y: ${mid.y}`);
    const idle = at(7 / 16);
    assert(Math.abs(idle.x - 10.5) < 1e-6 && Math.abs(idle.y - 12.5) < 1e-6, 'idle gap drifted');
    const fin = at(22 / 16);
    assert.strictEqual(fin.x, 20.5);
    assert.strictEqual(fin.y, 12.5);

    // Diagonal staircase -> click follows one monotone smooth curve directly to the click.
    const diagAt = ptr.pointerTimeline([
        mkBlock([
            [0, ev(0, 2, 2), 4],
            [1, ev(0, 6, 2), 4],
            [2, ev(0, 10, 3), 4],
            [3, ev(0, 14, 3), 4],
            [4, ev(1, 18, 4), 4],
        ]),
    ]);
    let prevY = diagAt(0.5 / 16).y;
    for (let s = 1; s < 16; s++) {
        const cur = diagAt((0.5 + (s * 4) / 16) / 16);
        assert(cur && cur.valid && cur.y > prevY, `diagonal staircase plateaued at step ${s}: ${prevY} -> ${cur?.y}`);
        prevY = cur.y;
    }
    const click = diagAt(4.5 / 16);
    assert.strictEqual(click.x, 18.5);
    assert.strictEqual(click.y, 4.5);
    assert.strictEqual(click.held, 1);
    assert.strictEqual(click.sinceDiscreteSec, 0);

    // Projection across all 4 modes.
    assert.strictEqual(ptr.projectY({ y: 5.5 }, { pinot: true, spFl: 1, spH: 24, termRows: 24, rows: 24 }), 5.5);
    assert.strictEqual(ptr.projectY({ y: 21.5 }, { pinot: true, spFl: 2, spH: 5, termRows: 24, rows: 30, ySpatial: 25, spSrcTop: 0, rWrapped: 100, scrollUp: 0 }), 27.5);
    assert.strictEqual(ptr.projectY({ y: 21.5 }, { pinot: true, spFl: 0, spH: 5, termRows: 24, rows: 30, ySpatial: 25, spSrcTop: 0, rWrapped: 100, scrollUp: 0 }), 27.5);
    assert.strictEqual(ptr.projectY({ y: 10.5 }, { pinot: true, spFl: 0, spH: 0, termRows: 24, rows: 24, rWrapped: 50, scrollUp: 3 }), 13.5);

    // Agent View layout & footer formatting.
    const box = av.layoutBox({ width: 1000, height: 600 }, 80, 24, 0.5, Infinity, 2, true);
    assert(box && box.padX > 0 && box.padY > 0 && box.contentW > 0 && box.contentH > 0);
    const lines = av.footerLinesFor(80, 24, { curCol: 12, curRow: 5, hasMouse: true, mCol: 30, mRow: 9 });
    assert(lines.join(' ').includes('CURSOR: col 12, row 5'));
    assert(lines.join(' ').includes('SIZE: 80x24'));
    assert(lines.join(' ').includes('MOUSE: col 30, row 9'));
}
checkPointerSplineAndAgentView();

// Verify JS 0xF3/0xF5 direct reverse preserves longest canonical tail & live ThaltSwitch keeps slot 0 head.
function checkReflowReverseAndLiveThalt() {
    const step = require('./pinot_step.js');
    const enc = new TextEncoder();
    const putVar = (out, v) => { do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v); };
    // Stream: skip 6 ("task: "), 0xF3 reveal 11 ("build libth", "..." -> ""), 0xF5 extend 5 (" fast", "" -> ""), 0xFF.
    const st = [];
    st.push(0x80 | 5); // skip 6
    st.push(0xf3, 0x03, 11); // reveal 11, old="...", new=""
    st.push(0xf5, 0x00, 5, ...enc.encode(' fast')); // extend 5, old="", new=""
    st.push(0xff);
    const rop = { startLine: 0, oldLines: 1, newLines: 1, oldTailHard: true, newTailHard: true, stream: Uint8Array.from(st) };
    const mkPlayer = (line) => ({
        logicalHead: 1, tailBytes: enc.encode(line.text).length, lineOv: new Map([[0, line]]),
        getLine(id) { return this.lineOv.get(id); }, wrapIndex: null,
    });
    const p = mkPlayer({ text: 'task: ...', spans: [], hardNl: true, truncated: false, cutLen: 6, canonicalTail: 'build libth', canonicalTailSpans: [] });
    step.applyReflow(p, rop, false);
    assert.strictEqual(p.getLine(0).text, 'task: build libth fast');
    step.applyReflow(p, rop, true);
    assert.strictEqual(p.getLine(0).text, 'task: ...');
    assert.strictEqual(p.getLine(0).cutLen, 6);
    assert.strictEqual(p.getLine(0).canonicalTail, 'build libth fast');

    // Simple 0xF3 conceal direct reverse restores original visible text & drops marker.
    const stCut = [0x80 | 5, 0xf3, 0x10, 11, 0xff];
    const ropCut = { startLine: 0, oldLines: 1, newLines: 1, oldTailHard: true, newTailHard: true, stream: Uint8Array.from(stCut) };
    const p2 = mkPlayer({ text: 'task: build libth', spans: [], hardNl: true, truncated: false, cutLen: 0, canonicalTail: '', canonicalTailSpans: [] });
    step.applyReflow(p2, ropCut, false);
    assert.strictEqual(p2.getLine(0).text, 'task: ...');
    step.applyReflow(p2, ropCut, true);
    assert.strictEqual(p2.getLine(0).text, 'task: build libth');
    assert.strictEqual(p2.getLine(0).canonicalTail, '');

    // Live Keyframe with [ThaltSwitch(1), LogicalAppend(["ALT_A", "ALT_B"])] preserves slot 0 head & switches immediately.
    const live = thPinotRecording(fzstd.decompress).createLive(4, 20);
    live.arch.logical.lines = [];
    for (let i = 0; i < 6; i++) live.lineOv.set(i, { text: `SLOT0_${i}`, spans: [], hardNl: true, truncated: false });
    live.logicalHead = 6; live.tailBytes = 7; live.minLoadedLine = 0; live.spH = 0; live.spFl = 0;
    const kfBytes = [];
    // BeatRecord flags=KEYFRAME (0x01), kf_major=0, kf_minor=0
    kfBytes.push(0x01, 0x00, 0x00);
    // KeyframeHeader: lh=2, tb=5, uo=0, at=0, termRows=4, termCols=20, spH=0, spFl=0, mm=0, snapLen=0
    putVar(kfBytes, 2); putVar(kfBytes, 5); putVar(kfBytes, 0); putVar(kfBytes, 0);
    kfBytes.push(4, 0, 20, 0, 0, 0, 0, 0);
    putVar(kfBytes, 0);
    // cursor: Logical(byteOffset=5, flags=1) -> tag=0x01, varint(5)
    kfBytes.push(0x01, 5);
    // ops count = 2: ThaltSwitch(1), LogicalAppend(["ALT_A", "ALT_B"])
    putVar(kfBytes, 2);
    kfBytes.push(0x09, 0x01);
    kfBytes.push(0x01, 0x02);
    for (const s of ['ALT_A', 'ALT_B']) {
        kfBytes.push((s.length << 3) | 1, ...enc.encode(s));
    }
    live.ingestTimedFrame({ kind: 0, absTick: 16, snapshotGen: 1, dictBytes: new Uint8Array(0), frameBytes: Uint8Array.from(kfBytes) });
    assert.strictEqual(live.activeThalt, 1);
    assert.strictEqual(live.thaltHeads.get(0)[0], 6, 'slot 0 head was clobbered before ThaltSwitch');
    assert.strictEqual(live.minLoadedLine, 0);
    assert.strictEqual(live.logicalHead, 2);
    live.scrollUp = 1;
    live.compose();
    const rowText = (r) => {
        let s = '';
        for (let c = 0; c < r.f.cols; c++) s += r.glyphs[r.f.s[0][0][c]] || ' ';
        return s.trimEnd();
    };
    assert.strictEqual(rowText(live), 'ALT_A', 'scrollback source did not switch immediately to slot 1');
}
checkReflowReverseAndLiveThalt();

const path = process.argv[2];
if (!path) {
    console.log('check_pinot: PASS (spec 13.3)');
    process.exit(0);
}
const bytes = fs.readFileSync(path);
assert.strictEqual(bytes[8], 8);
for (const version of [1,2,3,4,5,6,7,9]) {
    const invalid = Buffer.from(bytes);
    invalid[8] = version;
    assert.throws(() => new (thPinotRecording(fzstd.decompress))(invalid), /unsupported PINOT002 version/);
}
const rec = new (thPinotRecording(fzstd.decompress))(bytes);
const expectText = process.argv[3] || '';
const targetBeat = Number(process.argv[4] || 0);
rec.seekBeat(targetBeat);

function dump(r) {
    const f = r.f, cells = f.s[f.active][0], lines = [];
    for (let y = 0; y < f.rows; y++) {
        let s = '';
        for (let x = 0; x < f.cols; x++) s += r.glyphs[cells[y * f.cols + x]] || ' ';
        lines.push(s.trimEnd());
    }
    return lines.join('\n');
}

const joined = dump(rec);
if (expectText) {
    assert(joined.includes(expectText), `expected "${expectText}" in:\n${joined}`);
}

// Verify dynamic W_play reflow & resize anchor preservation when multiple lines exist.
if (rec.logicalHead >= 2) {
    const origW = rec.wPlay;
    rec.scrollUp = Math.min(2, Math.max(0, (rec.f.rWrapped || 0) - 1));
    rec.resizeViewport(Math.max(8, Math.floor(origW / 2)), rec.hPlay);
    assert.strictEqual(rec.f.cols, Math.max(8, Math.floor(origW / 2)));
    const topAfterNarrow = rec._wrapped[rec._topRow];
    if (rec.scrollUp > 0) {
        rec.resizeViewport(origW, rec.hPlay);
        const topAfterRestore = rec._wrapped[rec._topRow];
        assert.strictEqual(topAfterRestore.lineId, topAfterNarrow.lineId, 'resize anchor lost lineId');
    }
}
console.log('check_pinot: PASS');
