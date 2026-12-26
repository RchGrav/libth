// A single optical zoom and 2D drag-pan lens shared by all player views.
// Offsets (x, y) are fractions of the viewport so resizing preserves focus.
// `onSettle` fires after zoom changes settle so vector fonts re-rasterize crisply.
function thLens(root, stage, onSettle) {
    const slider = root.querySelector('[data-zoom]'), key = root.querySelector('[data-fit-toggle]');
    const port = stage.parentElement;
    let zoom = 0, x = 0, y = 0, baseScale = 1, anim = 0, settleTimer = 0, panDrag = null, onCycle = null;
    let wheelZoom = false, manualPan = false, clickCand = null;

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
        const eff = scale / baseScale;
        stage.style.transform = Math.abs(eff - 1) < 1e-4
            ? `translate(${100 * x}%,${100 * y}%)`
            : `translate(${100 * x}%,${100 * y}%) scale(${eff})`;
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

    function setBaseScale(s) {
        const next = Number.isFinite(s) && s > 0 ? s : 1;
        if (Math.abs(next - baseScale) < 1e-4) return;
        baseScale = next;
        paint();
    }

    function scheduleSettle(immediate) {
        if (!onSettle) return;
        clearTimeout(settleTimer);
        if (immediate) onSettle();
        else settleTimer = setTimeout(() => { settleTimer = 0; onSettle(); }, 80);
    }

    const cancelRaf = (id) => { if (id && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(id); };
    const reqRaf = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : 0);

    function screenIdealPan(zTarget) {
        if (zTarget <= 0) return [0, 0];
        const box = port?.getBoundingClientRect?.();
        const surf = root.hasAttribute?.('data-lcd-on') && root.querySelector?.('[data-surface]');
        const sRect = surf?.getBoundingClientRect?.();
        const fRect = (sRect?.width && sRect?.height)
            ? sRect : root.querySelector?.('[data-frame]')?.getBoundingClientRect?.();
        if (!box?.width || !box?.height || !fRect?.width || !fRect?.height) return [0, 0];
        const sCur = 2 ** zoom, bw = box.width, bh = box.height;
        const portCx = box.left + bw / 2, portCy = box.top + bh / 2;
        const dx0 = ((fRect.left + fRect.width / 2 - portCx) - x * bw) / sCur;
        const dy0 = ((fRect.top + fRect.height / 2 - portCy) - y * bh) / sCur;
        const w0 = (fRect.width / sCur) * 1.05, h0 = (fRect.height / sCur) * 1.07;
        const sFit = Math.max(1.18, Math.min(2.6, 0.95 * Math.min(bw / Math.max(1, w0), bh / Math.max(1, h0))));
        const zRamp = Math.max(0.25, Math.min(0.85, Math.log2(sFit)));
        const u = Math.min(1, Math.max(0, zTarget / zRamp)), w = u * (2 - u);
        const sNext = 2 ** zTarget;
        return [w * (-(sNext * dx0) / bw), w * (-(sNext * dy0) / bh)];
    }

    function set(z, duration, e) {
        if (!Number.isFinite(z)) return;
        manualPan = false;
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
            if (t === 1 && zoom <= 0 && baseScale !== 1) baseScale = 1;
            paint();
            if (t === 1) scheduleSettle(dur > 0 || Math.abs(zoom - a) > 0.25);
        }
        step(start);
    }

    function pose(z, tx = 0, ty = 0, duration = 0.3) {
        if (!Number.isFinite(z)) return;
        manualPan = false;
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
            if (t === 1 && zoom <= 0 && baseScale !== 1) baseScale = 1;
            paint();
            if (t === 1) scheduleSettle(dur > 0 || Math.abs(zoom - a) > 0.25);
        }
        step(start);
    }

    function zoomTo(zRaw, duration = 0) {
        if (!Number.isFinite(zRaw)) return;
        if (isFlatTerminalLocked()) { wheelZoom = false; pose(0, 0, 0, 0); return; }
        delete root.dataset.presetTitle;
        const z = Math.max(-1, Math.min(2, zRaw));
        const [ix1, iy1] = screenIdealPan(z);
        let tx = ix1, ty = iy1;
        if (manualPan) {
            const [ix0, iy0] = screenIdealPan(zoom);
            let rx = x - ix0, ry = y - iy0;
            if (z <= 0) {
                if (zoom > 0) { rx = 0; ry = 0; manualPan = false; }
                else if (z < zoom) {
                    const k = (1 + z) / Math.max(1e-3, 1 + zoom);
                    rx *= k; ry *= k;
                    if (k <= 1e-3) manualPan = false;
                } else if (z > zoom) {
                    const k = (-z) / Math.max(1e-3, -zoom);
                    rx *= k; ry *= k;
                    if (k <= 1e-3) manualPan = false;
                }
            } else if (z < zoom) {
                const k = z / Math.max(1e-3, zoom);
                rx *= k; ry *= k;
            } else if (z > zoom) {
                const k = 2 ** (z - zoom);
                rx *= k; ry *= k;
            }
            tx = ix1 + rx; ty = iy1 + ry;
        }
        if (!(duration > 0)) {
            cancelRaf(anim);
            anim = 0;
            zoom = z;
            [x, y] = clampPan(tx, ty, 2 ** z);
            if (zoom <= 0 && baseScale !== 1) baseScale = 1;
            paint();
            scheduleSettle(false);
        } else {
            const keepManual = manualPan;
            pose(z, tx, ty, duration);
            manualPan = keepManual;
        }
    }

    function panBy(dxPx, dyPx) {
        if (isFlatTerminalLocked()) return;
        if (dxPx || dyPx) manualPan = true;
        const box = port?.getBoundingClientRect?.();
        const bw = box?.width || 1, bh = box?.height || 1;
        [x, y] = clampPan(x + dxPx / bw, y + dyPx / bh, 2 ** zoom);
        paint();
    }

    function recenter(duration = 0.28) {
        manualPan = false;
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
        return Boolean(target?.closest?.('nav, [data-hw], [data-show-controls], [data-search-ui], button, input, select'));
    }

    const wheelHost = root?.addEventListener ? root : port;
    if (wheelHost && wheelHost.addEventListener) {
        wheelHost.addEventListener('pointerdown', (e) => {
            if (isFlatTerminalLocked() || !e.isPrimary || e.button || root.hasAttribute?.('data-search') || isUiTarget(e.target)) {
                clickCand = null;
                return;
            }
            clickCand = { id: e.pointerId, x: e.clientX, y: e.clientY, outside: !e.target?.closest?.('[data-frame]') };
        });
        wheelHost.addEventListener('pointerup', (e) => {
            if (!clickCand || clickCand.id !== e.pointerId) return;
            const c = clickCand;
            clickCand = null;
            if (!isFlatTerminalLocked() && Math.hypot(e.clientX - c.x, e.clientY - c.y) < 5) {
                wheelZoom = c.outside;
            }
        });
        wheelHost.addEventListener('pointercancel', (e) => {
            if (clickCand && clickCand.id === e.pointerId) clickCand = null;
        });
        wheelHost.addEventListener('wheel', (e) => {
            if (isFlatTerminalLocked()) { wheelZoom = false; return; }
            if (!wheelZoom || !e.deltaY || root.hasAttribute?.('data-search') || isUiTarget(e.target)) return;
            e.preventDefault();
            e.stopImmediatePropagation?.();
            e.stopPropagation?.();
            const raw = e.deltaMode === 1 ? e.deltaY * 0.04 : e.deltaMode === 2 ? e.deltaY * 0.5 : e.deltaY * 0.0015;
            const dz = -Math.max(-0.35, Math.min(0.35, raw));
            zoomTo(zoom + dz, 0);
        }, { capture: true, passive: false });
    }

    if (port && port.addEventListener) {
        port.addEventListener('pointerdown', (e) => {
            if (isFlatTerminalLocked() || e._thClaimed || !e.isPrimary || (e.button !== 0 && e.button !== 1) || root.hasAttribute?.('data-search')) return;
            if (isUiTarget(e.target)) return;
            const inFrame = Boolean(e.target?.closest?.('[data-frame]'));
            // Plain primary drag inside [data-frame] belongs to terminal text selection.
            if (inFrame && !e.altKey && e.button !== 1) return;
            if (!isZoomedOrPanned() && !e.shiftKey && !e.altKey && e.button !== 1) return;
            // Yield unshifted bezel/edge drags to monitor.js (CRT housing) and lcd.js (panel pivot/rig).
            const hasHousing = Boolean(root.hasAttribute?.('data-housing') || root.hasAttribute?.('data-lcd-on'));
            if (hasHousing && !inFrame && !e.shiftKey && e.button !== 1 && zoom <= 1e-3) return;
            panDrag = { id: e.pointerId, lx: e.clientX, ly: e.clientY, active: false };
        });
        port.addEventListener('pointermove', (e) => {
            if (!panDrag || panDrag.id !== e.pointerId) return;
            if (!(e.buttons & 5)) { panDrag = null; paint(); return; }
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
        slider.oninput = () => zoomTo(+slider.value, 0);
    }
    if (key) key.onclick = () => (onCycle ? onCycle() : set(isZoomedOrPanned() ? 0 : 1, 0.3));

    return {
        set,
        pose,
        zoomTo,
        panBy,
        recenter,
        setBaseScale,
        setCycle(fn) { onCycle = fn; },
        isZoomedOrPanned,
        get wheelZoom() { return wheelZoom && !isFlatTerminalLocked(); },
        get baseScale() { return baseScale; },
        get zoom() { return zoom; },
        get scale() { return 2 ** zoom; },
        get x() { return x; },
        get y() { return y; },
    };
}

if (typeof module !== 'undefined') module.exports = thLens;
