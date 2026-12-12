// Verifies web/crt_profiles.js: all 12 display profiles, parameter bounds, and interpolation.
'use strict';
const assert = require('assert');
const crt = require('./crt_profiles.js');

const EXPECTED_IDS = [
    'modern',
    'classic',
    'green',
    'amber',
    'white',
    'long-persistence',
    'ibm-mono',
    'cga',
    'ega',
    'vga',
    'broadcast',
    'oscilloscope',
];

assert.strictEqual(crt.PROFILES.length, EXPECTED_IDS.length);
for (const id of EXPECTED_IDS) {
    assert(crt.hasProfile(id), 'missing profile: ' + id);
    const p = crt.resolveProfile(id);
    for (const key of Object.keys(crt.DEFAULTS)) {
        assert(key in p, `profile ${id} missing key ${key}`);
        if (key !== 'enabled') assert(Number.isFinite(p[key]), `profile ${id}.${key} not finite`);
    }
}

// Modern disables CRT cleanly; classic enables it with Backmux CRT defaults
assert.strictEqual(crt.resolveProfile('modern').enabled, false);
assert.strictEqual(crt.resolveProfile('classic').enabled, true);

// Green -> Amber phosphor interpolation blends tint smoothly
const green = crt.resolveProfile('green');
const amber = crt.resolveProfile('amber');
const mid = crt.lerpParams(green, amber, 0.5);
assert(Math.abs(mid.tintR - (green.tintR + amber.tintR) / 2) < 1e-9);
assert(Math.abs(mid.tintG - (green.tintG + amber.tintG) / 2) < 1e-9);
assert(Math.abs(mid.persistence - (green.persistence + amber.persistence) / 2) < 1e-9);
assert.strictEqual(mid.enabled, true);

// VGA -> Modern interpolation keeps CRT active until t === 1
const vga = crt.resolveProfile('vga');
const modern = crt.resolveProfile('modern');
const flattening = crt.lerpParams(vga, modern, 0.5);
assert.strictEqual(flattening.enabled, true);
assert(Math.abs(flattening.curvatureX - vga.curvatureX * 0.5) < 1e-9);
assert.strictEqual(crt.lerpParams(vga, modern, 1.0).enabled, false);

// Overrides apply cleanly without mutating defaults
const custom = crt.resolveProfile('green', {persistence: 0.9, power: 0.2});
assert.strictEqual(custom.persistence, 0.9);
assert.strictEqual(custom.power, 0.2);
assert.notStrictEqual(crt.resolveProfile('green').persistence, 0.9);

console.log('check_crt_profiles: PASS');
