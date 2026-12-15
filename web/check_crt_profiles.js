// Verifies web/crt_profiles.js: all 12 era-specific terminal/mainframe/monitor profiles,
// legacy alias mapping, balanced phosphor bounds, bezel/curvature/signal sliders,
// 4 aspect-ratio modes, and smooth parameter interpolation.
'use strict';
const assert = require('assert');
const crt = require('./crt_profiles.js');

const EXPECTED_IDS = [
    'modern',
    'classic',
    'ibm-3278',
    'ibm-3279',
    'green',
    'amber',
    'white',
    'rgb-15khz',
    'composite',
    'rf',
    'vga',
    'svga',
];

assert.strictEqual(crt.PROFILES.length, EXPECTED_IDS.length);
for (const id of EXPECTED_IDS) {
    assert(crt.hasProfile(id), 'missing profile: ' + id);
    const p = crt.resolveProfile(id);
    for (const key of Object.keys(crt.DEFAULTS)) {
        assert(key in p, `profile ${id} missing key ${key}`);
        if (key !== 'enabled') assert(Number.isFinite(p[key]), `profile ${id}.${key} not finite`);
    }
    // Phosphor defaults must stay balanced (never over-cranked by default).
    assert(p.persistence <= 0.15, `profile ${id} persistence too high: ${p.persistence}`);
    assert(p.bloom <= 0.25, `profile ${id} bloom too high: ${p.bloom}`);
    assert(p.bezel >= 0 && p.bezel <= 1.0, `profile ${id} bezel out of bounds: ${p.bezel}`);
}

// Legacy aliases resolve cleanly without breaking existing scripts
assert.strictEqual(crt.canonicalId('ibm-mono'), 'ibm-3278');
assert.strictEqual(crt.canonicalId('15khz'), 'rgb-15khz');
assert.strictEqual(crt.canonicalId('rf-modulator'), 'rf');
assert.strictEqual(crt.canonicalId('broadcast'), 'rgb-15khz');
assert(crt.hasProfile('ibm-mono'));

// Aspect-ratio modes and spelling normalization
assert.deepStrictEqual(crt.ASPECT_MODES.map((m) => m.id), ['fit-video', '4:3', '16:9', 'fit-browser']);
assert.strictEqual(crt.normalizeAspect('16x9'), '16:9');
assert.strictEqual(crt.normalizeAspect('4x3'), '4:3');
assert.strictEqual(crt.normalizeAspect('fit browser'), 'fit-browser');
assert.strictEqual(crt.normalizeAspect('fit video'), 'fit-video');
assert.strictEqual(crt.normalizeAspect(''), 'fit-video');

// Modern disables CRT cleanly; classic enables it with subtle bezel
assert.strictEqual(crt.resolveProfile('modern').enabled, false);
assert.strictEqual(crt.resolveProfile('modern').bezel, 0);
assert.strictEqual(crt.resolveProfile('classic').enabled, true);
assert(crt.resolveProfile('classic').bezel > 0);

// Composite & RF profiles include authentic chroma bleed; RGB/VGA stay sharp
assert(crt.resolveProfile('composite').chromaBleed > 0.3);
assert(crt.resolveProfile('rf').chromaBleed > crt.resolveProfile('composite').chromaBleed);
assert.strictEqual(crt.resolveProfile('vga').chromaBleed, 0);

// Concise sliders (6 focused controls) read and apply cleanly
assert.strictEqual(crt.SLIDERS.length, 6);
const svga = crt.resolveProfile('svga');
const curveDef = crt.SLIDERS.find((s) => s.key === 'curve');
assert(curveDef, 'missing curve slider');
const curvedPatch = curveDef.apply(0.14, svga);
// Cylindrical SVGA ratio (curvatureX < curvatureY) is preserved when scaling curvature
assert(curvedPatch.curvatureY > curvedPatch.curvatureX);
assert(Math.abs(curvedPatch.curvatureY - 0.14) < 1e-9);

// IBM 3278 -> Amber phosphor interpolation blends tint, persistence, and bezel smoothly
const m3278 = crt.resolveProfile('ibm-3278');
const amber = crt.resolveProfile('amber');
const mid = crt.lerpParams(m3278, amber, 0.5);
assert(Math.abs(mid.tintR - (m3278.tintR + amber.tintR) / 2) < 1e-9);
assert(Math.abs(mid.bezel - (m3278.bezel + amber.bezel) / 2) < 1e-9);
assert.strictEqual(mid.enabled, true);

// VGA -> Modern interpolation keeps CRT active until t === 1
const vga = crt.resolveProfile('vga');
const modern = crt.resolveProfile('modern');
assert.strictEqual(crt.lerpParams(vga, modern, 0.5).enabled, true);
assert.strictEqual(crt.lerpParams(vga, modern, 1.0).enabled, false);

// Overrides apply cleanly without mutating defaults
const custom = crt.resolveProfile('green', {persistence: 0.45, bezel: 0.8, power: 0.2});
assert.strictEqual(custom.persistence, 0.45);
assert.strictEqual(custom.bezel, 0.8);
assert.strictEqual(custom.power, 0.2);
assert.notStrictEqual(crt.resolveProfile('green').persistence, 0.45);

console.log('check_crt_profiles: PASS');
