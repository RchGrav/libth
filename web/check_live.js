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
const liveSource = { f: { rows: 24, cols: 80, active: 0, s: [[], []], extra: [0,0,0,0,0,0], mouseMode: 0 } };
const inputs = [];
const sandbox = {
    fzstd: { decompress: (b) => b },
    thStream: {
        createClient: () => ({
            source: liveSource,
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

// When ?1006h ONLY is active (mouseMode = 0x08), reporting is still OFF: must NOT steal mousedown or wheel.
liveSource.f.mouseMode = 0x08;
mouseModeOn = true; // even if fallback flag were set, pinot mouseMode & 0x07 === 0 gates reporting
let sgrPrevented = false;
const sgrPre = inputs.length;
frame.dispatch('wheel', { clientX: 105, clientY: 130, deltaY: -10, preventDefault: () => { sgrPrevented = true; }, stopImmediatePropagation: () => {} });
frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 0, preventDefault: () => { sgrPrevented = true; } });
assert.strictEqual(sgrPrevented, false, '?1006h-only must not steal wheel or mousedown');
assert.strictEqual(inputs.length, sgrPre, '?1006h-only must not emit mouse packets');

// Local selection drag retains ownership even if child enables ?1002h + ?1006h mid-drag.
liveSource.f.mouseMode = 0x0a;
liveSource.f.extra[5] = 2 << 3;
sandbox.window.dispatch('mousemove', { clientX: 125, clientY: 130 });
frame.dispatch('wheel', { clientX: 125, clientY: 130, deltaY: 10, preventDefault: () => { sgrPrevented = true; }, stopImmediatePropagation: () => {} });
sandbox.window.dispatch('mouseup', { clientX: 125, clientY: 130, button: 0 });
assert.strictEqual(sgrPrevented, false, 'local drag must keep wheel local when child enables mouse mid-drag');
assert.strictEqual(inputs.length, sgrPre, 'local drag must not leak move/release to child');

// When mouseReporting() IS active (?1000h | ?1006h = 0x09), UP_MOUSE encodes exact deployed wire layout:
// [0x30, 8, kind(0=Move,1=Press,2=Release), button(0=L,1=M,2=R,3=None), mods, subcellQ4, col:u16LE, row:u16LE].
liveSource.f.mouseMode = 0x09;
liveSource.f.extra[5] = 1 << 3;
frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 0, preventDefault: () => {} });
const pkt = inputs[inputs.length - 1].pkt;
assert.strictEqual(pkt.length, 10);
assert.strictEqual(pkt[0], 0x30);
assert.strictEqual(pkt[1], 8);
assert.strictEqual(pkt[2], 1, 'Press kind must be 1');
assert.strictEqual(pkt[3], 0, 'Left button must be 0');
assert.strictEqual(pkt[5], pos.subcellQ4);
assert.strictEqual(pkt[6], 10);
assert.strictEqual(pkt[8], 6);

// Child disables reporting mid-drag: paired Release MUST still be emitted!
liveSource.f.mouseMode = 0x00;
mouseModeOn = false;
sandbox.window.dispatch('mouseup', { clientX: 125, clientY: 130, button: 0 });
const rel = inputs[inputs.length - 1].pkt;
assert.strictEqual(rel[2], 2, 'Release kind must be 2');
assert.strictEqual(rel[3], 0, 'Left release button must be 0');

// Free move encodes kind=0, button=3 (None).
liveSource.f.mouseMode = 0x0c; // ?1003h | ?1006h
liveSource.f.extra[5] = 2 << 3;
sandbox.window.dispatch('mousemove', { clientX: 105, clientY: 130 });
const mov = inputs[inputs.length - 1].pkt;
assert.strictEqual(mov[2], 0, 'Move kind must be 0');
assert.strictEqual(mov[3], 3, 'Unpressed Move button must be 3 (None)');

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
