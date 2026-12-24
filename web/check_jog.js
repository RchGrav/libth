// Verifies web/jog.js bidirectional exponential jog math (-1024x..1024x) and control sync.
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
    assert(rate >= previous && rate <= 1024);
    assert(rate === 0 || rate >= 1/128 && Number.isInteger(Math.log2(rate)));
    assert.equal(jog.posToRate(-p), -rate);
    previous = rate;
}
for (const sign of [-1, 1]) {
    for (let shift = -7; shift <= 10; shift++) {
        const mag = 2 ** shift;
        const rate = mag * sign;
        assert(Math.abs(jog.posToRate(jog.rateToPos(rate)) / rate - 1) < 1e-9);
    }
    assert.strictEqual(jog.posToRate(sign * .005), 0);
    for (const p of [.02, .03, .05]) assert.strictEqual(jog.posToRate(sign * p), sign * 1/128);
    for (const p of [.40, .42, .44, .46, .48]) assert.strictEqual(jog.posToRate(sign * p), sign);
}
// Every position on the two ramps snaps to a permitted magnitude.
for (const [p, expected] of [[.04,1/128], [.44,1], [.74,32], [1,1024]]) {
    assert.strictEqual(jog.posToRate(p), expected);
}
jog.drive(-1/128);
assert.strictEqual(readout.value, '−1/128×');
assert.strictEqual(slider['aria-valuetext'], readout.value);
assert.strictEqual(Number(select.value), -1/128);
assert.deepStrictEqual(events.at(-1), [-1/128, true]);
assert.strictEqual(jog.setRate(.00001), 1/128);
assert.strictEqual(jog.setRate(-105), -128);

// Slider movement updates rate, signed readout, and custom <select> option
slider.value = '.03';
slider.oninput();
assert.strictEqual(jog.rate(), 1/128);
assert.strictEqual(readout.value, '+1/128×');
assert.strictEqual(Number(select.value), 1/128);
assert.strictEqual(events[events.length - 1][1], true);

// Reverse slider movement updates negative signed readout
slider.value = '-0.44';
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

assert.strictEqual(thJog.formatTimePair(4.250001, 18.5, 1/128), '0:04.250001');
assert.strictEqual(thJog.formatTimePair(59.9999999, 61, -1/128), '1:00.000000');
assert.strictEqual(thJog.formatTimePair(3600.5, 3700, -.001), '1:00:00.500000');
const advance = thJog.clock();
let at = 1;
for (let i = 0; i < 128; i++) at = advance(at, 2, 1/128, i/1e6, (i+1)/1e6);
assert.strictEqual(at, 1.000000001);
assert.strictEqual(advance(at, 2, -1/128, 0, 128/1e6), 1);


const threshold = {value: '0', setAttribute() {}}, idleValue = {};
const applyIdle = thJog.idle(s => s === '[data-idle]' ? threshold : idleValue);
const fixture = {starts: [0, 11520 * 62500000], activity: start => (start ? [11525] : [0,2,34,67,307,548]).map(b => b*62500000)};
const pinot = {arch: {blocks: [[0,[0,2,34,67]], [1,[67]], [2,[68]], [48,[5]]].map(
    ([index,beats]) => ({index, map: new Map(beats.map(b => [b, true]))}))}};
for (const recording of [fixture, pinot]) {
    for (const [from, to, limit, expected] of [[0,1,0,1],[0,1,1,2],[0,3,1,67],[2,3,32,3],
        [34,35,32,67],[67,66,32,34],[67,68,240,68],[307,308,240,548],[548,549,240,11525],
        [11525,11524,1,548],[11526,11519,1,0]]) {
        threshold.value = String([1,2,4,8,16,32,64,128,240,0].indexOf(limit));
        threshold.oninput();
        assert.strictEqual(applyIdle(recording, from/16, to/16, 0, 0, 11526/16), expected/16);
    }
}
for (const [i, label] of ['1/16s','1/8s','1/4s','1/2s','1s','2s','4s','8s','15s','Off'].entries()) {
    threshold.value = String(i);
    threshold.oninput();
    assert.strictEqual(idleValue.value, label);
}
console.log('check_jog: PASS');
