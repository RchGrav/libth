// Verifies web/live.js hidden <textarea> IME bridge and ● LIVE playhead split.
'use strict';
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

function makeEl(tag) {
    const listeners = new Map();
    const attrs = new Map();
    const children = [];
    return {
        tag,
        dataset: {},
        style: {},
        value: '',
        textContent: '',
        children,
        setAttribute: (k, v) => attrs.set(k, v),
        getAttribute: (k) => attrs.get(k),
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

let rendered = 0;
let snapped = 0;
const inputs = [];
const sandbox = {
    fzstd: { decompress: (b) => b },
    thStream: {
        createClient: () => ({
            source: { f: { rows: 24, cols: 80, active: 0, s: [[], []] } },
            mouseReporting: () => false,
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
const session = sandbox.thLive(
    {
        root,
        frame,
        hooks: {
            currentFrame: () => ({ rows: 24, cols: 80 }),
            setLiveSource: () => {},
            renderLive: () => { rendered += 1; },
        },
        crt: null,
    },
    {
        onInput: (pkt, meta) => inputs.push({ pkt, meta }),
        onLiveSnap: () => { snapped += 1; },
    },
    () => {}
);

assert(session.ime && session.ime.dataset.pinotIme === '1', 'hidden textarea IME missing');
assert(session.liveButton && session.liveButton.dataset.liveState === 'live', 'live button missing');

session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1);

session.detachLive();
assert.strictEqual(session.isLive(), false);
assert.strictEqual(session.liveButton.dataset.liveState, 'history');
session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1, 'detached camera must not overwrite rendered frame');

// IME compositionend snaps back to live and emits text.
session.ime.dispatch('compositionend', { data: '日本語' });
assert.strictEqual(session.isLive(), true);
assert.strictEqual(snapped, 1);
assert.strictEqual(inputs[inputs.length - 1].meta.text, '日本語');

session.detach();
console.log('check_live: PASS');
