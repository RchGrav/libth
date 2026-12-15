// Mirror the same logarithmic curve on both sides of pause. Short flat
// ranges make the slowest speed and normal speed reachable on touchscreens.
function thJog(slider, readout, speedSelect, onRate) {
    const MIN_MAG = 0.0001, MAX_MAG = 100;
    // Each side has four decades below 1x and two above. The 1x hold
    // spans 12% of each half of the track, centered on the quarter marks.
    const slow = .05, normal = .44, fast = .56;
    function posToRate(v) {
        const n = Number(v), p = Math.abs(n);
        if (!Number.isFinite(n) || p < .012) return 0;
        const sign = Math.sign(n);
        if (p <= slow) return sign * MIN_MAG;
        if (p < normal) return sign * 10 ** (4 * (p - normal) / (normal - slow));
        if (p <= fast) return sign;
        return sign * 10 ** (2 * (Math.min(1, p) - fast) / (1 - fast));
    }
    function rateToPos(rate) {
        const r = Number(rate), mag = Math.abs(r);
        if (!Number.isFinite(r) || !r) return 0;
        const sign = Math.sign(r);
        if (mag <= MIN_MAG) return sign * .03;
        if (mag === 1) return sign * .5;
        if (mag >= MAX_MAG) return sign;
        const log = Math.log10(mag);
        return sign * (mag < 1 ? normal + log * (normal - slow) / 4 : fast + log * (1 - fast) / 2);
    }
    function formatRate(rate) {
        if (!Number.isFinite(rate) || Math.abs(rate) < 1e-9) return '0.00\u00d7';
        const sign = rate > 0 ? '+' : '\u2212';
        const mag = Math.abs(rate);
        const digits = mag >= 10 ? 1 : Math.max(2, 1 - Math.floor(Math.log10(mag)));
        return sign + (mag < .1 ? String(Number(mag.toFixed(digits))) : mag.toFixed(digits)) + '\u00d7';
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
        const r = Number.isFinite(rate) ? Math.max(-MAX_MAG, Math.min(MAX_MAG, rate)) : 1;
        current = r === 0 ? 0 : Math.sign(r) * Math.max(MIN_MAG, Math.abs(r));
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
    // At 0.0001x the usual hundredths would stand still for 100 seconds.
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
