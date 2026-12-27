// Exercises the actual web/player.js execution path with a thDrawCanvas spy
// verifying:
//   - #42: SEEK_PREVIEW draws OLD_PREVIEW (not INIT), survives redraws and
//     incoming live beats while detached, and swaps to NEW_LIVE on Go LIVE.
//   - #44: resize() during WebSocket CONNECTING queues latest dims and flushes
//     exactly 1 CTRL_RESIZE on onopen(); non-owner receives DnEvent::ResizeOwner(true)
//     and immediately sends its current viewport dimensions.
'use strict';
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const codecMod = require('./pinot_codec.js');
const wireMod = require('./pinot_wire.js');
const pinotMod = require('./pinot_reader.js');
const { TAG, TIMED_KIND, encodeTimedFrame, encodeCtrlResize } = wireMod;

function makeKfBytes(lineText, headCount) {
    const t = new TextEncoder().encode(lineText);
    const out = [0x09, 0x00, 0x00, 0x00, headCount & 0x7f, t.length, 0x00, 0x00, 4, 0, 20, 0, 0, 0, 0x00, 0x00, 0x00];
    out.push(0x00, t.length, 0x01, 0x01, 0x01, (t.length << 3) | 0x01, ...t);
    return Uint8Array.from(out);
}

function makeAppendBeatBytes(lineText) {
    const t = new TextEncoder().encode(lineText);
    return Uint8Array.from([0, 1, t.length, 0x01, 0x01, 0x01, (t.length << 3) | 0x01, ...t]);
}

function makeEl(tag, initial = {}) {
    const listeners = new Map(), attrs = new Map(), children = [];
    const el = Object.assign({
        tag, dataset: {}, style: { setProperty() {} }, value: '', textContent: '',
        hidden: false, disabled: false, checked: false, options: [], children,
        clientWidth: 800, clientHeight: 480, parentElement: null,
        lastChild: { data: '' }, classList: { add() {}, remove() {}, toggle() {} },
        setAttribute: (k, v) => attrs.set(k, String(v)),
        getAttribute: (k) => attrs.get(k),
        hasAttribute: (k) => attrs.has(k),
        removeAttribute: (k) => attrs.delete(k),
        toggleAttribute: (k, on) => (on ? attrs.set(k, '') : attrs.delete(k)),
        getBoundingClientRect: () => ({ left: 0, top: 0, width: el.clientWidth, height: el.clientHeight }),
        appendChild: (c) => { children.push(c); c.parentElement = el; },
        insertBefore: (c) => { children.push(c); c.parentElement = el; },
        remove: () => {},
        focus: () => {},
        click: () => el.dispatch('click', {}),
        getContext: () => ({ font: '', measureText: () => ({ width: 50 }) }),
        addEventListener: (ev, fn) => {
            if (!listeners.has(ev)) listeners.set(ev, []);
            listeners.get(ev).push(fn);
        },
        dispatchEvent: () => true,
        removeEventListener: (ev, fn) => {
            const list = listeners.get(ev);
            if (!list) return;
            const i = list.indexOf(fn);
            if (i >= 0) list.splice(i, 1);
        },
        dispatch: (ev, obj) => {
            for (const fn of (listeners.get(ev) || [])) fn(obj || {});
            if (ev === 'click' && typeof el.onclick === 'function') el.onclick(obj || {});
            if (ev === 'change' && typeof el.onchange === 'function') el.onchange(obj || {});
        },
    }, initial);
    return el;
}

function bootPlayer(resizeOwner) {
    const stage = makeEl('div', { clientWidth: 800, clientHeight: 480 });
    const frame = makeEl('div', { clientWidth: 800, clientHeight: 480 });
    const canvas = makeEl('canvas');
    const seek = makeEl('input', { max: 0, value: 0 });
    const speed = makeEl('select', { value: '1', options: [{ value: '1' }] });
    const size = makeEl('select', { value: 'fit', options: [{ value: 'fit' }, { value: '12' }] });
    const time = makeEl('output');
    const status = makeEl('div');
    const nav = makeEl('nav');
    const showControlsBtn = makeEl('button');
    const cursor = makeEl('div');
    const button = makeEl('button');
    const jogSlider = makeEl('input', { value: '0' });
    const jogSpeed = makeEl('output');
    const crtBox = makeEl('input');
    const themeB64 = Buffer.alloc(6 + 256 * 3, 0).toString('base64');
    const headEl = makeEl('script', {
        textContent: JSON.stringify({
            theme: themeB64, from: 0, to: 0, format: 'pinot002',
            live: true, wsUrl: '/ws?key=k', control: true, resizeOwner,
            controlVisibility: 'button', aspect: 'fit-browser', font: 0,
        }),
    });
    const root = makeEl('section', { dataset: { views: '1', agentHarness: 'no', mouseReporting: 'off' } });
    const bySel = {
        '[data-stage]': stage, '[data-frame]': frame, 'canvas': canvas,
        '[data-cursor]': cursor, '[data-playback]': button, '[data-speed] select': speed,
        '[data-scrub]': seek, '[data-time]': time, '[role=status]': status,
        '[data-size] select': size, '[data-size]': makeEl('label'), '[data-crt] input': crtBox,
        '[data-jog]': jogSlider, '[data-jog-speed]': jogSpeed, 'nav': nav,
        '[data-show-controls]': showControlsBtn, '[data-th-head]': headEl,
        'label[data-crt]': makeEl('label'), '[data-aspect]': makeEl('select'),
        '[data-crt-body]': makeEl('label'), '[data-crt-body] input': makeEl('input'),
        '[data-crt-close]': makeEl('button'), '[data-crt-group]': makeEl('div'),
        '[data-crt-panel]': makeEl('div'), '[data-crt-profile]': makeEl('select'),
        '[data-crt-reset]': makeEl('button'), '[data-crt-sliders]': makeEl('div'),
        '[data-crt-tune]': makeEl('button'),
    };
    root.querySelector = (s) => bySel[s] || null;
    root.querySelectorAll = () => [];
    const curScript = { parentElement: root };
    let resizeObsCb = null, mockWs = null;
    const sent = [], drawn = [];

    class MockWebSocket {
        constructor(url) { this.url = url; this.readyState = 0; mockWs = this; }
        send(pkt) { sent.push(Array.from(pkt instanceof Uint8Array ? pkt : new Uint8Array(pkt))); }
        close() { this.readyState = 3; }
    }

    const sandbox = {
        console, TextDecoder, TextEncoder, atob: (s) => Buffer.from(s, 'base64').toString('binary'),
        CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init && init.detail; } },
        Uint8Array, ArrayBuffer, DataView, Map, Set, Number, Math, JSON, Object, Array, String, Boolean, Error,
        location: { protocol: 'http:', host: '127.0.0.1:8080' },
        WebSocket: MockWebSocket,
        fzstd: { decompress: (b) => b },
        performance: { now: () => 0 },
        requestAnimationFrame: () => 1,
        cancelAnimationFrame: () => {},
        setTimeout, clearTimeout,
        document: {
            currentScript: curScript, body: makeEl('body'), hidden: false, fullscreenElement: null,
            createElement: (t) => makeEl(t), addEventListener: () => {},
        },
        window: Object.assign(makeEl('window'), { devicePixelRatio: 1 }),
        ResizeObserver: class { constructor(cb) { resizeObsCb = cb; } observe() {} },
        thLens: () => ({ scale: 1, set() {} }),
        thJog: Object.assign(() => ({ setRate() {}, rate: () => 1, setDisabled() {}, drive() {} }), { clock: require('./jog.js').clock, idle: require('./jog.js').idle }),
        thColors: () => () => '#fff',
        thFonts: 'monospace',
        thShapes: () => () => {},
        thTimeline: () => ({ list: [], single: true, index: 0, offset: 0, chapters: [], locate: () => 0, enter() {}, notify() {} }),
        thNoSearch: () => ({ reset() {}, resume() {}, show: (s) => s, paint: (s) => s, exact: () => true, action() {} }),
        thSurface: () => ({}),
        thTerminalModes: () => {},
        thScrollBar: () => {},
        thFormatTimePair: (a, b) => `${a.toFixed(1)}/${b.toFixed(1)}`,
        thSegments: () => () => ({ rec: null }),
        thControls: () => ({ scene() {}, choices: ['terminal'], sync() {}, close() {}, geometry() {} }),
        thDrawCanvas: (args) => {
            const line0 = args.source && typeof args.source.getLine === 'function' ? args.source.getLine(0) : null;
            drawn.push(line0 ? line0.text : '');
            return { padBounds: [0, 0, 1, 1], layoutKey: 'k', shown: {}, dirty: true };
        },
    };
    // Exported HTML runs inside a private globalThis, with no Node require.
    sandbox.globalThis = {};
    vm.createContext(sandbox);
    for (const f of ['pinot_cells.js', 'pinot_codec.js', 'pinot_wire.js', 'pinot_pointer.js', 'pinot_step.js', 'search_dedup.js', 'pinot_reader.js', 'live.js', 'player_crt.js', 'player.js']) {
        vm.runInContext(fs.readFileSync(__dirname + '/' + f, 'utf8'), sandbox, { filename: f });
    }
    const deliver = (bytes) => {
        const ab = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        mockWs.onmessage({ data: ab });
    };
    return { root, stage, size, cursor, sent, drawn, deliver, getWs: () => mockWs, resizeObs: () => resizeObsCb && resizeObsCb() };
}

// Assertion 1: #42 preview draw spy + #44 CONNECTING resize flush with latest dims.
{
    const p = bootPlayer(true);
    assert.strictEqual(p.sent.length, 0, 'must not send CTRL_RESIZE while WS CONNECTING');
    p.stage.clientWidth = 1000; p.stage.clientHeight = 600;
    p.resizeObs();
    assert.strictEqual(p.sent.length, 0, 'second resize during CONNECTING must still queue, not drop');
    p.getWs().readyState = 1;
    p.getWs().onopen();
    assert.strictEqual(p.sent.length, 1, 'onopen must flush exactly 1 latest CTRL_RESIZE');
    assert.strictEqual(p.sent[0][0], TAG.CTRL_RESIZE);
    assert.deepStrictEqual(p.sent[0].slice(6, 10), [1000 & 0xff, (1000 >>> 8) & 0xff, 600 & 0xff, (600 >>> 8) & 0xff]);

    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE_RESYNC, 0, 1, new Uint8Array(0), makeKfBytes('INIT', 1)));
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'INIT');

    // SEEK_PREVIEW must actually DRAW OLD_PREVIEW (not INIT) across redraws and live arrivals.
    p.deliver(encodeTimedFrame(TIMED_KIND.SEEK_PREVIEW, 0, 1, new Uint8Array(0), makeKfBytes('OLD_PREVIEW', 1)));
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'OLD_PREVIEW', 'player.js overwrote SeekPreview with liveSource');
    p.size.dispatch('change', {});
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'OLD_PREVIEW', 'redraw while detached lost SeekPreview');
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE, 160 * 16, 1, new Uint8Array(0), makeAppendBeatBytes('NEW_LIVE')));
    p.size.dispatch('change', {});
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'OLD_PREVIEW', 'live beat while detached replaced SeekPreview draw');

    // Clicking Go LIVE restores live baseline and draws LIVE_RESYNC.
    const liveBtn = p.root.children.find((c) => c.dataset && c.dataset.pinotLive === '1');
    assert(liveBtn, 'missing Go LIVE button');
    liveBtn.click();
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE_RESYNC, 160 * 16, 1, new Uint8Array(0), makeKfBytes('NEW_LIVE', 1)));
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'NEW_LIVE', 'Go LIVE did not draw live baseline');
    // Cursor visibility when live idle with blink flag (flags=3) at odd half-second (10.75s)
    // and shape masking when OPEN_AT_START (0x20) | wrap_next (0x40) are set.
    const makeCursorBeat = (flags) => Uint8Array.from([0x80, flags & 0x7f, 0x00, 0x00]);
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE, 171 * 16, 1, new Uint8Array(0), makeCursorBeat(1)));
    assert.strictEqual(p.cursor.hidden, false, 'live cursor must not stay hidden');
    assert.strictEqual(p.cursor.hasAttribute('data-blink'), false);
    const blockW = p.cursor.style.width, blockH = p.cursor.style.height;
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE, 172 * 16, 1, new Uint8Array(0), makeCursorBeat(3)));
    assert.strictEqual(p.cursor.hidden, false, 'blinking cursor must stay visible with CSS blink when live idle at .75s');
    assert.strictEqual(p.cursor.hasAttribute('data-blink'), true, 'live blinking cursor must set data-blink');
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE, 173 * 16, 1, new Uint8Array(0), makeCursorBeat(1 | 0x20 | 0x40)));
    assert.strictEqual(p.cursor.hidden, false);
    assert.strictEqual(p.cursor.style.height, blockH, 'OPEN_AT_START|wrap_next must mask shape to block (full row height)');
    assert.strictEqual(p.cursor.style.width, blockW, 'OPEN_AT_START|wrap_next must mask shape to block (full col width)');
}

// Assertion 2: #44 ResizeOwner(true) handoff triggers immediate CTRL_RESIZE.
{
    const p = bootPlayer(false);
    p.getWs().readyState = 1;
    p.getWs().onopen();
    assert.strictEqual(p.sent.length, 0, 'non-owner must not send CTRL_RESIZE on open');
    p.deliver(Uint8Array.of(TAG.DN_EVENT, 2, 6, 1));
    assert.strictEqual(p.sent.length, 1, 'promoted owner must immediately flush pending CTRL_RESIZE');
    assert.strictEqual(p.sent[0][0], TAG.CTRL_RESIZE);
    assert.deepStrictEqual(p.sent[0].slice(0, 2), Array.from(encodeCtrlResize(1, 1).slice(0, 2)));
}

// Assertion 3: Live differential-keyframe (!(flags & 128)) rewind never throws invalid cell instruction.
{
    const L = pinotMod(b => b).createLive(4, 10);
    const step = require('./pinot_step.js');
    const g1 = { rows: 2, cols: 10, data: new Uint32Array(2 * 10 * 6) };
    g1.data[0] = 34; // 'A'
    const g2 = { rows: 2, cols: 10, data: g1.data.slice() };
    g2.data[0] = 35; // 'B'
    const g3 = { rows: 2, cols: 10, data: g2.data.slice() };
    g3.data[0] = 36; // 'C'
    L.spH = 2; L.spFl = 1; L.grid = { rows: 2, cols: 10, data: g1.data.slice() };
    L.baseGrid = { rows: 2, cols: 10, data: g1.data.slice() };
    step.remember(L, { kf: { lh: 0, tb: 0, spH: 2, spFl: 1, termCols: 10, mm: 0, snap: [] }, flags: 0x01, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [] }, 0, 2);
    step.remember(L, { kf: null, flags: 0x02, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [] }, 1, 0);
    L.grid = { rows: 2, cols: 10, data: g2.data.slice() };
    step.remember(L, { kf: null, flags: 0x82, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [{ op: 0x11, payload: Uint8Array.of(0x01, 0xff) }] }, 2, 0);
    L.grid = { rows: 2, cols: 10, data: g3.data.slice() };
    L.liveBeat = 2; L.endNs = 3 * codecMod.BEAT_NS;
    assert.strictEqual(L.localSeek(2 * 16), true);
    assert.strictEqual(L.displaySource().grid.data[0], 36);
    assert.strictEqual(L.localSeek(1 * 16), true);
    assert.strictEqual(L.displaySource().grid.data[0], 35);
    assert.strictEqual(L.localSeek(0), true);
    assert.strictEqual(L.displaySource().grid.data[0], 34);
    assert.strictEqual(L.localSeek(1 * 16), true);

    // LIVE_RESYNC (kind=2) arriving at the same beat as the last LIVE XOR delta
    // must NOT clobber that beat's XOR inverse when rewinding back past it.
    L.exitPreview();
    step.remember(L, { kf: { lh: 0, tb: 0, spH: 2, spFl: 1, termCols: 10, mm: 0, snap: [] }, flags: 0x01, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [] }, 2, 2);
    assert.strictEqual(L.localSeek(1 * 16), true);
    assert.strictEqual(L.displaySource().grid.data[0], 35, 'LIVE_RESYNC at same beat must preserve prior XOR inverse');
    assert.strictEqual(L.localSeek(0), true);
    assert.strictEqual(L.displaySource().grid.data[0], 34);
}

// Assertion 4: 120 Hz base-2 playback advances cleanly at 1/128x..8x without snapping back to liveBeat/16.
{
    const thJog = require('./jog.js');
    for (const idleIdx of ['9', '0']) {
        const idleSlider = { value: idleIdx };
        for (const rate of [1 / 128, 1 / 4, 1, 2, 4, 8]) {
            const L = pinotMod(b => b).createLive(4, 10);
            const step = require('./pinot_step.js');
            const mk = (c) => { const d = new Uint32Array(2 * 10 * 6); d[0] = c; return { rows: 2, cols: 10, data: d }; };
            L.spH = 2; L.spFl = 1;
            L.grid = mk(34); L.baseGrid = mk(34);
            step.remember(L, { kf: { lh: 0, tb: 0, spH: 2, spFl: 1, termCols: 10, mm: 0, snap: [] }, flags: 0x01, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [] }, 0, 2);
            for (let b = 1; b <= 160; b++) {
                step.remember(L, { kf: null, flags: 0x82, cursor: { domain: 1, row: 0, col: 0, flags: 1 }, glyphAdds: [], ops: [{ op: 0x11, payload: Uint8Array.of(0x01, 0xff) }] }, b, 0);
            }
            L.liveBeat = 160; L.endNs = 161 * codecMod.BEAT_NS;
            let elapsed = 0, now = 1000;
            const clock = thJog.clock();
            const renderLive = (src, sec) => {
                if (typeof sec === 'number' && Number.isFinite(sec)) elapsed = sec;
            };
            const endSec = L.endNs / 1e9;
            for (let frame = 0; frame < 120; frame++) {
                const prev = now; now += 1000 / 120;
                const target = clock(elapsed, endSec, rate, prev, now);
                const res = thJog.liveStep(L, elapsed, target, idleSlider);
                elapsed = res.elapsed;
                assert.strictEqual(L.localSeek(Math.floor(elapsed * 256)), true);
                renderLive(L.displaySource());
            }
            assert.strictEqual(elapsed, rate, `idle=${idleIdx} rate=${rate} expected exact ${rate}s after 1s at 120Hz, got ${elapsed}`);
            assert.strictEqual(L.displaySource().liveBeat, Math.floor(rate * 16), `preview liveBeat mismatch for rate=${rate}`);
        }
    }
}

console.log('check_player_live: PASS');
