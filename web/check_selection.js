// Verifies web/selection.js (char drag, word dblclick, line triple-click, wide chars,
// Ctrl+C clipboard copy interception, single-click clear) and frame-targeted search
// active-span intersection + match-only looping playback in search_worker.js / search.js.
'use strict';
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');
const thSelection = require('./selection.js');

// --- 1. Terminal mouse selection + clipboard copy ---
function makeSource(lines, widePos = []) {
    const rows = lines.length, cols = 20;
    const glyphs = [''];
    const intern = (ch) => {
        const idx = glyphs.indexOf(ch);
        if (idx >= 0) return idx;
        glyphs.push(ch);
        return glyphs.length - 1;
    };
    const gArr = new Uint32Array(rows * cols);
    const aArr = new Uint32Array(rows * cols);
    for (let r = 0; r < rows; r++) {
        let c = 0;
        for (const ch of lines[r]) {
            if (c >= cols) break;
            const i = r * cols + c;
            gArr[i] = intern(ch);
            if (widePos.some(([wr, wc]) => wr === r && wc === c)) {
                aArr[i] = 2048; // Pinot wide flag
                c += 2;
            } else c += 1;
        }
    }
    return {
        glyphs,
        f: { pinot: true, rows, cols, active: 0, s: [[gArr, new Uint32Array(rows * cols), new Uint32Array(rows * cols), aArr]] },
    };
}

{
    const frameLs = {}, rootLs = {}, winLs = {};
    const add = (map) => (ev, fn) => { (map[ev] ||= []).push(fn); };
    const rem = (map) => (ev, fn) => { map[ev] = (map[ev] || []).filter(f => f !== fn); };
    const emit = (map, ev, payload) => { for (const fn of map[ev] || []) fn(payload); };

    let copied = '';
    const origNav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', {
        value: { clipboard: { writeText: async (t) => { copied = t; } } },
        configurable: true,
    });
    globalThis.window = { addEventListener: add(winLs), removeEventListener: rem(winLs) };

    const src = makeSource(['hello world', 'wide 日本 ok', 'third line here'], [[1, 5], [1, 7]]);
    const frame = {
        getBoundingClientRect: () => ({ left: 0, top: 0, width: 200, height: 60 }),
        addEventListener: add(frameLs),
        removeEventListener: rem(frameLs),
    };
    const root = {
        _thCellAt: (x, y) => ({ col: Math.max(0, Math.min(19, Math.floor(x / 10))), row: Math.max(0, Math.min(2, Math.floor(y / 20))) }),
        addEventListener: add(rootLs),
        removeEventListener: rem(rootLs),
        querySelector: () => null,
    };

    let changes = 0;
    const sel = thSelection(root, frame, () => src, () => false, () => { changes++; });

    // Drag across "world" (row 0, col 6..10)
    emit(frameLs, 'pointerdown', { isPrimary: true, button: 0, detail: 1, altKey: false, clientX: 65, clientY: 10, preventDefault() {} });
    emit(winLs, 'pointermove', { buttons: 1, clientX: 105, clientY: 10 });
    emit(winLs, 'pointerup', { clientX: 105, clientY: 10 });
    assert.strictEqual(sel.selectedText(), 'world');
    assert.strictEqual(copied, 'world');
    assert(changes >= 2);

    // Wide-character extraction ("wide 日本 ok")
    sel.setRange({ row: 1, col: 0 }, { row: 1, col: 19 });
    assert.strictEqual(sel.selectedText(), 'wide 日本 ok');

    // Ctrl+C intercepts and copies without propagating to live PTY SIGINT.
    copied = '';
    let prevented = false, stopped = false;
    emit(rootLs, 'keydown', { ctrlKey: true, metaKey: false, altKey: false, key: 'c', preventDefault() { prevented = true; }, stopImmediatePropagation() { stopped = true; } });
    assert.strictEqual(copied, 'wide 日本 ok');
    assert.strictEqual(prevented, true);
    assert.strictEqual(stopped, true);

    // Double-click word selection on "third"
    copied = '';
    emit(frameLs, 'pointerdown', { isPrimary: true, button: 0, detail: 2, altKey: false, clientX: 15, clientY: 50, preventDefault() {} });
    assert.strictEqual(sel.selectedText(), 'third');
    assert.strictEqual(copied, 'third');

    // Triple-click line selection on row 2
    copied = '';
    emit(frameLs, 'pointerdown', { isPrimary: true, button: 0, detail: 3, altKey: false, clientX: 15, clientY: 50, preventDefault() {} });
    assert.strictEqual(sel.selectedText(), 'third line here');
    assert.strictEqual(copied, 'third line here');

    // Single click without drag clears selection.
    emit(frameLs, 'pointerdown', { isPrimary: true, button: 0, detail: 1, altKey: false, clientX: 5, clientY: 10, preventDefault() {} });
    emit(winLs, 'pointerup', { clientX: 6, clientY: 10 });
    assert.strictEqual(sel.hasSelection(), false);

    sel.dispose();
    delete globalThis.window;
    if (origNav) Object.defineProperty(globalThis, 'navigator', origNav);
    else delete globalThis.navigator;
}

// --- 2. Frame-targeted search active-span expansion + onsets ---
{
    const swSrc = fs.readFileSync(__dirname + '/search_dedup.js', 'utf8') + '\n' + fs.readFileSync(__dirname + '/search_worker.js', 'utf8');
    const self = {}, posted = [];
    let chan;
    class Chan extends require('node:worker_threads').MessageChannel { constructor() { super(); chan = this; } }
    vm.runInNewContext(swSrc + '\nthSearchWorker()', {
        self, TextDecoder, TextEncoder, atob, MessageChannel: Chan,
        fzstd: require('./fzstd.js'),
        postMessage: (v) => posted.push(v),
    });
    const BEAT = 62500000;
    const snap = {
        sessionGen: 1,
        endNs: 10 * BEAT,
        activeBeats: [1, 2, 3, 7, 8, 10],
        lines: [],
        spatial: [
            { text: 'alpha token', startAt: 1 * BEAT, at: 3 * BEAT, endAt: 3 * BEAT, line: 0 },
            { text: 'beta other', startAt: 4 * BEAT, at: 4 * BEAT, endAt: 5 * BEAT, line: 1 },
            { text: 'alpha again', startAt: 7 * BEAT, at: 8 * BEAT, endAt: 8 * BEAT, line: 0 },
        ],
    };
    self.onmessage({
        data: {
            generation: 1, height: 20, query: 'alpha',
            scope: { start: 0, end: 10 * BEAT, center: 0 },
            source: { liveSnapshot: snap },
        },
    });
    chan.port1.close();
    chan.port2.close();
    const res = posted[posted.length - 1];
    assert.strictEqual(res.done, true);
    assert.deepStrictEqual(Array.from(res.frames, f => f.at / BEAT), [1, 2, 3, 7, 8]);
    assert.deepStrictEqual(Array.from(res.onsets), [0, 3]);
}

// --- 3. search.js stepPlay skips non-matching gaps in 0ms and loops ---
{
    const searchSrc = fs.readFileSync(__dirname + '/search.js', 'utf8');
    const swSrc = fs.readFileSync(__dirname + '/search_worker.js', 'utf8');
    const mk = () => ({
        hidden: false, value: '', textContent: '', lastChild: { data: '' },
        disabled: false, dataset: {},
        append() {}, addEventListener() {}, focus() {}, setSelectionRange() {},
        querySelector() { return mk(); },
        click() {},
    });
    const uiMap = {};
    const uiRoot = {
        dataset: {},
        addEventListener() {},
        focus() {},
        querySelector(s) { return (uiMap[s] ||= mk()); },
    };
    const host = { append(el) { uiRoot._ui = el; } };
    const stage = { parentElement: host };
    let workerInstance = null;
    class FakeWorker {
        constructor() { workerInstance = this; }
        postMessage(d) {
            this.onmessage?.({
                data: {
                    generation: d.generation, sessionGen: 0, done: true,
                    frames: [{ at: 1 * 62500000 }, { at: 2 * 62500000 }, { at: 20 * 62500000 }],
                    onsets: [0, 2],
                },
            });
        }
        terminate() {}
    }
    const sandbox = {
        console,
        document: { currentScript: { textContent: '/* end worker */' }, createElement: () => {
            const el = mk();
            const kids = {};
            el.querySelector = (s) => (kids[s] ||= mk());
            return el;
        } },
        URL: { createObjectURL: () => 'blob:x', revokeObjectURL() {} },
        Blob: class {},
        Worker: FakeWorker,
        Math, Number, Array, Boolean, Error,
    };
    vm.runInNewContext(swSrc + '\n' + searchSrc, sandbox);
    const jumped = [];
    const srch = sandbox.thSearch(uiRoot, stage, mk(), () => ({ at: 0, start: 0, end: 30, smooth: false, liveSnapshot: () => null }), () => {}, (t) => jumped.push(t), (e) => { throw e; });
    srch.action({ action: 'search-open' });
    srch.action({ action: 'search-type', text: 'alpha' });
    assert.strictEqual(jumped[0], 0.0625, 'typing must jump to first matching frame');
    assert.strictEqual(srch.needle(), 'alpha');
    assert.strictEqual(srch.matchFrames().length, 3);
    const s1 = srch.stepPlay(0.0625, 0.0625, 1);
    assert.strictEqual(s1.sec, 0.125); // beat 1 -> beat 2
    const s2 = srch.stepPlay(0.125, 0.0625, 1);
    assert.strictEqual(s2.sec, 1.25); // beat 2 -> beat 20 (instant 0ms gap skip!)
    const s3 = srch.stepPlay(1.25, 0.0625, 1);
    assert.strictEqual(s3.sec, 0.0625); // beat 20 -> wraps back to beat 1!
}

console.log('check_selection: PASS');
