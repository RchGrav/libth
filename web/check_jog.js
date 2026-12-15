// Verifies web/jog.js bidirectional exponential jog math (-100x..100x) and control sync.
'use strict';
const assert = require('assert');
const thJog = require('./jog.js');

const slider = {value: '0', disabled: false, oninput: null, setAttribute(k,v) { this[k] = v; }};
const readout = {value: ''};
const options = [
    {value: '0.25', dataset: {}, textContent: '0.25\u00d7'},
    {value: '0.5', dataset: {}, textContent: '0.5\u00d7'},
    {value: '1', dataset: {}, textContent: '1\u00d7'},
    {value: '2', dataset: {}, textContent: '2\u00d7'},
    {value: '4', dataset: {}, textContent: '4\u00d7'},
    {value: '8', dataset: {}, textContent: '8\u00d7'},
    {value: '16', dataset: {}, textContent: '16\u00d7'},
];
const select = {
    value: '1',
    options,
    onchange: null,
    querySelector(sel) {
        if (sel === 'option[data-th-custom]') return this.options.find(o => o.dataset.thCustom) || null;
        return null;
    },
    appendChild(opt) {
        opt.remove = () => {
            const idx = this.options.indexOf(opt);
            if (idx >= 0) this.options.splice(idx, 1);
        };
        this.options.push(opt);
    },
};
global.document = {
    createElement() {
        return {value: '', textContent: '', dataset: {}, remove() {}};
    },
};

let events = [];
const jog = thJog(slider, readout, select, (rate, fromJog) => events.push([rate, fromJog]));

// Sweep the whole curve. The two halves mirror each other and never turn back.
assert.strictEqual(jog.posToRate(0), 0);
let previous = 0;
for (let i = 1; i <= 10000; i++) {
    const p = i / 10000, rate = jog.posToRate(p);
    assert(rate >= previous && rate <= 100);
    assert(rate === 0 || rate >= 0.0001);
    assert.equal(jog.posToRate(-p), -rate);
    previous = rate;
}
for (const sign of [-1, 1]) {
    for (const mag of [.0001, .00013, .001, .01, .1, .25, .5, .99, 1, 1.01, 2, 16, 99, 100]) {
        const rate = mag * sign;
        assert(Math.abs(jog.posToRate(jog.rateToPos(rate)) / rate - 1) < 1e-9);
    }
    assert.strictEqual(jog.posToRate(sign * .005), 0);
    for (const p of [.02, .03, .05]) assert.strictEqual(jog.posToRate(sign * p), sign * .0001);
    for (const p of [.44, .45, .5, .55, .56]) assert.strictEqual(jog.posToRate(sign * p), sign);
}
// Equal travel multiplies speed by ten within each logarithmic ramp.
for (const [p, expected] of [[.1475,.001], [.245,.01], [.3425,.1], [.78,10]]) {
    assert(Math.abs(jog.posToRate(p) / expected - 1) < 1e-12);
}
jog.drive(-.0001);
assert.strictEqual(readout.value, '−0.0001×');
assert.strictEqual(slider['aria-valuetext'], readout.value);
assert.strictEqual(Number(select.value), -.0001);
assert.deepStrictEqual(events.at(-1), [-.0001, true]);
assert.strictEqual(jog.setRate(.00001), .0001);
assert.strictEqual(jog.setRate(-105), -100);

// Slider movement updates rate, signed readout, and custom <select> option
slider.value = '.03';
slider.oninput();
assert.strictEqual(jog.rate(), .0001);
assert.strictEqual(readout.value, '+0.0001×');
assert.strictEqual(Number(select.value), .0001);
assert.strictEqual(events[events.length - 1][1], true);

// Reverse slider movement updates negative signed readout
slider.value = '-0.5';
slider.oninput();
assert(Math.abs(jog.rate() + 1) < 1e-9);
assert.strictEqual(readout.value, '\u22121.00\u00d7');

// Speed dropdown change syncs back to slider and readout, clearing custom option
select.value = '16';
select.onchange();
assert.strictEqual(jog.rate(), 16);
assert(Math.abs(Number(slider.value) - jog.rateToPos(16)) < 1e-9);
assert.strictEqual(readout.value, '+16.0\u00d7');
assert.strictEqual(select.querySelector('option[data-th-custom]'), null);

// Center pauses at 0
slider.value = '0';
slider.oninput();
assert.strictEqual(jog.rate(), 0);
assert.strictEqual(readout.value, '0.00\u00d7');

// Human-readable local HH:MM:SS / MM:SS / M:SS.cc clock formatting
assert.strictEqual(thJog.formatTimePair(4.25, 18.5), '0:04.25 / 0:18.50');
assert.strictEqual(thJog.formatTimePair(848, 1530), '14:08 / 25:30');
assert.strictEqual(thJog.formatTimePair(4448, 7530), '1:14:08 / 2:05:30');
assert.strictEqual(thJog.formatTimePair(0, 0), '0:00 / 0:00');

assert.strictEqual(thJog.formatTimePair(4.250001, 18.5, .0001), '0:04.250001');
assert.strictEqual(thJog.formatTimePair(59.9999999, 61, -.0001), '1:00.000000');
assert.strictEqual(thJog.formatTimePair(3600.5, 3700, -.001), '1:00:00.500000');
console.log('check_jog: PASS');
