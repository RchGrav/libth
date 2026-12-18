const {thCrtProfiles, thMonitorSvg, thOrchestrator, thStream} = globalThis;
// Embedded by src/rec/html.rs.
(() => {
    'use strict';
    const root = document.currentScript.parentElement;
    const $ = (sel) => root.querySelector(sel);
    const stage = $('[data-stage]'), lens=thLens(root,stage);
    const frame = $('[data-frame]'), canvas = $('canvas');
    const cursor = $('[data-cursor]'), button = $('[data-playback]'), speed = $('[data-speed] select');
    const seek = $('[data-scrub]'), time = $('[data-time]'), status = $('[role=status]');
    const size = $('[data-size] select'), sizeLabel = $('[data-size]'), crtBox = $('[data-crt] input');
    const jogSlider = $('[data-jog]'), jogSpeed = $('[data-jog-speed]');
    const nav = $('nav'), showControlsBtn = $('[data-show-controls]');
    const ctx = canvas.getContext('2d');
    const crtProfiles = thCrtProfiles;
    const crt = crtProfiles ? thCrt(frame, canvas) || thGlass(frame) : null;
    const monitorCtl = crt ? thMonitor(root, stage, frame, lens, () => { relayout(); controls?.sync(); }) : null;
    const lcd=typeof thLcd==='function'?thLcd(root,stage,frame,canvas,lens,()=>{relayout();controls?.sync();}):null;
    let controls;
    const bytes = (b64) => Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    const cssColor = (rgb) => '#' + rgb.toString(16).padStart(6, '0');
    const head = JSON.parse($('[data-th-head]').textContent);

    let theme, palette, foreground, background;
    function applyTheme(b64) {
        theme = bytes(b64);
        const rgb = (i) => cssColor((theme[i] << 16) | (theme[i + 1] << 8) | theme[i + 2]);
        palette = Array.from({length: 256}, (_, i) => rgb(6 + i * 3));
        foreground = rgb(0);
        background = rgb(3);
        root.style.setProperty('--terminal-bg', background);
    }
    applyTheme(head.theme);

    let segFrom = head.from || 0, segTo = head.to || 0, segWidths = head.widths || [];
    let duration = Math.max(0, segTo - segFrom), clipped = false;
    let loopPlayback = Boolean(head.loop);
    const autoplay = Boolean(head.autoplay);

    let recording, lines, source, liveSource = null, shown, elapsed = 0, playing = false;
    let rafId = 0, lastFrameTime = null, scrub = 0, lastFitCols = 0;
    let lastCursorBox = null, lastCursorShown = false;
    let padBounds = [0, 0, 1, 1], lastLayoutKey = '';
    let orchestrator = null;

    root._thCellAt = (clientX, clientY, targetF) => {
        const f = targetF || (source && source.f), box = f && frame.getBoundingClientRect();
        if (!box || !box.width || !box.height) return null;
        let nx = (clientX - box.left) / box.width, ny = (clientY - box.top) / box.height;
        if (lcd?.active||crt?.on) [nx,ny]=thPlane(frame,clientX,clientY);
        if (lcd?.active) [nx,ny]=lcd.invert(nx,ny);
        const [ux, uy] = crt && crt.on ? crt.screenUv(nx, ny) : [nx, ny], [px, py, pw, ph] = padBounds;
        const col=Math.floor((ux-px)*f.cols/pw+1e-5), row=Math.floor((uy-py)*f.rows/ph+1e-5);
        return col>=0&&col<f.cols&&row>=0&&row<f.rows?{col,row}:null;
    };

    const jog = thJog(jogSlider, jogSpeed, speed, (rate, fromJog) => {
        if (rate === 0) { if (playing) stop(); return; }
        if (fromJog && !playing && duration > 0 && !liveSource) start();
    });
    const initialSpeed = typeof head.speed === 'number' && Number.isFinite(head.speed) ? head.speed : 1;
    jog.setRate(initialSpeed, false);
    if (head.font === 0 || head.font === 'fit') {
        size.value = 'fit';
    } else if (typeof head.font === 'number' && head.font >= 8 && head.font <= 128) {
        const px = Math.round(head.font), key = String(px);
        if (![...size.options].some((o) => o.value === key)) {
            const opt = document.createElement('option');
            opt.value = key;
            opt.textContent = key;
            const before = [...size.options].find((o) => o.value !== 'fit' && Number(o.value) > px);
            size.insertBefore(opt, before || null);
        }
        size.value = key;
    }

    const color=thColors(()=>palette,cssColor);
    const fonts=thFonts;
    ctx.font = '100px ' + fonts;
    const cellRatio = ctx.measureText('M').width / 120;
    const fill = (x0, y0, x1, y1) => ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
    const drawShape = thShapes(ctx);
    const colorEmoji = /\p{Emoji_Presentation}|\uFE0F/u;

    function bounds() {
        const sw = stage.clientWidth, sh = stage.clientHeight;
        if(lcd?.active) return lcd.layout(sw,sh);
        return monitorCtl ? monitorCtl.layout(sw, sh, crtCtl.getAspect(), crt.on, crtCtl.hasMonitorBody(),
            crtCtl.getProfile(), crt.getParams().power) : {width: sw, height: sh, fitW: sw, fitH: sh};
    }
    function stageViewport() {
        const {fitW, fitH} = bounds();
        return crt?.on && crtCtl.getAspect() !== 'fit-browser' ? [fitW * .93, fitH * .91] : [fitW, fitH];
    }
    function relayout() { resize(); if (source) update(0); }

    function draw(everything) {
        const f = source && source.f;
        if (!f) return;
        const {cols, rows} = f, layers = f.s[f.active], glyphs = source.glyphs;
        const aspect = crtCtl ? crtCtl.getAspect() : '4:3', crtOn = Boolean(crt && crt.on);
        const ratio = window.devicePixelRatio || 1;
        const maxCellH = source === lines || source.logical ? cellHeight() : Infinity;
        const box = thBox(bounds(), cols, rows, cellRatio, maxCellH, crtOn, aspect, ratio);
        if (!box) return;
        const {boxW, boxH, pw: pixelsWide, ph: pixelsHigh, padX, padY, contentW, contentH} = box;
        if (crt) crt.setExternalHousing(crtCtl.hasMonitorBody());
        frame.style.width = boxW + 'px';
        frame.style.height = boxH + 'px';
        padBounds = [padX / pixelsWide, padY / pixelsHigh, contentW / pixelsWide, contentH / pixelsHigh];
        const layoutKey = `${pixelsWide}:${pixelsHigh}:${padX}:${padY}:${contentW}:${contentH}`;

        let all = everything === true || source.all || shown !== f || layoutKey !== lastLayoutKey;
        lastLayoutKey = layoutKey;
        if (canvas.width !== pixelsWide || canvas.height !== pixelsHigh) {
            canvas.width = pixelsWide;
            canvas.height = pixelsHigh;
            all = true;
        }
        shown = f;
        const edgeX = (c) => padX + Math.round(c * contentW / cols);
        const edgeY = (r) => padY + Math.round(r * contentH / rows);
        const line = Math.max(1, Math.round(contentH / rows / 16));
        const fontSize = contentH / rows / 1.2;
        const squeeze = (contentW / cols) < fontSize * cellRatio * 0.98;
        let dirty = all;
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        if (all && (padX > 0 || padY > 0 || contentW < pixelsWide || contentH < pixelsHigh)) {
            ctx.globalAlpha = 1; ctx.fillStyle = '#000000'; ctx.fillRect(0, 0, pixelsWide, pixelsHigh);
        }
        ctx.textBaseline = 'middle';
        ctx.textAlign = 'center';
        let font = '';
        for (let row = 0; row < rows; row++) {
            if (!all && !source.rows[row]) continue;
            dirty = true;
            source.rows[row] = 0;
            const y = edgeY(row), h = edgeY(row + 1) - y, first = row * cols;
            ctx.globalAlpha = 1;
            ctx.fillStyle = background;
            ctx.fillRect(padX, y, contentW, h);
            for (let column = 0; column < cols;) {
                const i = first + column, reverse = layers[3][i] & 16;
                const bg = reverse ? color(layers[1][i], foreground) : color(layers[2][i], background);
                let end = column + 1;
                while (end < cols && layers[2][first + end] === layers[2][i] &&
                    layers[1][first + end] === layers[1][i] && (layers[3][first + end] & 16) === reverse) end++;
                if (bg !== background) { ctx.fillStyle = bg; fill(edgeX(column), y, edgeX(end), y + h); }
                column = end;
            }
            for (let column = 0; column < cols; column++) {
                const i = first + column, attr = layers[3][i], flags = attr & 255, underline = attr >> 8 & 7;
                const text = glyphs[layers[0][i]];
                if (flags & 32 || (!text && !underline && !(flags & 192))) continue;
                const columns = Math.min(attr >> 12 & 3 || 1, cols - column);
                const x = edgeX(column), w = edgeX(column + columns) - x;
                const fg = flags & 16 ? color(layers[2][i], background) : color(layers[1][i], foreground);
                ctx.fillStyle = fg;
                ctx.globalAlpha = flags & 2 ? 0.6 : 1;
                if (text && text !== ' ' && !drawShape(text, x, y, w, h, line)) {
                    const next = `${flags & 4 ? 'italic ' : ''}${flags & 1 ? 'bold ' : ''}${fontSize}px ${fonts}`;
                    if (next !== font) ctx.font = font = next;
                    if (!squeeze && text.length === 1 && text < '\x7f') ctx.fillText(text, x + w / 2, y + h / 2);
                    else {
                        if (colorEmoji.test(text)) ctx.fillStyle = foreground;
                        ctx.fillText(text, x + w / 2, y + h / 2, w);
                        ctx.fillStyle = fg;
                    }
                }
                if (underline) {
                    if (layers[4][i]) ctx.fillStyle = color(layers[4][i], foreground);
                    ctx.fillRect(x, y + h - 2 * line, w, line);
                    ctx.fillStyle = fg;
                }
                if (flags & 64) ctx.fillRect(x, y + Math.round(h / 2), w, line);
                if (flags & 128) ctx.fillRect(x, y + line, w, line);
            }
        }
        ctx.globalAlpha = 1;
        source.all = false;
        return dirty;
    }
    function drawCursor(dtSec, dirty) {
        if (!source || !source.f) return;
        const {cols, rows, col, row, flags} = source.f, shape = flags >> 2;
        cursor.hidden = !(flags & 1) || col >= cols || row >= rows || (flags & 2 && elapsed % 1 >= 0.5);
        const [px, py, pw, ph] = padBounds;
        const left = px + (col / cols) * pw, top = py + ((row + (shape === 1 ? 0.85 : 0)) / rows) * ph;
        const width = ((shape === 2 ? 0.15 : 1) / cols) * pw, height = ((shape === 1 ? 0.15 : 1) / rows) * ph;
        Object.assign(cursor.style, {
            left: 100 * left + '%', top: 100 * top + '%', width: 100 * width + '%', height: 100 * height + '%',
        });
        lastCursorBox = [left, top, left + width, top + height];
        lastCursorShown = !cursor.hidden;
        if (lcd?.active) lcd.draw(lastCursorBox,lastCursorShown,dirty);
        else if (crt) crt.draw(lastCursorBox, lastCursorShown, dtSec);
    }

    const timeline=thTimeline(root,head,goToChapter);
    const pointer=typeof thPointer==='function'?thPointer(root,frame,()=>update(0)):null;
    function goToChapter(i) {
        if (!Number.isInteger(i)||!timeline.list[i]||liveSource) return false;
        search.resume();
        if (!loadSegmentData(i,null)) return false;
        timeline.notify();
        return true;
    }
    const search = typeof thSearch === 'undefined' ? thNoSearch() : thSearch(root, stage, frame, () => ({
        f: source.f, lines, rec: recording, at: segFrom + (elapsed - timeline.offset), start: segFrom, end: segTo,
        place: lines ? lines.place(segFrom + (elapsed - timeline.offset), recording?.starts || []) : {at: segFrom + (elapsed - timeline.offset), lines: false},
        smooth: elapsed < duration || clipped,
    }), () => update(0), (at) => {
        stop();
        elapsed = Math.max(0, Math.min(duration, timeline.offset + (at - segFrom)));
        update(0);
    }, fail);
    let originalAgent = root.dataset.agentHarness, originalMouse = root.dataset.mouseReporting;
    const surface=thSurface(stage,root,lens,()=>[source,liveSource||root.hasAttribute('data-search')?null:
        source===lines?lines:recording?.history],()=>{search.resume();update(0);},fail);

    function update(dtSec) {
        if (liveSource) {
            pointer?.paint(null);
            source = liveSource;
            if (sizeLabel) sizeLabel.toggleAttribute('data-spatial', true);
            thTerminalModes(root, source.f.extra, false, originalAgent, originalMouse);
            thScrollBar(root);
            drawCursor(dtSec || 0, draw());
            time.value = 'LIVE';
            return;
        }
        const next=timeline.single?timeline.index:timeline.locate(elapsed), changed=next!==timeline.index;
        if (changed&&!loadSegmentData(next,null,true)) throw Error('Missing chapter');
        const at = segFrom + (elapsed - timeline.offset);
        const place = lines ? lines.place(at, recording ? recording.starts : []) : {lines: false, at};
        source = place.lines ? lines : recording;
        size.disabled = source !== lines;
        if (sizeLabel) sizeLabel.toggleAttribute('data-spatial', source !== lines);
        if (source === lines && size.value === 'fit' && fitCols() !== lastFitCols) resize();
        source = search.show(source, lines, recording, place.at, elapsed < duration || (source === recording && clipped));
        thTerminalModes(root, source === recording && recording.f.extra, place.lines, originalAgent, originalMouse);
        if (source === recording) {
            recording.history ??= thHistory(recording);
            recording.history.select(root.dataset.mouseReporting === 'on');
            const fit = !crt?.on && !lcd?.active && !root.hasAttribute('data-search');
            const rows = Math.floor(stage.clientHeight * source.f.cols * cellRatio / Math.max(1, stage.clientWidth));
            if (!search.exact()) source = recording.history.view(fit ? rows : Infinity);
        }
        thScrollBar(root);
        const original = source;
        if(!place.lines) controls?.geometry(source.f.cols*cellRatio/source.f.rows);
        source = search.paint(source);
        drawCursor(dtSec || 0, draw());
        source = original;
        const mouse=recording&&!root.hasAttribute('data-search')&&!place.lines
            ? pointer?.read(recording,at) : null;
        pointer?.paint(mouse,source.f,padBounds,crt,lcd?.active?lcd:null,source.rowOffset);
        if (changed) timeline.notify();
        seek.value = elapsed;
        seek.style.setProperty('--pos', (duration ? 100 * elapsed / duration : 0) + '%');
        time.value = thFormatTimePair(elapsed, duration, jog.rate());
        time.title = elapsed.toFixed(2) + 's / ' + duration.toFixed(2) + 's';
    }

    function makeOrchestratorHost() {
        return {
            chapter:goToChapter,search: search.action, play: () => start(), pause: () => stop(),
            setSpeed: (r) => jog.setRate(r, false),
            setJog: jog.drive,
            seekSec: (s) => { search.resume(); elapsed = Math.max(0, Math.min(duration, s)); update(0); },
            setControlsVisible: (v) => { nav.hidden = !v || head.controls === 0; if (nav.hidden) crtCtl.closePanel(); },
            setShowControlsButton: (v) => { showControlsBtn.hidden = !v; },
            setScene: c => controls.scene(c),
            setAspect: (m) => crtCtl.setAspect(m), isCrtEnabled: () => Boolean(crt && crt.on),
            setCrtEnabled: (v) => {
                if (crt) { if(v) lcd?.show(false); crt.set(v); crtBox.checked = v; crtCtl.syncChrome(); relayout(); ensureLoop(); }
            },
            getCrtParams: () => (crt ? crt.getParams() : {}),
            setCrtParams: (p) => { if (crt) { crt.setParams(p); crtCtl.syncSliders(); ensureLoop(); } },
            setCrtProfile: (id, p) => crtCtl.applyProfile(id, p, 0),
            loadSegment: (i, seg) => loadSegmentData(i, seg),
        };
    }

    const crtCtl = thPlayerController({
        root, frame, crt, crtProfiles, head,
        hooks: {
            play: () => { if (jog.rate() === 0) jog.setRate(1, false); start(); }, pause: () => stop(),
            seek: (s) => { search.resume(); stop(); elapsed = Math.max(0, Math.min(duration, Number(s) || 0)); update(0); },
            setSpeed: (r) => jog.setRate(Number(r) || 0, false),
            setJog: jog.drive,
            setLoop: (on) => { loopPlayback = Boolean(on); },
            ensureLoop: () => ensureLoop(), redrawCursor: () => { if (source) drawCursor(0); },
            currentFrame: () => (source && source.f) || null,
            invalidateMonitor: () => { if (monitorCtl) monitorCtl.invalidate(); },
            onLayoutChanged: relayout,
            sync: () => controls?.sync(), close: () => controls?.close(),
            timeline,goToChapter,pointer,lcd,surface,lens,
            monitor: monitorCtl, scene: c => controls.scene(c), views: () => controls.choices.slice(),
            setLiveSource: (src) => {
                liveSource = src; root.dataset.live = src ? 'yes' : '';
                if (src) { stop(); status.hidden = true; source = src; update(0); ensureLoop(); }
                else if (recording || lines) update(0);
            },
            renderLive: (src) => { source = src; update(0); ensureLoop(); },
            getPlaybackState: () => ({
                chapter:timeline.index,playing, elapsed, duration, speed: jog.rate(), loop: loopPlayback,
                orchestrating: Boolean(orchestrator && orchestrator.isActive()),
            }),
            orchestrate: (spec) => {
                if (typeof thOrchestrator === 'undefined') return null;
                orchestrator = thOrchestrator(spec, makeOrchestratorHost(), crtProfiles);
                showControlsBtn.onclick = () => orchestrator.takeControl();
                orchestrator.start(); ensureLoop();
                return orchestrator;
            },
            takeControl: () => { if (orchestrator) orchestrator.takeControl(); },
        },
    });

    function shouldLoop() {
        return playing || crtCtl.hasActiveTween() || (orchestrator && orchestrator.isActive()) || (crt && crt.needsContinuousRender());
    }
    function ensureLoop() {
        if (!rafId && shouldLoop()) { lastFrameTime = null; rafId = requestAnimationFrame(tick); }
    }
    function start() {
        if (liveSource) return;
        search.resume();
        const rate = jog.rate();
        if (rate === 0 || duration === 0) return;
        if (elapsed === duration && rate > 0) elapsed = 0;
        if (elapsed === 0 && rate < 0) elapsed = duration;
        playing = true; button.lastChild.data = 'Pause'; button.setAttribute('data-playing', '');
        ensureLoop();
    }
    function stop() {
        playing = false; button.lastChild.data = 'Play'; button.removeAttribute('data-playing');
    }
    function fail(error) {
        stop();
        if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
        seek.disabled = speed.disabled = button.disabled = size.disabled = true;
        jog.setDisabled(true);
        status.hidden = false;
        status.textContent = 'Could not play this recording.';
        console.error(error);
    }

    function tick(now) {
        try {
            const dt = lastFrameTime === null ? 0 : Math.max(0, Math.min(0.25, (now - lastFrameTime) / 1000));
            lastFrameTime = now;
            const tweened = crtCtl.tickTween(dt);
            if (orchestrator && orchestrator.isActive()) orchestrator.tick(dt);
            if (playing) {
                const rate = jog.rate();
                if (rate === 0) {
                    stop();
                } else {
                    elapsed = Math.max(0, Math.min(duration, elapsed + dt * rate));
                    update(dt);
                    if (rate > 0 ? elapsed === duration : elapsed === 0) {
                        const handled = orchestrator && orchestrator.isActive() && orchestrator.onSegmentEnded();
                        if (!handled) {
                            if (loopPlayback && duration > 0) elapsed = rate > 0 ? 0 : duration;
                            else { stop(); update(0); }
                        }
                    }
                }
            } else if ((tweened || (crt && crt.on)) && lastCursorBox) {
                crt.draw(lastCursorBox, lastCursorShown, dt);
            }
            rafId = shouldLoop() ? requestAnimationFrame(tick) : 0;
        } catch (error) {
            fail(error);
        }
    }

    button.onclick = () => {
        if (playing) { stop(); return; }
        if (jog.rate() === 0) jog.setRate(1, false);
        start();
    };
    seek.oninput = () => {
        if (liveSource) return;
        search.resume();
        stop();
        elapsed = Number(seek.value);
        if (!scrub) scrub = requestAnimationFrame(() => {
            scrub = 0;
            try { update(0); } catch (error) { fail(error); }
        });
    };
    function fitCols() {
        const at = segFrom + (elapsed - timeline.offset);
        let w = 0;
        if (segWidths && segWidths.length) {
            w = segWidths[0][1];
            for (const [t, cols] of segWidths) if (t <= at) w = cols;
        }
        if (w <= 0) w = recording ? recording.width(at) : 0;
        if (w <= 0) w = lines ? lines.maxWidth() : 80;
        const fixedTube = crt?.on && crtCtl.getAspect() !== 'fit-browser';
        return fixedTube ? Math.max(80, w) : w;
    }
    function cellHeight() {
        if (size.value !== 'fit') return Number(size.value) * 1.2;
        const [vw, vh] = stageViewport();
        const cols = fitCols();
        const fit = vw ? vw / (cols * cellRatio) : 14 * 1.2;
        return Math.max(8 * 1.2, Math.min(128 * 1.2, fit, vh || fit));
    }
    function resize() {
        if (!lines) return;
        const [vw, vh] = stageViewport();
        const fixedTube = crt?.on && crtCtl.getAspect() !== 'fit-browser';
        const fit = size.value === 'fit' ? fitCols() : 0;
        lastFitCols = fit;
        const height = cellHeight(), width = height * cellRatio;
        const cols = fit && !fixedTube
            ? Math.max(1, Math.min(fit, Math.floor(vw / width + 1e-6)))
            : Math.max(1, Math.floor(vw / width + 1e-6));
        const rows = Math.max(1, Math.floor(vh / height));
        if (lines.cols !== cols || lines.height !== rows) lines.resize(cols, rows);
    }
    size.onchange = () => { resize(); try { update(0); } catch (e) { fail(e); } };
    new ResizeObserver(() => {
        root.style.setProperty('--room', Math.max(48, stage.clientHeight - 18) + 'px');
        try { relayout(); } catch (e) { fail(e); }
    }).observe(stage);
    root.tabIndex = 0;
    root.onkeydown = (event) => {
        if (liveSource || (event.target !== root && event.target !== document.body)) return;
        const step = {ArrowLeft: -0.0625, ArrowRight: 0.0625}[event.key];
        if (event.key === ' ') button.click();
        else if (step) {
            search.resume();
            stop();
            elapsed = Math.max(0, Math.min(duration, (Math.round(elapsed / 0.0625) * 0.0625) + step));
            try { update(0); } catch (e) { fail(e); }
        } else return;
        event.preventDefault();
    };

    const segment=thSegments(root,bytes);
    function loadSegmentData(idx, segMeta, drawing=false) {
        const meta=timeline.list[idx];
        if (!meta) return false;
        const {rec,ln}=segment(idx);
        if (!rec && !ln) return false;
        search.reset(idx);
        timeline.enter(idx,!!segMeta);
        recording=rec; lines=ln;
        originalAgent=meta.agent===undefined?originalAgent:meta.agent?'yes':'no';
        originalMouse=meta.reporting===undefined?originalMouse:meta.reporting?'on':'off';
        if (meta.theme) applyTheme(meta.theme);
        segFrom = meta.from + (segMeta?.startSec || 0);
        segTo = segMeta?.endSec!=null?meta.from+Number(segMeta.endSec):meta.to;
        clipped = meta.clipped || segTo < meta.to;
        segWidths = meta.widths || [];
        duration = segMeta?Math.max(0,segTo-segFrom):timeline.total;
        if (!drawing) elapsed=timeline.offset;
        shown = null;
        if (lines) resize();
        seek.max = duration;
        seek.disabled = speed.disabled = button.disabled = duration === 0;
        jog.setDisabled(duration === 0);
        if (!drawing) update(0);
        return true;
    }

    try {
        const hasStatic = loadSegmentData(0, null);
        if (hasStatic) status.hidden = true; else status.textContent = 'Waiting for stream…';
        controls = thControls(root, monitorCtl, crt, crtCtl,lcd,relayout,lens);
        if(lcd&&!monitorCtl&&(!(Number(root.dataset.views)&1)||head.startLcd)) controls.scene({view:'lcd'});
        crtCtl.initFromHead();
        if (source) update(0);
        crtCtl.registerPublicApi(crtCtl.createPublicApi());
        const presEl = root.querySelector('[data-th-presentation]');
        const presCfg = presEl ? JSON.parse(presEl.textContent) : (head.presentation || null);
        if (hasStatic && presCfg && typeof thOrchestrator !== 'undefined') {
            orchestrator = thOrchestrator(presCfg, makeOrchestratorHost(), crtProfiles);
            showControlsBtn.onclick = () => orchestrator.takeControl();
            orchestrator.start(); ensureLoop();
        } else {
            const vis = head.controlVisibility || (nav.hidden ? 'hidden' : 'always');
            if (vis === 'button') {
                nav.hidden = true; showControlsBtn.hidden = false;
                showControlsBtn.onclick = () => { nav.hidden = false; showControlsBtn.hidden = true; };
            } else if (vis === 'hidden' || vis === 'on-complete') {
                nav.hidden = showControlsBtn.hidden = true;
            }
            if (hasStatic && autoplay && duration > 0 && jog.rate() !== 0) start();
            ensureLoop();
        }
    } catch (error) { fail(error); }
})();
