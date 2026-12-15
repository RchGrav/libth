// Verifies web/jog.js bidirectional exponential jog math (-100x..100x) and control sync.
'use strict';
const assert = require('assert');
const thJog = require('./jog.js');

const slider = {value: '0', disabled: false, oninput: null};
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

// Symmetrical exponential mapping: magnitude = 10 ^ (-2 + 4 * |v|)
assert.strictEqual(jog.posToRate(0), 0);
assert(Math.abs(jog.posToRate(1e-4) - 0.01) < 1e-4);
assert(Math.abs(jog.posToRate(0.25) - 0.1) < 1e-9);
assert(Math.abs(jog.posToRate(0.5) - 1) < 1e-9);
assert(Math.abs(jog.posToRate(0.75) - 10) < 1e-9);
assert(Math.abs(jog.posToRate(1) - 100) < 1e-6);
assert(Math.abs(jog.posToRate(-1e-4) + 0.01) < 1e-4);
assert(Math.abs(jog.posToRate(-0.25) + 0.1) < 1e-9);
assert(Math.abs(jog.posToRate(-0.5) + 1) < 1e-9);
assert(Math.abs(jog.posToRate(-0.75) + 10) < 1e-9);
assert(Math.abs(jog.posToRate(-1) + 100) < 1e-6);

// Continuous intermediate value (no snapping)
const mid = jog.posToRate(0.625);
assert(Math.abs(mid - Math.pow(10, -2 + 4 * 0.625)) < 1e-9);
assert(Math.abs(jog.rateToPos(mid) - 0.625) < 1e-9);

// Slider movement updates rate, signed readout, and custom <select> option
slider.value = '0.75';
slider.oninput();
assert(Math.abs(jog.rate() - 10) < 1e-9);
assert.strictEqual(readout.value, '+10.0\u00d7');
assert.strictEqual(Number(select.value), 10);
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

console.log('check_jog: PASS');
