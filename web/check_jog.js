// Verifies web/jog.js bidirectional exponential jog math and control sync.
'use strict';
const assert = require('assert');
const thJog = require('./jog.js');

const slider = {value: '0', disabled: false, oninput: null};
const readout = {value: ''};
const options = [
    {value: '-2', dataset: {}, textContent: '-2\u00d7'},
    {value: '1', dataset: {}, textContent: '1\u00d7'},
    {value: '4', dataset: {}, textContent: '4\u00d7'},
];
const select = {
    value: '1',
    options,
    onchange: null,
    querySelector(sel) {
        if (sel === 'option[data-bmx-custom]') return this.options.find(o => o.dataset.bmxCustom) || null;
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

// Exponential mapping: magnitude = 10 ^ (-3 + 6 * position)
assert.strictEqual(jog.posToRate(0), 0);
assert(Math.abs(jog.posToRate(1 / 6) - 0.01) < 1e-9);
assert(Math.abs(jog.posToRate(2 / 6) - 0.1) < 1e-9);
assert(Math.abs(jog.posToRate(0.5) - 1) < 1e-9);
assert(Math.abs(jog.posToRate(4 / 6) - 10) < 1e-9);
assert(Math.abs(jog.posToRate(5 / 6) - 100) < 1e-6);
assert(Math.abs(jog.posToRate(1) - 1000) < 1e-6);
assert(Math.abs(jog.posToRate(-0.5) + 1) < 1e-9);
assert(Math.abs(jog.posToRate(-1) + 1000) < 1e-6);

// Continuous intermediate value (no snapping)
const mid = jog.posToRate(0.625);
assert(Math.abs(mid - Math.pow(10, -3 + 6 * 0.625)) < 1e-9);
assert(Math.abs(jog.rateToPos(mid) - 0.625) < 1e-9);

// Slider movement updates rate, readout, and custom <select> option
slider.value = String(4 / 6);
slider.oninput();
assert(Math.abs(jog.rate() - 10) < 1e-9);
assert.strictEqual(readout.value, 'Speed: +10.000\u00d7');
assert.strictEqual(Number(select.value), 10);
assert.strictEqual(events[events.length - 1][1], true);

// Speed dropdown change syncs back to slider and readout
select.value = '-2';
select.onchange();
assert.strictEqual(jog.rate(), -2);
assert(Math.abs(Number(slider.value) - jog.rateToPos(-2)) < 1e-9);
assert.strictEqual(readout.value, 'Speed: -2.000\u00d7');
assert.strictEqual(select.querySelector('option[data-bmx-custom]'), null);

// Center pauses at 0
slider.value = '0';
slider.oninput();
assert.strictEqual(jog.rate(), 0);
assert.strictEqual(readout.value, 'Speed: 0.000\u00d7');

console.log('check_jog: PASS');
