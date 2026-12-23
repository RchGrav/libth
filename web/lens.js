// A single optical zoom and 2D drag-pan lens shared by all player views.
// Offsets (x, y) are fractions of the viewport so resizing preserves focus.
// `onSettle` fires after zoom changes settle so vector fonts re-rasterize crisply.
function thLens(root, stage, onSettle) {
    const slider = root.querySelector('[data-zoom]'), key = root.querySelector('[data-fit-toggle]');
    const port = stage.parentElement;
    let zoom = 0, x = 0, y = 0, anim = 0, settleTimer = 0, panDrag = null, onCycle = null;

    const isZoomedOrPanned = () =>
        Math.abs(zoom) > 1e-3 || Math.abs(x) > 1e-3 || Math.abs(y) > 1e-3;
    const isFullscreenLocked = () =>
        typeof document !== 'undefined' && document.fullscreenElement === root &&
        !root.hasAttribute?.('data-housing') && !root.hasAttribute?.('data-lcd-on');
    const isFlatTerminalLocked = () =>
        isFullscreenLocked() || root.dataset?.viewMode === 'terminal';

    function clampPan(nx, ny, scale) {
        const limit = Math.max(0.65, (scale - 1) * 0.5 + 0.65);
        return [
            Math.max(-limit, Math.min(limit, nx)),
            Math.max(-limit, Math.min(limit, ny)),
        ];
    }

    function paint() {
        const scale = 2 ** zoom;
        stage.style.transform = `translate(${100 * x}%,${100 * y}%) scale(${scale})`;
        if (slider) {
            slider.value = zoom;
            slider.setAttribute?.('aria-valuetext', scale.toFixed(2) + '\u00d7');
        }
        if (key) {
            const active = isZoomedOrPanned();
            key.title = root.dataset?.presetTitle || (active ? 'Reset zoom & pan (0)' : 'Zoom in');
            key.setAttribute?.('aria-label', key.title);
        }
        if (port && port.style) {
            if (panDrag) port.style.cursor = 'grabbing';
            else if (isZoomedOrPanned()) port.style.cursor = 'grab';
            else port.style.cursor = '';
        }
    }

    function scheduleSettle(immediate) {
        if (!onSettle) return;
        clearTimeout(settleTimer);
        if (immediate) onSettle();
        else settleTimer = setTimeout(() => { settleTimer = 0; onSettle(); }, 80);
    }

    const cancelRaf = (id) => { if (id && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(id); };
    const reqRaf = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : 0);

    function set(z, duration, e) {
        if (!Number.isFinite(z)) return;
        if (isFlatTerminalLocked()) { z = 0; duration = 0; e = undefined; }
        cancelRaf(anim);
        z = Math.max(-1, Math.min(2, z));
        const start = typeof performance !== 'undefined' ? performance.now() : 0;
        const a = zoom, u = x, v = y;
        const box = port?.getBoundingClientRect?.() || { left: 0, top: 0, width: 1, height: 1 };
        const bw = box.width || 1, bh = box.height || 1;
        const dx = e ? (e.clientX - box.left) / bw - 0.5 : 0;
        const dy = e ? (e.clientY - box.top) / bh - 0.5 : 0;
        const reduced = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
        const hasRaf = typeof requestAnimationFrame === 'function';
        const dur = duration > 0 && !reduced && hasRaf ? duration : 0;

        function step(now) {
            let t = dur > 0 ? Math.min(1, Math.max(0, (now - start) / (1000 * dur))) : 1;
            if (t < 1) anim = reqRaf(step);
            else anim = 0;
            const s = t * t * (3 - 2 * t);
            zoom = t === 1 ? z : a + (z - a) * s;
            const k = 2 ** (zoom - a);
            const nx = e ? dx + (u - dx) * k : u * (1 - s);
            const ny = e ? dy + (v - dy) * k : v * (1 - s);
            [x, y] = clampPan(nx, ny, 2 ** zoom);
            paint();
            if (t === 1) scheduleSettle(dur > 0 || Math.abs(zoom - a) > 0.25);
        }
        step(start);
    }

    function pose(z, tx = 0, ty = 0, duration = 0.3) {
        if (!Number.isFinite(z)) return;
        if (isFlatTerminalLocked()) { z = 0; tx = 0; ty = 0; duration = 0; }
        cancelRaf(anim);
        z = Math.max(-1, Math.min(2, z));
        const [gx, gy] = clampPan(tx, ty, 2 ** z);
        const start = typeof performance !== 'undefined' ? performance.now() : 0;
        const a = zoom, u = x, v = y;
        const reduced = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
        const hasRaf = typeof requestAnimationFrame === 'function';
        const dur = duration > 0 && !reduced && hasRaf ? duration : 0;
        function step(now) {
            const t = dur > 0 ? Math.min(1, Math.max(0, (now - start) / (1000 * dur))) : 1;
            if (t < 1) anim = reqRaf(step);
            else anim = 0;
            const s = t * t * (3 - 2 * t);
            zoom = t === 1 ? z : a + (z - a) * s;
            x = t === 1 ? gx : u + (gx - u) * s;
            y = t === 1 ? gy : v + (gy - v) * s;
            paint();
            if (t === 1) scheduleSettle(dur > 0 || Math.abs(zoom - a) > 0.25);
        }
        step(start);
    }

    function panBy(dxPx, dyPx) {
        if (isFlatTerminalLocked()) return;
        const box = port?.getBoundingClientRect?.();
        const bw = box?.width || 1, bh = box?.height || 1;
        [x, y] = clampPan(x + dxPx / bw, y + dyPx / bh, 2 ** zoom);
        paint();
    }

    function recenter(duration = 0.28) {
        cancelRaf(anim);
        const start = typeof performance !== 'undefined' ? performance.now() : 0;
        const u = x, v = y;
        const reduced = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
        const hasRaf = typeof requestAnimationFrame === 'function';
        const dur = duration > 0 && !reduced && hasRaf ? duration : 0;
        function step(now) {
            let t = dur > 0 ? Math.min(1, Math.max(0, (now - start) / (1000 * dur))) : 1;
            if (t < 1) anim = reqRaf(step);
            else anim = 0;
            const s = t * t * (3 - 2 * t);
            x = t === 1 ? 0 : u * (1 - s);
            y = t === 1 ? 0 : v * (1 - s);
            paint();
        }
        step(start);
    }

    function isUiTarget(target) {
        return Boolean(target?.closest?.('nav, [data-hw], [data-show-controls], button, input, select'));
    }

    if (port && port.addEventListener) {
        port.addEventListener('pointerdown', (e) => {
            if (isFlatTerminalLocked() || e._thClaimed || !e.isPrimary || e.button || root.hasAttribute?.('data-search')) return;
            if (isUiTarget(e.target)) return;
            const inFrame = Boolean(e.target?.closest?.('[data-frame]'));
            if (root.dataset?.live && inFrame && !e.altKey) return;
            if (!isZoomedOrPanned() && !e.shiftKey) return;
            // Yield unshifted bezel/edge drags to monitor.js (CRT housing) and lcd.js (panel pivot/rig).
            const hasHousing = Boolean(root.hasAttribute?.('data-housing') || root.hasAttribute?.('data-lcd-on'));
            if (hasHousing && !inFrame && !e.shiftKey && zoom <= 1e-3) return;
            panDrag = { id: e.pointerId, lx: e.clientX, ly: e.clientY, active: false };
        });
        port.addEventListener('pointermove', (e) => {
            if (!panDrag || panDrag.id !== e.pointerId) return;
            if (!(e.buttons & 1)) { panDrag = null; paint(); return; }
            const dx = e.clientX - panDrag.lx, dy = e.clientY - panDrag.ly;
            if (!panDrag.active) {
                if (Math.hypot(dx, dy) < 3) return;
                panDrag.active = true;
                port.setPointerCapture?.(e.pointerId);
            }
            panDrag.lx = e.clientX;
            panDrag.ly = e.clientY;
            panBy(dx, dy);
        });
        const endPan = (e) => {
            if (panDrag && (!e || panDrag.id === e.pointerId)) {
                panDrag = null;
                paint();
            }
        };
        port.addEventListener('pointerup', endPan);
        port.addEventListener('pointercancel', endPan);
        port.addEventListener('lostpointercapture', endPan);
        port.addEventListener('dblclick', (e) => {
            const inFrame = Boolean(e.target?.closest?.('[data-frame]'));
            if (isFlatTerminalLocked() || (root.dataset?.live && inFrame) || root.hasAttribute?.('data-search') || isUiTarget(e.target)) return;
            if (isZoomedOrPanned()) {
                e.preventDefault();
                set(0, 0.28);
            }
        });
    }

    if (slider) {
        slider.oninput = () => {
            const b = port?.getBoundingClientRect?.() || { x: 0, y: 0, width: 1, height: 1 };
            set(+slider.value, 0, { clientX: b.x + b.width / 2, clientY: b.y + b.height / 2 });
        };
    }
    if (key) key.onclick = () => (onCycle ? onCycle() : set(isZoomedOrPanned() ? 0 : 1, 0.3));

    return {
        set,
        pose,
        panBy,
        recenter,
        setCycle(fn) { onCycle = fn; },
        isZoomedOrPanned,
        get zoom() { return zoom; },
        get scale() { return 2 ** zoom; },
        get x() { return x; },
        get y() { return y; },
    };
}

if (typeof module !== 'undefined') module.exports = thLens;
