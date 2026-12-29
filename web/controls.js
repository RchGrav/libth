// Letterbox screen recordings. Reflow logical text at the full-case scale,
// so camera zoom never changes the number of columns.
function thBox(bounds, cols, rows, cellRatio, maxCellH, crtOn, aspect, ratio) {
    let { width: boxW, height: boxH, fitH } = bounds;
    if (!boxW || !boxH) return null;
    const logical = Number.isFinite(maxCellH),
        fixed = bounds.lcd || crtOn && aspect !== 'fit-browser';
    if (!crtOn&&!bounds.lcd) {
        const height = Math.min(maxCellH, boxH / rows, boxW / (cols * cellRatio));
        boxW = cols * height * cellRatio;
        boxH = rows * height;
    }
    let pw = Math.max(1, Math.round(boxW * ratio)),
        ph = Math.max(1, Math.round(boxH * ratio));
    const cap = 4096;
    if (pw > cap || ph > cap) {
        const k = cap / Math.max(pw, ph);
        pw = Math.max(1, Math.round(pw * k));
        ph = Math.max(1, Math.round(ph * k));
    }
    let contentW = pw,
        contentH = ph;
    if (fixed) {
        const h = Math.min(
            (ph * (bounds.lcd?1:0.91)) / rows,
            (pw * (bounds.lcd?1:0.93)) / (cols * cellRatio),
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

function thControls(root, monitor, crt, ctl,lcd,refresh,lens,head) {
    const $ = (s) => root.querySelector(s),
        panel = $('[data-options]'),
        open = $('[data-settings]');
    const mask = Number(root.dataset.views),
        terminal = !!(mask & 1),
        names = monitor?.names || [];
    const view = $('[data-view]'),
        group = $('[data-crt-group]'),
        angle = $('[data-camera]');
    const choices = [...(terminal?['terminal']:[]),...names,...(lcd?['lcd']:[])];
    let auto=false, zoomStop=0, aiView=Boolean(head?.aiView ?? head?.agentView);

    const visible = !$('label[data-crt]').hidden && !!(lcd||monitor);
    if(!visible) root.dataset.controls=0;
    view.parentNode.hidden = choices.length <= 1;
    for (const name of choices) {
        const label = name === 'terminal' ? 'Terminal' : name === 'lcd' ? 'LCD' : cases.get(name).label;
        view.add(new Option(label, name));
    }
    const aiLbl = document.createElement('label');
    aiLbl.dataset.agentToggle = '';
    aiLbl.innerHTML = '<input type="checkbox" data-agent-view> AI View';
    panel.prepend(aiLbl);
    const agentBox = aiLbl.firstChild;
    agentBox.checked = aiView;
    agentBox.onchange = () => {
        aiView = agentBox.checked;
        sync();
        refresh();
    };
    if (visible) {
        if (names.length>1) view.add(new Option('CRT · Auto','auto'));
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
    function applyMonitorStop(stop, duration = 0.3) {
        zoomStop = stop;
        const mode = lcd?.active ? 'lcd' : crt?.on ? 'crt' : 'terminal';
        if (stop === 0 || mode === 'terminal') {
            delete root.dataset.presetTitle;
            if (lens.pose) lens.pose(0, 0, 0, duration); else lens.set(0, duration);
            return;
        }
        const port = root.querySelector('[data-stage]')?.parentElement?.getBoundingClientRect?.();
        const targetEl = mode === 'lcd'
            ? (stop === 1 ? root.querySelector('[data-lcd]') : root.querySelector('[data-frame]'))
            : root.querySelector('[data-frame]');
        const rect = targetEl?.getBoundingClientRect?.();
        if (!port?.width || !port?.height || !rect?.width || !rect?.height) {
            if (lens.pose) lens.pose(stop === 1 ? 0.35 : 0.65, 0, 0, duration);
            return;
        }
        const [padW, padH, fill] = mode === 'lcd'
            ? (stop === 1 ? [1.0, 1.0, 0.94] : [1.05, 1.08, 0.94])
            : (stop === 1 ? [1.18, 1.22, 0.94] : [1.05, 1.07, 0.95]);
        const sCur = lens.scale || 1;
        const portCx = port.left + port.width / 2, portCy = port.top + port.height / 2;
        const w0 = (rect.width / sCur) * padW, h0 = (rect.height / sCur) * padH;
        const dx0 = ((rect.left + rect.width / 2 - portCx) - (lens.x || 0) * port.width) / sCur;
        const dy0 = ((rect.top + rect.height / 2 - portCy) - (lens.y || 0) * port.height) / sCur;
        const sNext = Math.max(1.06, Math.min(2.6, fill * Math.min(port.width / Math.max(1, w0), port.height / Math.max(1, h0))));
        const zNext = Math.log2(sNext);
        const tx = -(sNext * dx0) / port.width, ty = -(sNext * dy0) / port.height;
        root.dataset.presetTitle = stop === 1
            ? 'Zoom: Bezel fit (click for Screen fit, 0 reset)'
            : 'Zoom: Screen fit (click for Full monitor, 0 reset)';
        if (lens.pose) lens.pose(zNext, tx, ty, duration); else lens.set(zNext, duration);
    }
    lens.setCycle?.(() => applyMonitorStop((zoomStop + 1) % 3, 0.3));
    function sync() {
        const on = !!crt?.on, display=lcd?.active;
        const mode = display?'lcd':on ? auto?'auto':monitor.view : 'terminal';
        view.value = mode;
        agentBox.checked = aiView;
        root.dataset.aiView = aiView ? 'on' : '';
        root.dataset.viewMode = (mode === 'terminal' && !aiView) ? 'terminal' : 'monitor';
        angle.hidden = !visible || (!display && !ctl.hasMonitorBody());
        group.hidden = !visible || !on;
        $('[data-fit-toggle]').hidden = mode === 'terminal' && !aiView;
        open.hidden = false;
    }
    let ratio=1;
    function geometry(r) {
        ratio=r;
        lcd?.fit(r);
        if (auto&&crt?.on) {
            const next=preferred();
            if(next!==monitor.view) scene({view:'auto'});
        }
    }
    function preferred() {
        return ratio>Math.sqrt(64/27)&&names.includes('wide')?'wide':names.find(n=>n!=='wide')||names[0];
    }
    function scene(c={}) {
        let {view:name,zoom,angle:degrees,duration}=c;
        const wasFlat = !crt?.on && !lcd?.active;
        if (c.aiView !== undefined || c.agentView !== undefined) {
            aiView = Boolean(c.aiView ?? c.agentView);
            agentBox.checked = aiView;
        }
        if (name === 'agent' || name === 'ai') {
            aiView = true;
            agentBox.checked = true;
            name = (lcd?.active || crt?.on) ? undefined : 'terminal';
        }
        if(name==='auto'&&!names.length) return false;
        if(name!==undefined&&name!=='auto'&&!choices.includes(name)) return false;
        if(name!==undefined) auto=name==='auto';
        if(name==='auto') name=preferred();
        if(name==='lcd'||(!name&&lcd?.active)){
            const entering=!lcd.active;
            if(c.preset&&!lcd.info().presets.includes(c.preset)) return false;
            if(name&&zoom===undefined){zoomStop=0;delete root.dataset.presetTitle;if(lens.pose) lens.pose(0,0,0,duration??0.28);else lens.set(0,duration??0.28);}
            else lens.set(zoom,duration);
            if(crt?.on) ctl.disable();
            lcd.show(true);
            const doReveal = entering && (c.reveal ?? wasFlat) && c.reveal !== false;
            if(doReveal){
                lcd.set({flat:1});
                lcd.set({...c,flat:0,duration:c.duration??1.15});
            }else if(!lcd.set(c)) return false;
            sync();
            return true;
        }
        if (name === 'terminal') {
            zoomStop = 0; delete root.dataset.presetTitle;
            root.dataset.viewMode = aiView ? 'monitor' : 'terminal';
            if (lcd?.active) lcd.show(false);
            if (crt?.on) ctl.disable();
            if (lens.pose) lens.pose(0, 0, 0, duration ?? 0.28); else lens.set(0, duration ?? 0.28);
            refresh();
            sync();
            return true;
        }
        if(name&&zoom===undefined){zoomStop=0;delete root.dataset.presetTitle;if(lens.pose) lens.pose(0,0,0,duration??0.28);else lens.set(0,duration??0.28);}
        else lens.set(zoom,duration);
        if(name&&lcd?.active){lcd.show(false);refresh();}
        if (name&&monitor) {
            const doReveal = (c.reveal ?? wasFlat) && c.reveal !== false && (c.duration === undefined || c.duration > 0);
            const dur = doReveal ? (c.duration ?? 1.1) : (c.duration || 0);
            monitor.select(name);
            ctl.setAspect(name === 'wide' ? '16:9' : '4:3');
            ctl.setMonitorBody(true);
            if (!crt.on || c.reveal === true) {
                ctl.applyProfile(ctl.getProfile() === 'modern' ? 'classic' : ctl.getProfile(), undefined, dur);
                if (doReveal && monitor.morph) monitor.morph(1, 0, dur);
            } else if (monitor.morph) {
                monitor.morph(0, 0, 0);
            }
        }
        if (degrees !== undefined || c.tilt!==undefined) monitor?.camera(degrees, duration, c.tilt);
        sync();
        if (!name) refresh();
        return true;
    }
    view.onchange = () => scene({view:view.value,reveal:!crt?.on&&!lcd?.active});
    $('[data-angle]').oninput=e=>scene({angle:+e.target.value});
    $('[data-home]').onclick=()=>{zoomStop=0;delete root.dataset.presetTitle;scene({zoom:0,angle:0,tilt:0,duration:.36});};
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
    // Leave the text label as the last child for playback and search updates.
    $('[data-playback]').insertAdjacentHTML('afterbegin',
        '<svg width="30" height="30" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="12" fill="currentColor"/><g stroke="#11231d"><path fill="#11231d" stroke-width="2" stroke-linejoin="round" d="M9 7.5 16.8 12 9 16.5Z"/><path stroke-linecap="round" stroke-width="2.6" d="M9.4 7.8v8.4m5.2-8.4v8.4"/></g></svg>');
    const glassIcon='M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0M15 15l6 6';
    const glyphs = {
        find: glassIcon,
        settings: 'M3 7h4m4 0h10M3 17h10m4 0h4M11 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0M17 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0',
        full: 'M4 9V4h5m6 0h5v5m0 6v5h-5m-6 0H4v-5',
        display: 'M3 4h18v13H3zM8 21h8m-4-4v4',
        'fit-toggle': glassIcon+'M7 10h6M10 7v6',
    };
    for (const [name, d] of Object.entries(glyphs)) {
        $('[data-' + name + ']').insertAdjacentHTML(
            'afterbegin',
            `<svg width="19" height="19" viewBox="0 0 24 24" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.8" d="${d}"/></svg>`
        );
    }
    sync();
    const setAiView = (on) => {
        aiView = Boolean(on);
        agentBox.checked = aiView;
        sync();
        refresh();
    };
    return {
        geometry, sync, scene, choices,
        isAiView: () => aiView,
        setAiView,
        isAgentView: () => aiView,
        setAgentView: setAiView,
        cycleZoom: () => applyMonitorStop((zoomStop + 1) % 3, 0.3),
        resetZoom: () => { zoomStop = 0; delete root.dataset.presetTitle; },
        close: () => toggle(false),
    };
}

function thNoSearch() {
    return {
        reset() {},
        show(s, a, sm) {
            s.show(a, sm);
            return s;
        },
        paint: (s) => s,
        action() {},
        exact: () => null,
        resume() {},
        isFiltering: () => false,
        snapScrub: (s) => s,
        stepFrame: () => null,
        paintTrack() {},
    };
}

if (typeof module !== 'undefined') module.exports = { thBox };
