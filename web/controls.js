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
    const pw = Math.max(1, Math.round(boxW * ratio)),
        ph = Math.max(1, Math.round(boxH * ratio));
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

function thControls(root, monitor, crt, ctl,lcd,refresh,lens) {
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
    let auto=false;

    const visible = !$('label[data-crt]').hidden && !!(lcd||monitor);
    if(!visible) root.dataset.controls=0;
    view.parentNode.hidden = !visible || choices.length === 1;
    if (visible) {
        for (const name of choices)
            view.add(new Option(name === 'terminal' ? 'Terminal' : name==='lcd'?'LCD':cases.get(name).label, name));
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
    function sync() {
        const on = !!crt?.on, display=lcd?.active;
        view.value = display?'lcd':on ? auto?'auto':monitor.view : 'terminal';
        angle.hidden = !visible || (!display && !ctl.hasMonitorBody());
        group.hidden = !visible || !on;
        $('[data-fit-toggle]').hidden = angle.hidden;
        open.hidden = $('[data-th-jog]').hidden && $('[data-size]').hidden && group.hidden && !display && root.querySelector('[data-mouse]')?.parentElement.hidden!==false;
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
        if(name==='auto'&&!names.length) return false;
        if(name!==undefined&&name!=='auto'&&!choices.includes(name)) return false;
        if(name!==undefined) auto=name==='auto';
        if(name==='auto') name=preferred();
        if(name==='lcd'||(!name&&lcd?.active)){
            const entering=!lcd.active;
            if(c.preset&&!lcd.info().presets.includes(c.preset)) return false;
            lens.set(zoom,duration);
            if(crt?.on) ctl.disable();
            lcd.show(true);
            if(entering&&c.reveal&&ratio>=1&&(c.mode||lcd.info().mode).toLowerCase()==='transition'){
                lcd.set({flat:1});
                lcd.set({...c,flat:0,duration:c.duration??1.25});
            }else if(!lcd.set(c)) return false;
            sync();
            return true;
        }
        lens.set(zoom,duration);
        if(name&&lcd?.active){lcd.show(false);refresh();}
        if (name === 'terminal') {
            if (crt?.on) ctl.disable();
        } else if (name&&monitor) {
            monitor.select(name);
            ctl.setAspect(name === 'wide' ? '16:9' : '4:3');
            ctl.setMonitorBody(true);
            if (!crt.on) ctl.applyProfile(ctl.getProfile() === 'modern' ? 'classic' : ctl.getProfile());
        }
        if (degrees !== undefined || c.tilt!==undefined) monitor?.camera(degrees, duration, c.tilt);
        sync();
        return true;
    }
    view.onchange = () => scene({view:view.value,reveal:view.value==='lcd'&&!crt?.on});
    $('[data-angle]').oninput=e=>scene({angle:+e.target.value});
    $('[data-home]').onclick=()=>scene({zoom:0,angle:0,tilt:0,duration:.36});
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
    return { geometry, sync, scene, choices, close: () => toggle(false) };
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

// A single optical zoom for all views. The point under the wheel stays
// fixed. Offsets are fractions of the viewport so resizing preserves focus.
function thLens(root,stage) {
    const slider=root.querySelector('[data-zoom]'), key=root.querySelector('[data-fit-toggle]');
    let zoom=0,x=0,y=0,anim;
    function set(z,duration,e){
        if(!Number.isFinite(z)) return;
        cancelAnimationFrame(anim);
        z=Math.max(-1,Math.min(2,z));
        const start=performance.now(),a=zoom,u=x,v=y;
        const box=stage.parentElement.getBoundingClientRect();
        const dx=e?(e.clientX-box.left)/box.width-.5:0,dy=e?(e.clientY-box.top)/box.height-.5:0;
        function step(now){
            let t=duration>0&&!matchMedia('(prefers-reduced-motion: reduce)').matches?
                Math.min(1,Math.max(0,(now-start)/(1000*duration))):1;
            if(t<1) anim=requestAnimationFrame(step);
            t=t*t*(3-2*t);
            zoom=t===1?z:a+(z-a)*t;
            const k=2**(zoom-a);
            x=e?dx+(u-dx)*k:u*(1-t);
            y=e?dy+(v-dy)*k:v*(1-t);
            stage.style.transform=`translate(${100*x}%,${100*y}%) scale(${2**zoom})`;
            slider.value=zoom;
            slider.setAttribute('aria-valuetext',(2**zoom).toFixed(2)+'×');
            key.title=zoom||x||y?'Reset zoom':'Zoom in';
            key.setAttribute('aria-label',key.title);
        }
        step(start);
    }
    slider.oninput=()=>{
        const b=stage.parentElement.getBoundingClientRect();
        set(+slider.value,0,{clientX:b.x+b.width/2,clientY:b.y+b.height/2});
    };
    key.onclick=()=>set(zoom||x||y?0:1,.3);
    return {set,get zoom(){return zoom;},get scale(){return 2**zoom;}};
}
