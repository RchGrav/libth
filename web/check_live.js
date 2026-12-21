// Verifies web/live.js hidden <textarea> IME bridge, ● LIVE playhead split,
// 3D/lens/CRT (col, row, subcellQ4) raycasting, 10B UP_MOUSE (0x30) framing,
// and terminal-owned mouse/wheel non-interception when !mouseReporting().
'use strict';
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

function makeEl(tag) {
    const listeners = new Map(), attrs = new Map(), children = [];
    return {
        tag, dataset: {}, style: {}, value: '', textContent: '', children,
        setAttribute: (k, v) => attrs.set(k, v),
        getAttribute: (k) => attrs.get(k),
        getBoundingClientRect: () => ({ left: 0, top: 0, width: 800, height: 480 }),
        appendChild: (c) => children.push(c),
        remove: () => {},
        focus: () => {},
        addEventListener: (ev, fn) => {
            if (!listeners.has(ev)) listeners.set(ev, []);
            listeners.get(ev).push(fn);
        },
        removeEventListener: (ev, fn) => {
            const list = listeners.get(ev);
            if (!list) return;
            const i = list.indexOf(fn);
            if (i >= 0) list.splice(i, 1);
        },
        dispatch: (ev, obj) => {
            for (const fn of (listeners.get(ev) || [])) fn(obj || {});
        },
    };
}

let rendered = 0, snapped = 0, mouseModeOn = false;
const inputs = [];
const sandbox = {
    fzstd: { decompress: (b) => b },
    thStream: {
        createClient: () => ({
            source: { f: { rows: 24, cols: 80, active: 0, s: [[], []], extra: [0,0,0,0,0,0] } },
            mouseReporting: () => mouseModeOn,
            feed: () => [],
        }),
        createMouseLink: () => ({
            hasPending: () => false,
            flushPacket: () => null,
            push: () => false,
        }),
        encodeClientHello: () => new Uint8Array([1]),
        encodeKeyInput: (k) => ({ kind: 'key', k }),
        encodePasteInput: (t) => ({ kind: 'paste', t }),
        encodeResizeInput: (r, c) => ({ kind: 'resize', r, c }),
        encodeRawInput: (raw) => ({ kind: 'raw', raw }),
    },
    document: { body: makeEl('body'), createElement: makeEl },
    window: makeEl('window'),
    requestAnimationFrame: (fn) => { fn(); return 1; },
    cancelAnimationFrame: () => {},
    setTimeout,
    clearTimeout,
};
vm.createContext(sandbox);
vm.runInContext(fs.readFileSync(__dirname + '/live.js', 'utf8'), sandbox);

const root = makeEl('div');
const frame = makeEl('div');
const crt = { on: true, screenUv: (nx, ny) => [nx, ny] };
const session = sandbox.thLive(
    {
        root, frame, crt,
        hooks: {
            currentFrame: () => ({ rows: 24, cols: 80 }),
            setLiveSource: () => {},
            renderLive: () => { rendered += 1; },
        },
    },
    {
        protocol: 'pinot',
        onInput: (pkt, meta) => inputs.push({ pkt, meta }),
        onLiveSnap: () => { snapped += 1; },
    },
    () => {}
);

assert(session.ime && session.ime.dataset.pinotIme === '1', 'hidden textarea IME missing');
assert(session.liveButton && session.liveButton.dataset.liveState === 'live', 'live button missing');

session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1);

// Verify subcellQ4 raycasting (nx=0.125 -> col 10.0, ny=0.25 -> row 6.0; mid-cell offset -> non-zero q4).
const pos = session.cellFromPointer({ clientX: 105, clientY: 130 });
assert.strictEqual(pos.col, 10);
assert.strictEqual(pos.row, 6);
assert.strictEqual(pos.subcellQ4, (8 << 4) | 8);

// Terminal-owned default when !mouseReporting(): wheel MUST NOT call preventDefault() or emit packet.
let prevented = false;
const preCount = inputs.length;
frame.dispatch('wheel', { clientX: 105, clientY: 130, deltaY: -10, preventDefault: () => { prevented = true; }, stopImmediatePropagation: () => {} });
assert.strictEqual(prevented, false, 'wheel stolen while !mouseReporting()');
assert.strictEqual(inputs.length, preCount, 'wheel leaked to PTY while !mouseReporting()');

// When mouseReporting() IS active, UP_MOUSE encodes as exact 10B (0x30, 8, ... with subcellQ4).
mouseModeOn = true;
frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 0, preventDefault: () => {} });
const pkt = inputs[inputs.length - 1].pkt;
assert.strictEqual(pkt.length, 10);
assert.strictEqual(pkt[0], 0x30);
assert.strictEqual(pkt[1], 8);
assert.strictEqual(pkt[5], pos.subcellQ4);
assert.strictEqual(pkt[6], 10);
assert.strictEqual(pkt[8], 6);

session.detachLive();
assert.strictEqual(session.isLive(), false);
session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1);
session.ime.dispatch('compositionend', { data: '日本語' });
assert.strictEqual(session.isLive(), true);
assert.strictEqual(snapped, 1);
assert.strictEqual(inputs[inputs.length - 1].meta.text, '日本語');

session.detach();
console.log('check_live: PASS');
