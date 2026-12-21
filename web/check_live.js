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
assert.deepStrictEqual(
    Array.from(pkt),
    [0x30, 0x08, 0x01, 0x00, 0x00, 0x88, 0x0a, 0x00, 0x06, 0x00],
    'exact left-press UP_MOUSE vector mismatch'
);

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

// Asymmetric subcell Q4 (high nibble = X, low nibble = Y), middle/right buttons, drag, and 4 wheel directions.
liveSource.f.mouseMode = 0x0a; // ?1002h | ?1006h
liveSource.f.extra[5] = 1 << 3;
frame.dispatch('mousedown', { clientX: 109, clientY: 122, button: 1, preventDefault: () => {} });
const midPress = Array.from(inputs[inputs.length - 1].pkt);
assert.strictEqual(midPress[2], 1, 'Middle press kind');
assert.strictEqual(midPress[3], 1, 'Middle button');
assert.strictEqual(midPress[5], 0xe1, 'Asymmetric Q4 must pack fx=14 high, fy=1 low');
sandbox.window.dispatch('mousemove', { clientX: 119, clientY: 122 });
const dragPkt = Array.from(inputs[inputs.length - 1].pkt);
assert.strictEqual(dragPkt[2], 0, 'Drag kind must be 0 (Move)');
assert.strictEqual(dragPkt[3], 1, 'Drag must carry held middle button=1');
sandbox.window.dispatch('mouseup', { clientX: 119, clientY: 122, button: 1 });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 2, 'Middle release kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 1, 'Middle release button');

frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 2, preventDefault: () => {} });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 1, 'Right press kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 2, 'Right button');
sandbox.window.dispatch('mouseup', { clientX: 105, clientY: 130, button: 2 });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 2, 'Right release kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 2, 'Right release button');

const wheels = [
    [{ deltaY: -10 }, 3],
    [{ deltaY: 10 }, 4],
    [{ deltaX: -10 }, 5],
    [{ deltaX: 10 }, 6],
];
for (const [ev, wantKind] of wheels) {
    frame.dispatch('wheel', { clientX: 105, clientY: 130, ...ev, preventDefault: () => {}, stopImmediatePropagation: () => {} });
    const wp = inputs[inputs.length - 1].pkt;
    assert.strictEqual(wp[2], wantKind, `wheel kind ${wantKind}`);
    assert.strictEqual(wp[3], 3, 'wheel button must be 3 (None)');
}

// Coordinates > 255 encode as little-endian u16 (col=300=0x012c, row=270=0x010e).
const wideRoot = makeEl('div');
const wideFrame = makeEl('div');
wideFrame.getBoundingClientRect = () => ({ left: 0, top: 0, width: 4000, height: 3000 });
const wideSource = { f: { rows: 300, cols: 400, active: 0, s: [[], []], extra: [0,0,0,0,0,0], mouseMode: 0x09 } };
const wideInputs = [];
sandbox.thStream.createClient = () => ({ source: wideSource, mouseReporting: () => true, feed: () => [] });
const wideSession = sandbox.thLive(
    {
        root: wideRoot, frame: wideFrame, crt: { on: false },
        hooks: { currentFrame: () => ({ rows: 300, cols: 400 }), setLiveSource: () => {}, renderLive: () => {} },
    },
    { protocol: 'pinot', onInput: (p) => wideInputs.push(p) },
    () => {}
);
wideFrame.dispatch('mousedown', { clientX: 3005, clientY: 2705, button: 0, preventDefault: () => {} });
assert.deepStrictEqual(
    Array.from(wideInputs[wideInputs.length - 1].slice(6, 10)),
    [0x2c, 0x01, 0x0e, 0x01],
    'col/row > 255 must encode as LE u16'
);
wideSession.detach();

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
