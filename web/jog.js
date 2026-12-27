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
        const shift = p < .40 ? Math.round(7 * (p - .40) / .36)
            : p <= .48 ? 0 : Math.round(10 * (p - .48) / .52);
        return snap(Math.sign(n) * 2 ** shift);
    }
    function rateToPos(rate) {
        const r = snap(Number(rate));
        if (!r) return 0;
        const shift = Math.log2(Math.abs(r));
        return Math.sign(r) * (shift < 0 ? .40 + shift * .36 / 7 : shift > 0 ? .48 + shift * .52 / 10 : .44);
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
    const totStr = fmt(tot, hours, subsec);
    const curStr = fmt(cur, hours, subsec).padStart(totStr.length, ' ');
    return curStr + ' / ' + totStr;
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

// Activity comes from recorded updates. Only automatic playback uses this mapping.
thJog.idle = function($) {
    const stops = [1,2,4,8,16,32,64,128,240,0];
    const slider = $('[data-idle]'), value = $('[data-idle-value]');
    if (slider && value) {
        slider.oninput = () => {
            const n = stops[slider.value];
            value.value = n === 0 ? 'Off' : n < 16 ? '1/' + 16/n + 's' : n / 16 + 's';
            slider.setAttribute('aria-valuetext', value.value);
        };
        slider.oninput();
    }
    const beat = 62500000;
    function upper(list, now, key) {
        let lo = 0, hi = list.length;
        while (lo < hi) {
            const mid = (lo + hi) >>> 1;
            if (key(list[mid]) <= now) lo = mid + 1;
            else hi = mid;
        }
        return lo;
    }
    function neighbors(rec, now) {
        const blocks = rec.arch?.blocks;
        const list = blocks || rec.starts;
        const next = upper(list, now, b => blocks ? b.index * 240 * beat : b);
        const times = i => {
            if (i < 0 || i >= list.length) return [];
            if (!blocks) return rec.activity(list[i]);
            const b = blocks[i];
            return b.activity ||= Array.from(b.map.keys(), k => (b.index * 240 + k) * beat);
        };
        const current = times(next - 1), n = upper(current, now, x => x);
        return [current[n - 1] ?? times(next - 2).at(-1), current[n] ?? times(next)[0]];
    }
    return (rec, at, target, offset, from, to) => {
        const limit = stops[slider?.value] * beat;
        if (!limit || !rec || rec.isLive || (!rec.activity && !rec.arch) || at === target) return target;
        const low = Math.round(from * 1e9), high = Math.round(to * 1e9);
        const back = target < at, initial = Math.round((at - offset + from) * 1e9);
        let pos = initial, left = Math.round(Math.abs(target - at) * 1e9);
        while (left > 0 && (back ? pos > low : pos < high)) {
            const [a, b] = neighbors(rec, pos - Number(back));
            const start = Math.max(low, a ?? low), end = Math.min(high, b ?? high);
            const kept = end - start > limit ? Math.min(end, Math.max(low, a == null ? low : a + beat)) : end;
            const before = pos;
            if (back) {
                pos = Math.min(pos, kept);
                const n = Math.min(left, pos - start);
                pos -= n; left -= n;
            } else {
                const n = Math.min(left, Math.max(0, kept - pos));
                pos += n; left -= n;
                if (pos >= kept) pos = end;
            }
            if (pos === before) return target;
        }
        const skipped = Math.abs(pos - initial) + left - Math.round(Math.abs(target - at) * 1e9);
        return back ? Math.max(0, target - skipped / 1e9) : Math.min(target + skipped / 1e9,
            Math.max(target, offset + to - from));
    };
};

// Advance live catch-up playback at 1024x with 1/16s (1-beat) IdleSkip over
// `pinotRec.received`, collapsing every silent gap > 1/16s to 1 active beat.
thJog.catchupStep = function(pinotRec, curIdx, dtSec) {
    const log = pinotRec && pinotRec.received;
    if (!log || log.length <= 1) return null;
    const stepBeats = Math.max(0.5, Math.min(0.1, Math.max(0, dtSec || 0)) * 1024 * 16);
    const nextIdx = Math.min(log.length - 1, curIdx + stepBeats);
    const slot = Math.min(log.length - 1, Math.floor(nextIdx));
    const beat = log[slot].at;
    pinotRec.localSeek(beat * 16);
    return { idx: nextIdx, sec: beat / 16, done: slot >= log.length - 1 };
};

// Advance live detached playback across `pinotRec.received` honoring IdleSkip.
thJog.liveStep = function(pinotRec, atSec, targetSec, idleSlider) {
    const stops = [1,2,4,8,16,32,64,128,240,0];
    const endSec = (pinotRec?.endNs || 0) / 1e9;
    const log = pinotRec && pinotRec.received;
    const limit = (stops[idleSlider?.value] || 0) / 16;
    if (!limit || !log?.length || atSec === targetSec) {
        return { elapsed: targetSec, atLiveEdge: targetSec > atSec && targetSec >= endSec - 0.0625 };
    }
    const back = targetSec < atSec;
    let pos = atSec, left = Math.abs(targetSec - atSec), jumped = false;
    const upper = (t) => {
        let lo = 0, hi = log.length;
        while (lo < hi) { const m = (lo + hi) >>> 1; if (log[m].at / 16 <= t) lo = m + 1; else hi = m; }
        return lo;
    };
    while (left > 0 && (back ? pos > 0 : pos < endSec)) {
        const idx = upper(pos - (back ? 1e-6 : 0));
        const a = idx > 0 ? log[idx - 1].at / 16 : 0;
        const b = idx < log.length ? log[idx].at / 16 : endSec;
        const kept = b - a > limit ? Math.min(b, a + 0.0625) : b;
        const before = pos;
        if (back) {
            if (pos > kept) { pos = kept; jumped = true; }
            const n = Math.min(left, pos - a);
            pos -= n; left -= n;
        } else {
            const n = Math.min(left, Math.max(0, kept - pos));
            pos += n; left -= n;
            if (pos >= kept && b > kept) { pos = b; jumped = true; }
        }
        if (pos === before) break;
    }
    const next = jumped ? Math.max(0, Math.min(endSec, pos)) : Math.max(0, Math.min(endSec, targetSec));
    return { elapsed: next, atLiveEdge: !back && next >= endSec - 0.0625 };
};
