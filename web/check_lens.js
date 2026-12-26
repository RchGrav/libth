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

// Verify pointer drag-pan: plain left-drag inside [data-frame] yields to terminal
// text selection, while Alt+drag inside [data-frame] and backdrop drag pan 2D.
lens.set(1, 0, { clientX: 500, clientY: 300 });
const mkEvt = (clientX, clientY, buttons = 1, extra = {}) => ({
    isPrimary: true, button: 0, buttons, pointerId: 1, clientX, clientY, shiftKey: false, altKey: false,
    target: { closest: (s) => (s === '[data-frame]' ? {} : null) },
    ...extra,
});
for (const fn of listeners.pointerdown || []) fn(mkEvt(400, 300));
for (const fn of listeners.pointermove || []) fn(mkEvt(480, 240));
for (const fn of listeners.pointerup || []) fn(mkEvt(480, 240, 0));
assert.strictEqual(lens.x, 0, 'plain left-drag inside [data-frame] must yield to text selection');
assert.strictEqual(lens.y, 0, 'plain left-drag inside [data-frame] must yield to text selection');

for (const fn of listeners.pointerdown || []) fn(mkEvt(400, 300, 1, { altKey: true }));
for (const fn of listeners.pointermove || []) fn(mkEvt(480, 240, 1, { altKey: true }));
for (const fn of listeners.pointerup || []) fn(mkEvt(480, 240, 0, { altKey: true }));
assert(lens.x > 0 && lens.y < 0, `expected 2D Alt+drag pan, got ${lens.x},${lens.y}`);

// Verify setBaseScale removes ancestor scale() from stage.style.transform when committed.
lens.setBaseScale(2);
assert.strictEqual(lens.baseScale, 2);
assert(!stage.style.transform.includes('scale('), `expected no ancestor scale at baseScale==scale, got ${stage.style.transform}`);
lens.setBaseScale(1);

// Verify claimed bezel/edge/stand drags do not trigger pan or steal pointer capture while zoomed.
const prevX = lens.x, prevY = lens.y, prevCaptures = captures;
const claimedEvt = (clientX, clientY, buttons = 1) => ({
    ...mkEvt(clientX, clientY, buttons, { altKey: true }), _thClaimed: true,
});
for (const fn of listeners.pointerdown || []) fn(claimedEvt(400, 300));
for (const fn of listeners.pointermove || []) fn(claimedEvt(520, 420));
for (const fn of listeners.pointerup || []) fn(claimedEvt(520, 420, 0));
assert.strictEqual(lens.x, prevX, 'claimed drag must not pan X');
assert.strictEqual(lens.y, prevY, 'claimed drag must not pan Y');
assert.strictEqual(captures, prevCaptures, 'claimed drag must not steal pointer capture');

// Free mouse-wheel zoom: click outside [data-frame] once to arm; zoom-in centers
// [data-frame], zoom-out returns whole monitor ([data-stage]) to center (0, 0).
{
    const wListeners = {};
    const wPort = {
        style: {},
        getBoundingClientRect: () => ({ left: 0, top: 0, x: 0, y: 0, width: 1000, height: 600 }),
        addEventListener(ev, fn) { (wListeners[ev] ||= []).push(fn); },
        setPointerCapture() {},
    };
    const wStage = { parentElement: wPort, style: {} };
    let wLens;
    const frameEl = {
        getBoundingClientRect() {
            const s = wLens ? wLens.scale : 1;
            const cx = 500 + (wLens ? wLens.x : 0) * 1000;
            const cy = 300 + (wLens ? wLens.y : 0) * 600 + s * (-48);
            const w = 420 * s, h = 315 * s;
            return { left: cx - w / 2, top: cy - h / 2, width: w, height: h };
        },
    };
    const wRoot = {
        dataset: { viewMode: 'monitor' },
        hasAttribute: () => false,
        addEventListener(ev, fn) { (wListeners[ev] ||= []).push(fn); },
        querySelector(sel) {
            if (sel === '[data-zoom]') return { value: '0', setAttribute() {} };
            if (sel === '[data-fit-toggle]') return { title: '', setAttribute() {} };
            if (sel === '[data-frame]') return frameEl;
            return null;
        },
    };
    wLens = thLens(wRoot, wStage, () => {});
    const emit = (ev, payload) => { for (const fn of wListeners[ev] || []) fn(payload); };
    const mkWheel = (deltaY, deltaMode = 0) => {
        const ev = { deltaY, deltaMode, prevented: false, target: { closest: () => null },
            preventDefault() { this.prevented = true; }, stopImmediatePropagation() {}, stopPropagation() {} };
        emit('wheel', ev);
        return ev;
    };
    const clickAt = (x0, y0, x1, y1, inFrame, claimed = false) => {
        const target = { closest: (s) => (inFrame && s === '[data-frame]' ? {} : null) };
        emit('pointerdown', { isPrimary: true, button: 0, pointerId: 7, clientX: x0, clientY: y0, _thClaimed: claimed, target });
        emit('pointerup', { isPrimary: true, button: 0, pointerId: 7, clientX: x1, clientY: y1, target });
    };

    // Wheel before clicking outside [data-frame] must not hijack scrollback.
    assert.strictEqual(wLens.wheelZoom, false);
    const w0 = mkWheel(-120);
    assert.strictEqual(w0.prevented, false);
    assert.strictEqual(wLens.zoom, 0);

    // Clicking inside [data-frame] keeps wheelZoom off.
    clickAt(500, 260, 500, 260, true);
    assert.strictEqual(wLens.wheelZoom, false);

    // Clicking outside [data-frame] (even when claimed by bezel/housing) enables free wheel zoom.
    clickAt(120, 120, 121, 120, false, true);
    assert.strictEqual(wLens.wheelZoom, true);

    // Dragging >= 5px inside [data-frame] must not disarm wheelZoom.
    clickAt(500, 260, 510, 260, true);
    assert.strictEqual(wLens.wheelZoom, true);

    // Zooming in past ramp keeps [data-frame] centered at y=300 up to zoom=2 (4x).
    let lastW;
    for (let i = 0; i < 12; i++) lastW = mkWheel(-120);
    assert.strictEqual(lastW.prevented, true);
    assert(wLens.zoom > 0.9 && wLens.y > 0, `expected zoomed-in screen centering, got z=${wLens.zoom}, y=${wLens.y}`);
    const screenCy = 300 + wLens.y * 600 + wLens.scale * (-48);
    assert(Math.abs(screenCy - 300) < 1e-4, `screen center drifted: ${screenCy}`);
    for (let i = 0; i < 10; i++) mkWheel(-120);
    assert.strictEqual(wLens.zoom, 2);
    const screenCyMax = 300 + wLens.y * 600 + wLens.scale * (-48);
    assert(Math.abs(screenCyMax - 300) < 1e-4, `screen center drifted at max zoom: ${screenCyMax}`);

    // Zooming out to zoom <= 0 returns pan to (0, 0), keeping whole monitor centered.
    for (let i = 0; i < 14; i++) mkWheel(120);
    assert(wLens.zoom <= 0 && wLens.zoom > -1, `expected zoom in (-1, 0], got ${wLens.zoom}`);
    assert(Math.abs(wLens.x) < 1e-9 && Math.abs(wLens.y) < 1e-9, `expected centered monitor, got ${wLens.x},${wLens.y}`);
    for (let i = 0; i < 10; i++) mkWheel(120);
    assert.strictEqual(wLens.zoom, -1);
    assert.strictEqual(wLens.x, 0);
    assert.strictEqual(wLens.y, 0);

    // Clicking back inside [data-frame] returns wheel control to the terminal.
    clickAt(500, 300, 500, 300, true);
    assert.strictEqual(wLens.wheelZoom, false);
    const wOff = mkWheel(-120);
    assert.strictEqual(wOff.prevented, false);
    assert.strictEqual(wLens.zoom, -1);
}

console.log('check_lens: PASS');
