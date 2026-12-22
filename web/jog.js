// Mirror the same logarithmic curve on both sides of pause. Short flat
// ranges make the slowest speed and normal speed reachable on touchscreens.
function thJog(slider, readout, speedSelect, onRate) {
    function snap(rate) {
        if (!Number.isFinite(rate)) return 1;
        if (!rate) return 0;
        const shift = Math.min(10, Math.max(-7, Math.round(Math.log2(Math.abs(rate)))));
        return Math.sign(rate) * 2 ** shift;
    }
    function posToRate(v) {
        const n = Number(v), p = Math.min(1, Math.abs(n));
        if (!Number.isFinite(n) || p < .012) return 0;
        const shift = p < .44 ? Math.round(7 * (p - .44) / .4)
            : p <= .56 ? 0 : Math.round(10 * (p - .56) / .44);
        return snap(Math.sign(n) * 2 ** shift);
    }
    function rateToPos(rate) {
        const r = snap(Number(rate));
        if (!r) return 0;
        const shift = Math.log2(Math.abs(r));
        return Math.sign(r) * (shift < 0 ? .44 + shift * .4 / 7 : shift > 0 ? .56 + shift * .44 / 10 : .5);
    }
    function formatRate(rate) {
        if (!rate) return '0.00×';
        const mag = Math.abs(rate);
        return (rate > 0 ? '+' : '−') + (mag < 1 ? '1/' + (1 / mag)
            : mag.toFixed(mag >= 100 ? 0 : mag >= 10 ? 1 : 2)) + '×';
    }
    function syncSelect(rate) {
        if (!speedSelect) return;
        let matched = false;
        for (const opt of speedSelect.options) {
            if (opt.dataset.thCustom) continue;
            if (Math.abs(Number(opt.value) - rate) < 1e-9) {
                speedSelect.value = opt.value;
                matched = true;
                break;
            }
        }
        let custom = speedSelect.querySelector('option[data-th-custom]');
        if (matched) {
            if (custom) custom.remove();
            return;
        }
        if (!custom) {
            custom = document.createElement('option');
            custom.dataset.thCustom = '1';
            speedSelect.appendChild(custom);
        }
        custom.value = String(rate);
        custom.textContent = formatRate(rate);
        speedSelect.value = custom.value;
    }
    let current = 1;
    function setRate(rate, fromSlider) {
        current = snap(rate);
        if (slider && !fromSlider) slider.value = String(rateToPos(current));
        const label = formatRate(current);
        if (readout) readout.value = label;
        slider?.setAttribute('aria-valuetext', current ? label : 'Paused');
        syncSelect(current);
        return current;
    }
    if (slider) {
        slider.oninput = () => {
            const next = setRate(posToRate(slider.value), true);
            onRate(next, true);
        };
    }
    if (speedSelect) {
        speedSelect.onchange = () => {
            const next = setRate(Number(speedSelect.value), false);
            onRate(next, false);
        };
    }
    return {
        posToRate,
        rateToPos,
        formatRate,
        setRate,
        drive: (v) => onRate(setRate(Number(v) || 0, false), true),
        rate: () => current,
        setDisabled(disabled) {
            if (slider) slider.disabled = disabled;
        },
    };
}
function thFormatTimePair(cur, tot, rate = 1) {
    const fmt = (sec, hours, subsec) => {
        const s = Math.max(0, Number(sec) || 0);
        const whole = subsec ? Math.floor(s + 1e-6) : Math.floor(s + 0.5);
        const h = Math.floor(whole / 3600), m = Math.floor((whole % 3600) / 60), rem = whole % 60;
        const mm = hours || h > 0 ? String(m).padStart(2, '0') : String(m);
        const base = (hours || h > 0 ? h + ':' : '') + mm + ':' + String(rem).padStart(2, '0');
        if (!subsec) return base;
        return base + '.' + String(Math.min(99, Math.floor((s - Math.floor(s + 1e-6)) * 100 + 0.5))).padStart(2, '0');
    };
    const hours = tot >= 3600 || cur >= 3600;
    // Show fractional time at the slowest step.
    if (rate && Math.abs(rate) < .01) {
        const us = Math.round(cur * 1e6);
        return fmt(Math.floor(us / 1e6), hours, false) + '.' + String(us % 1e6).padStart(6, '0');
    }
    const subsec = tot > 0 && tot < 60 && !hours;
    return fmt(cur, hours, subsec) + ' / ' + fmt(tot, hours, subsec);
}
if (typeof module !== 'undefined') {
    thJog.formatTimePair = thFormatTimePair;
    module.exports = thJog;
}

// Convert absolute browser timestamps once. Carry units of 1/128 ns
// through pauses and speed changes without rounding individual ticks.
thJog.clock = function() {
    let units = 0n, shown = -1;
    return (at, duration, rate, previousMs, nowMs) => {
        if (at !== shown) units = BigInt(Math.round(at * 1e9)) << 7n;
        const ns = BigInt(Math.round(nowMs * 1e6) - Math.round(previousMs * 1e6));
        const step = ns << BigInt(7 + Math.log2(Math.abs(rate)));
        units += rate < 0 ? -step : step;
        const position = Math.max(0, Math.min(duration, Number(units) / 128e9));
        shown = position === 0 || position === duration ? -1 : position;
        return position;
    };
};
