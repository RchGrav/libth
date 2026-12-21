// Verifies web/lens.js 2D drag-pan, clamping, recenter, zoom settle, and
// crisp zoomed backing pixel resolution clamped <= 4096px.
'use strict';
const assert = require('assert');
const thLens = require('./lens.js');
const { thZoomedRatio, TH_MAX_BACKING_PX } = require('./canvas_draw.js');
const { thBox } = require('./controls.js');

const listeners = {};
let captures = 0;
const port = {
    style: {},
    getBoundingClientRect: () => ({ left: 0, top: 0, x: 0, y: 0, width: 1000, height: 600 }),
    addEventListener(ev, fn) { (listeners[ev] ||= []).push(fn); },
    setPointerCapture() { captures++; },
};
const stage = { parentElement: port, style: {} };
const slider = { value: '0', setAttribute(k, v) { this[k] = v; } };
const key = { title: '', setAttribute(k, v) { this[k] = v; } };
const root = {
    dataset: {},
    hasAttribute: () => false,
    querySelector(sel) {
        if (sel === '[data-zoom]') return slider;
        if (sel === '[data-fit-toggle]') return key;
        return null;
    },
};

let settles = 0;
const lens = thLens(root, stage, () => { settles++; });
assert.strictEqual(lens.isZoomedOrPanned(), false);

// Zoom to 2x (zoom = 1) anchored at center: settles immediately when duration == 0.
lens.set(1, 0, { clientX: 500, clientY: 300 });
assert.strictEqual(lens.zoom, 1);
assert.strictEqual(lens.scale, 2);
assert.strictEqual(lens.isZoomedOrPanned(), true);
assert(settles >= 1, 'onSettle must fire on zoom settle');
assert(key.title.includes('Reset'), key.title);

// 2D pan moves both axes and clamps cleanly within viewport bounds.
lens.panBy(200, -150);
assert(Math.abs(lens.x - 0.2) < 1e-9, `expected x=0.2 got ${lens.x}`);
assert(Math.abs(lens.y + 0.25) < 1e-9, `expected y=-0.25 got ${lens.y}`);
lens.panBy(99999, -99999);
assert(lens.x <= 1.15 + 1e-9 && lens.y >= -1.15 - 1e-9, `unclamped pan: ${lens.x},${lens.y}`);

// Recenter returns (x, y) to (0, 0) without clearing zoom.
lens.recenter(0);
assert.strictEqual(lens.x, 0);
assert.strictEqual(lens.y, 0);
assert.strictEqual(lens.zoom, 1);

// Reset via pointer dblclick restores zoom=0 and pan=(0,0).
lens.panBy(100, 100);
for (const fn of listeners.dblclick || []) {
    fn({ target: { closest: () => null }, preventDefault() {} });
}
assert.strictEqual(lens.zoom, 0);
assert.strictEqual(lens.x, 0);
assert.strictEqual(lens.y, 0);
assert.strictEqual(lens.isZoomedOrPanned(), false);

// Crisp backing ratio scales with DPR * max(1, lens.scale) and clamps <= 4096px.
assert.strictEqual(TH_MAX_BACKING_PX, 4096);
assert.strictEqual(thZoomedRatio(1, 1, 1200, 800), 1);
assert.strictEqual(thZoomedRatio(2, 2, 800, 600), 4);
const clampedRatio = thZoomedRatio(2, 4, 3840, 2160);
assert(3840 * clampedRatio <= 4096 + 1e-6, `ratio exceeded 4096px: ${clampedRatio}`);
const box = thBox({ width: 3840, height: 2160, fitH: 2160 }, 120, 40, 0.5, Infinity, false, '4:3', 8);
assert(box.pw <= 4096 && box.ph <= 4096, `thBox exceeded 4096px: ${box.pw}x${box.ph}`);

// Verify pointer drag-pan works when zoomed (ignoring UI controls).
lens.set(1, 0, { clientX: 500, clientY: 300 });
const mkEvt = (clientX, clientY, buttons = 1) => ({
    isPrimary: true, button: 0, buttons, pointerId: 1, clientX, clientY, shiftKey: false,
    target: { closest: (s) => (s === '[data-frame]' ? {} : null) },
});
for (const fn of listeners.pointerdown || []) fn(mkEvt(400, 300));
for (const fn of listeners.pointermove || []) fn(mkEvt(480, 240));
for (const fn of listeners.pointerup || []) fn(mkEvt(480, 240, 0));
assert(lens.x > 0 && lens.y < 0, `expected 2D drag pan, got ${lens.x},${lens.y}`);

// Verify claimed bezel/edge/stand drags do not trigger pan or steal pointer capture while zoomed.
const prevX = lens.x, prevY = lens.y, prevCaptures = captures;
const claimedEvt = (clientX, clientY, buttons = 1) => ({
    ...mkEvt(clientX, clientY, buttons), _thClaimed: true,
});
for (const fn of listeners.pointerdown || []) fn(claimedEvt(400, 300));
for (const fn of listeners.pointermove || []) fn(claimedEvt(520, 420));
for (const fn of listeners.pointerup || []) fn(claimedEvt(520, 420, 0));
assert.strictEqual(lens.x, prevX, 'claimed drag must not pan X');
assert.strictEqual(lens.y, prevY, 'claimed drag must not pan Y');
assert.strictEqual(captures, prevCaptures, 'claimed drag must not steal pointer capture');

console.log('check_lens: PASS');
