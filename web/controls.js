// Letterbox screen recordings. Reflow logical text at the full-case scale,
// so camera zoom never changes the number of columns.
function thBox(bounds, cols, rows, cellRatio, maxCellH, crtOn, aspect, ratio) {
    let { width: boxW, height: boxH, fitH } = bounds;
    if (!boxW || !boxH) return null;
    const logical = Number.isFinite(maxCellH),
        fixed = crtOn && aspect !== 'fit-browser';
    if (!crtOn) {
        const height = Math.min(maxCellH, boxH / rows, boxW / (cols * cellRatio));
        boxW = cols * height * cellRatio;
        boxH = rows * height;
    }
    const pw = Math.max(1, Math.round(boxW * ratio)),
        ph = Math.max(1, Math.round(boxH * ratio));
    let contentW = pw,
        contentH = ph;
    if (fixed) {
        const h = Math.min(
            (ph * 0.91) / rows,
            (pw * 0.93) / (cols * cellRatio),
            logical ? (maxCellH * ph) / fitH : Infinity
        );
        contentW = Math.max(1, Math.round(cols * cellRatio * h));
        contentH = Math.max(1, Math.round(rows * h));
    }
    return {
        boxW,
        boxH,
        pw,
        ph,
        padX: Math.floor((pw - contentW) / 2),
        padY: Math.floor((ph - contentH) / 2),
        contentW,
        contentH,
    };
}

function thControls(root, monitor, crt, ctl) {
    const $ = (s) => root.querySelector(s),
        panel = $('[data-options]'),
        open = $('[data-settings]');
    const mask = Number(root.dataset.views),
        terminal = !!(mask & 1),
        names = monitor?.names || [];
    const view = $('[data-view]'),
        group = $('[data-crt-group]'),
        angle = $('[data-camera]');
    const choices = terminal ? ['terminal', ...names] : names;
    const visible = !$('label[data-crt]').hidden && !!monitor;
    view.parentNode.hidden = !visible || choices.length === 1;
    if (visible) {
        for (const name of choices)
            view.add(new Option(name === 'terminal' ? 'Terminal' : cases.get(name).label, name));
        if (!terminal) {
            $('label[data-crt]').hidden = true;
            $('[data-crt-profile] option[value=modern]')?.remove();
        }
        for (const opt of [...$('[data-aspect]').options]) {
            if (
                opt.value === '16:9' ? !names.includes('wide') : opt.value === '4:3' && names.every((n) => n === 'wide')
            )
                opt.remove();
        }
    } else group.hidden = true;
    function sync() {
        const on = !!crt?.on;
        const fit = $('[data-fit-toggle]');
        fit.title = monitor?.zoom >= 0.99 ? 'Show whole monitor' : 'Fit screen';
        fit.setAttribute('aria-label', fit.title);
        view.value = on ? monitor.view : 'terminal';
        angle.hidden = !visible || !ctl.hasMonitorBody();
        group.hidden = !visible || !on;
        $('[data-fit-toggle]').hidden = angle.hidden;
        open.hidden = $('[data-th-jog]').hidden && $('[data-size]').hidden && group.hidden;
    }
    function scene({ view: name, zoom, angle: degrees, duration } = {}) {
        if (!monitor) return name === 'terminal';
        if (name !== undefined && !choices.includes(name)) return false;
        if (name === 'terminal') {
            if (crt.on) ctl.disable();
        } else if (name) {
            monitor.select(name);
            ctl.setAspect(name === 'wide' ? '16:9' : '4:3');
            ctl.setMonitorBody(true);
            if (!crt.on) ctl.applyProfile(ctl.getProfile() === 'modern' ? 'classic' : ctl.getProfile());
        }
        if (zoom !== undefined || degrees !== undefined) monitor.camera(zoom, degrees, duration);
        sync();
        return true;
    }
    view.onchange = () => scene({ view: view.value });
    $('[data-fit-toggle]').onclick = () => scene({ zoom: monitor.zoom >= 0.99 ? 0 : 1, angle: 0, duration: 0.36 });
    function toggle(on) {
        panel.hidden = !on;
        open.setAttribute('aria-expanded', String(on));
    }
    open.onclick = () => toggle(panel.hidden);
    root.addEventListener('pointerdown', (e) => {
        if (!panel.contains(e.target) && !open.contains(e.target)) toggle(false);
    });
    root.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && !panel.hidden) {
            toggle(false);
            open.focus();
        }
    });
    const full = $('[data-full]');
    full.hidden = !document.fullscreenEnabled || $('[data-playback]').hidden;
    full.onclick = () => (document.fullscreenElement === root ? document.exitFullscreen() : root.requestFullscreen());
    const glyphs = {
        settings: 'M3 7h4m4 0h10M3 17h10m4 0h4M11 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0M17 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0',
        full: 'M4 9V4h5m6 0h5v5m0 6v5h-5m-6 0H4v-5',
        display: 'M3 4h18v13H3zM8 21h8m-4-4v4',
        'fit-toggle': 'M16 10a6 6 0 1 1-12 0 6 6 0 1 1 12 0M15 15l6 6M7 10h6M10 7v6',
    };
    for (const [name, d] of Object.entries(glyphs)) {
        $('[data-' + name + ']').insertAdjacentHTML(
            'afterbegin',
            `<svg width="19" height="19" viewBox="0 0 24 24" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.8" d="${d}"/></svg>`
        );
    }
    sync();
    return { sync, scene, choices, close: () => toggle(false) };
}

function thNoSearch() {
    return {
        reset() {},
        show(s, l, r, a, sm) {
            s.show(a, sm);
            return s;
        },
        paint: (s) => s,
        action() {},
        exact: () => null,
        resume() {},
    };
}
