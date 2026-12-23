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
    const out = [0x09, 0x00, headCount & 0x7f, t.length, 0x00, 4, 0, 20, 0, 0, 0, 0x00, 0x00, 0x00];
    out.push(0x00, t.length, 0x01, 0x01, 0x01, (t.length << 2) | 0x01, ...t);
    return Uint8Array.from(out);
}

function makeAppendBeatBytes(lineText) {
    const t = new TextEncoder().encode(lineText);
    return Uint8Array.from([0, 1, t.length, 0x01, 0x01, 0x01, (t.length << 2) | 0x01, ...t]);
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
    for (const f of ['pinot_cells.js', 'pinot_codec.js', 'pinot_wire.js', 'pinot_step.js', 'search_dedup.js', 'pinot_reader.js', 'live.js', 'player_crt.js', 'player.js']) {
        vm.runInContext(fs.readFileSync(__dirname + '/' + f, 'utf8'), sandbox, { filename: f });
    }
    const deliver = (bytes) => {
        const ab = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        mockWs.onmessage({ data: ab });
    };
    return { root, stage, size, sent, drawn, deliver, getWs: () => mockWs, resizeObs: () => resizeObsCb && resizeObsCb() };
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
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE, 160 * 64, 1, new Uint8Array(0), makeAppendBeatBytes('NEW_LIVE')));
    p.size.dispatch('change', {});
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'OLD_PREVIEW', 'live beat while detached replaced SeekPreview draw');

    // Clicking Go LIVE restores live baseline and draws LIVE_RESYNC.
    const liveBtn = p.root.children.find((c) => c.dataset && c.dataset.pinotLive === '1');
    assert(liveBtn, 'missing Go LIVE button');
    liveBtn.click();
    p.deliver(encodeTimedFrame(TIMED_KIND.LIVE_RESYNC, 160 * 64, 1, new Uint8Array(0), makeKfBytes('NEW_LIVE', 1)));
    assert.strictEqual(p.drawn[p.drawn.length - 1], 'NEW_LIVE', 'Go LIVE did not draw live baseline');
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

console.log('check_player_live: PASS');
