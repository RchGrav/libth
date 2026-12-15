// Bidirectional exponential jog control for the HTML recording player.
// Slider value v in [-1, 1]: center 0 is stationary; outward position p = |v| in (0, 1]
// maps logarithmically to magnitude = 10 ^ (-2 + 4 * p) (0.01x..100x), signed by v.
function thJog(slider, readout, speedSelect, onRate) {
    const DEAD = 1e-5;
    const MIN_MAG = 0.01;
    const MAX_MAG = 100;
    function posToRate(v) {
        const n = Number(v);
        if (!Number.isFinite(n) || Math.abs(n) < DEAD) return 0;
        const pos = Math.min(1, Math.abs(n));
        const mag = Math.pow(10, -2 + 4 * pos);
        return n < 0 ? -mag : mag;
    }
    function rateToPos(rate) {
        const r = Number(rate);
        if (!Number.isFinite(r) || r === 0) return 0;
        const mag = Math.max(MIN_MAG, Math.min(MAX_MAG, Math.abs(r)));
        const pos = Math.max(1e-4, Math.min(1, (Math.log10(mag) + 2) / 4));
        return r < 0 ? -pos : pos;
    }
    function formatRate(rate) {
        if (!Number.isFinite(rate) || Math.abs(rate) < 1e-9) return '0.00\u00d7';
        const sign = rate > 0 ? '+' : '\u2212';
        const mag = Math.abs(rate);
        const digits = mag >= 10 ? 1 : 2;
        return sign + mag.toFixed(digits) + '\u00d7';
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
        current = Math.abs(r) < 1e-9 ? 0 : r;
        if (slider && !fromSlider) slider.value = String(rateToPos(current));
        if (readout) readout.value = formatRate(current);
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
        rate: () => current,
        setDisabled(disabled) {
            if (slider) slider.disabled = disabled;
        },
    };
}
function thFormatTimePair(cur, tot) {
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
    const subsec = tot > 0 && tot < 60 && !hours;
    return fmt(cur, hours, subsec) + ' / ' + fmt(tot, hours, subsec);
}
if (typeof module !== 'undefined') {
    thJog.formatTimePair = thFormatTimePair;
    module.exports = thJog;
}
