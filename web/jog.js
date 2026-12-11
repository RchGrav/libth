// Bidirectional exponential jog control for the HTML recording player.
// Slider value v in [-1, 1]: center 0 is pause; outward position p = |v| in (0, 1]
// maps to magnitude = 10 ^ (-3 + 6 * p), signed by the direction of v.
function thJog(slider, readout, speedSelect, onRate) {
    const DEAD = 1e-5;
    function posToRate(v) {
        const n = Number(v);
        if (!Number.isFinite(n) || Math.abs(n) < DEAD) return 0;
        const pos = Math.min(1, Math.abs(n));
        const mag = Math.pow(10, -3 + 6 * pos);
        return n < 0 ? -mag : mag;
    }
    function rateToPos(rate) {
        const r = Number(rate);
        if (!Number.isFinite(r) || r === 0) return 0;
        const mag = Math.max(0.001, Math.min(1000, Math.abs(r)));
        const pos = Math.max(1e-4, Math.min(1, (Math.log10(mag) + 3) / 6));
        return r < 0 ? -pos : pos;
    }
    function formatRate(rate) {
        if (!Number.isFinite(rate) || rate === 0) return 'Speed: 0.000\u00d7';
        const sign = rate > 0 ? '+' : '-';
        return 'Speed: ' + sign + Math.abs(rate).toFixed(3) + '\u00d7';
    }
    function syncSelect(rate) {
        if (!speedSelect) return;
        let matched = false;
        for (const opt of speedSelect.options) {
            if (opt.dataset.bmxCustom) continue;
            if (Math.abs(Number(opt.value) - rate) < 1e-9) {
                speedSelect.value = opt.value;
                matched = true;
                break;
            }
        }
        let custom = speedSelect.querySelector('option[data-bmx-custom]');
        if (matched) {
            if (custom) custom.remove();
            return;
        }
        if (!custom) {
            custom = document.createElement('option');
            custom.dataset.bmxCustom = '1';
            speedSelect.appendChild(custom);
        }
        custom.value = String(rate);
        custom.textContent = (rate > 0 ? '+' : rate < 0 ? '\u2212' : '') + Math.abs(rate).toFixed(3) + '\u00d7';
        speedSelect.value = custom.value;
    }
    let current = 1;
    function setRate(rate, fromSlider) {
        const r = Number.isFinite(rate) ? Math.max(-1000, Math.min(1000, rate)) : 1;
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
if (typeof module !== 'undefined') module.exports = thJog;
