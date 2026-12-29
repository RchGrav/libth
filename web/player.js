const {thCrtProfiles, thMonitorSvg, thOrchestrator} = globalThis;
(() => {
    'use strict';
    const root = document.currentScript.parentElement;
    const $ = (sel) => root.querySelector(sel);
    const stage = $('[data-stage]'), lens = thLens(root, stage, () => {
        if (!source) return;
        lens.setBaseScale?.((crt?.on || lcd?.active) ? Math.max(1, lens.scale) : 1);
        relayout();
        drawCursor(0, draw(true));
    });
    const frame = $('[data-frame]'), canvas = $('canvas');
    const cursor = $('[data-cursor]'), button = $('[data-playback]'), speed = $('[data-speed] select');
    const seek = $('[data-scrub]'), time = $('[data-time]'), status = $('[role=status]');
    const size = $('[data-size] select'), sizeLabel = $('[data-size]'), crtBox = $('[data-crt] input');
    const jogSlider = $('[data-jog]'), jogSpeed = $('[data-jog-speed]');
    const nav = $('nav'), showControlsBtn = $('[data-show-controls]'), hideControlsBtn = $('[data-hide-controls]');
    const ctx = canvas.getContext('2d'), crtProfiles = thCrtProfiles;
    const crt = crtProfiles ? thCrt(frame, canvas) || thGlass(frame) : null;
    const monitorCtl = crt ? thMonitor(root, stage, frame, lens, () => { relayout(); controls?.sync(); }) : null;
    const lcd = typeof thLcd === 'function' ? thLcd(root, stage, frame, canvas, lens, () => { relayout(); controls?.sync(); }) : null;
    let theme, palette, foreground, background, controls, inspector = null;
    const bytes = (b64) => Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
    const cssColor = (rgb) => '#' + rgb.toString(16).padStart(6, '0');
    const head = JSON.parse($('[data-th-head]').textContent);

    const applyTheme = (b64) => {
        theme = bytes(b64);
        const rgb = (i) => cssColor((theme[i] << 16) | (theme[i + 1] << 8) | theme[i + 2]);
        palette = Array.from({length: 256}, (_, i) => rgb(6 + i * 3));
        foreground = rgb(0); background = rgb(3);
        root.style.setProperty('--terminal-bg', background);
    };
    applyTheme(head.theme);
    let segFrom = head.from || 0, segTo = head.to || 0, segWidths = head.widths || [];
    let duration = Math.max(0, segTo - segFrom), clipped = false, loopPlayback = Boolean(head.loop);
    const autoplay = Boolean(head.autoplay), advanceClock = thJog.clock(), skipIdle = thJog.idle($);
    let recording, source, liveSource = null, livePinot = null, liveSession = null, shown, elapsed = 0, playing = false, savedLiveRate = null;
    let rafId = 0, lastFrameTime = null, scrub = 0, lastFitCols = 0, textCols = 0, textRows = 0;
    let lastCursorBox = null, lastCursorShown = false, padBounds = [0, 0, 1, 1], lastLayoutKey = '', orchestrator = null;

    root._thCellAt = (clientX, clientY, targetF) => {
        const f = targetF || (source && source.f), box = f && frame.getBoundingClientRect();
        if (!box || !box.width || !box.height) return null;
        let nx = (clientX - box.left) / box.width, ny = (clientY - box.top) / box.height;
        if (lcd?.active || crt?.on) [nx, ny] = thPlane(frame, clientX, clientY);
        if (lcd?.active) [nx, ny] = lcd.invert(nx, ny);
        const [ux, uy] = crt && crt.on ? crt.screenUv(nx, ny) : [nx, ny], [px, py, pw, ph] = padBounds;
        const fc = (ux - px) * f.cols / pw + 1e-5, fr = (uy - py) * f.rows / ph + 1e-5;
        const col = Math.floor(fc), row = Math.floor(fr);
        if (col < 0 || col >= f.cols || row < 0 || row >= f.rows) return null;
        const fx = Math.max(0, Math.min(15, Math.floor((fc - col) * 16))), fy = Math.max(0, Math.min(15, Math.floor((fr - row) * 16)));
        return {col, row, subcellQ4: (fx << 4) | fy};
    };

    const jog = thJog(jogSlider, jogSpeed, speed, (rate, fromJog) => {
        if (rate === 0) { if (playing) stop(); return; }
        if (fromJog && rate > 0 && liveSession?.isLive?.()) return;
        if (fromJog && !playing && duration > 0 && (!liveSource || livePinot)) start();
    });
    jog.setRate(typeof head.speed === 'number' && Number.isFinite(head.speed) ? head.speed : 1, false);
    if (head.font === 0 || head.font === 'fit') size.value = 'fit';
    else if (typeof head.font === 'number' && head.font >= 8 && head.font <= 128) {
        const px = Math.round(head.font), key = String(px);
        if (![...size.options].some((o) => o.value === key)) {
            const opt = new Option(key, key);
            size.insertBefore(opt, [...size.options].find((o) => o.value !== 'fit' && Number(o.value) > px) || null);
        }
        size.value = key;
    }

    const color = thColors(() => palette), fonts = thFonts;
    ctx.font = '100px ' + fonts;
    const cellRatio = ctx.measureText('M').width / 120, drawShape = thShapes(ctx);
    const colorEmoji = /\p{Emoji_Presentation}|\uFE0F/u;

    function bounds() {
        const sw = stage.clientWidth, sh = stage.clientHeight;
        if (lcd?.active) return lcd.layout(sw, sh);
        return monitorCtl ? monitorCtl.layout(sw, sh, crtCtl.getAspect(), crt.on, crtCtl.hasMonitorBody(), crtCtl.getProfile(), crt.getParams().power) : {width: sw, height: sh, fitW: sw, fitH: sh};
    }
    const stageViewport = () => { const {fitW, fitH} = bounds(); return crt?.on && crtCtl.getAspect() !== 'fit-browser' ? [fitW * .93, fitH * .91] : [fitW, fitH]; };
    function relayout() { inspector?.syncLayout(); resize(); if (source) update(0); }

    let currentMouse = null;
    const isFullscreenTerminal = () => document.fullscreenElement === root && !(crt && crt.on) && !lcd?.active;
    function draw(everything) {
        const f = source && source.f;
        if (!f) return;
        const aspect = crtCtl ? crtCtl.getAspect() : '4:3', crtOn = Boolean(crt && crt.on);
        if (crt) crt.setExternalHousing(crtCtl.hasMonitorBody());
        const agentOn = Boolean(controls?.isAgentView?.());
        const res = thDrawCanvas({
            ctx, canvas, frame, source, bounds: bounds(), cols: f.cols, rows: f.rows,
            cellRatio, maxCellH: (isFullscreenTerminal() || crtOn || lcd?.active) ? Infinity : ((livePinot || recording?.history?.terminal()) && !size.disabled ? cellHeight() : Infinity),
            crtOn, aspect, baseRatio: window.devicePixelRatio || 1, scale: isFullscreenTerminal() ? 1 : lens.scale,
            background, foreground, color, fonts, drawShape, colorEmoji, everything, shown, lastLayoutKey,
            agentView: agentOn, agentTarget: agentOn ? inspector?.getTarget() : null,
            mouse: currentMouse, rowOffset: source.rowOffset || 0,
            selection: selection?.range || null, highlight: search.needle?.() || '',
        });
        if (!res) return false;
        padBounds = res.padBounds; lastLayoutKey = res.layoutKey; shown = res.shown;
        return res.dirty;
    }
    function drawCursor(dtSec, dirty) {
        if (!source || !source.f) return;
        const {cols, rows, col, row, flags} = source.f, [px, py, pw, ph] = padBounds;
        const aiOn = Boolean(controls?.isAgentView?.());
        const liveIdle = Boolean((liveSource && !playing) || aiOn), shape = (flags >> 2) & 3;
        cursor.hidden = !(flags & 1) || col >= cols || row >= rows || (!liveIdle && (flags & 2) && elapsed % 1 >= 0.5);
        const blink = Boolean(liveSource && !playing && !aiOn && (flags & 2) && !cursor.hidden);
        cursor.toggleAttribute?.('data-blink', blink);
        if (blink && dirty) { cursor.style.animation = 'none'; void cursor.offsetWidth; cursor.style.animation = ''; }
        const left = px + (col / cols) * pw, top = py + ((row + (shape === 1 ? 0.85 : 0)) / rows) * ph;
        const width = ((shape === 2 ? 0.15 : 1) / cols) * pw, height = ((shape === 1 ? 0.15 : 1) / rows) * ph;
        Object.assign(cursor.style, { left: 100 * left + '%', top: 100 * top + '%', width: 100 * width + '%', height: 100 * height + '%' });
        lastCursorBox = [left, top, left + width, top + height];
        lastCursorShown = !cursor.hidden;
        if (lcd?.active) lcd.draw(lastCursorBox, lastCursorShown, dirty);
        else if (crt) crt.draw(lastCursorBox, lastCursorShown, dtSec);
    }

    const timeline = thTimeline(root, head, goToChapter);
    const pointer = typeof thPointer === 'function' ? thPointer(root, frame, () => update(0)) : null;
    function goToChapter(i) {
        if (!Number.isInteger(i) || !timeline.list[i] || liveSource) return false;
        search.resume(); if (!loadSegmentData(i, null)) return false; timeline.notify(); return true;
    }
    const search = typeof thSearch === 'undefined' ? thNoSearch() : thSearch(root, stage, frame, () => ({
        f: source.f, rec: recording, at: livePinot ? elapsed : segFrom + (elapsed - timeline.offset),
        start: livePinot ? 0 : segFrom, end: livePinot ? duration : segTo,
        smooth: livePinot ? false : (elapsed < duration || clipped),
        palette: () => palette, foreground: () => foreground, background: () => background,
        liveSnapshot: () => (livePinot ? livePinot.exportSearchSnapshot() : null),
    }), () => update(0), (at) => {
        stop();
        if (liveSession && livePinot) {
            elapsed = Math.max(0, Math.min(duration, at)); liveSession.seek(elapsed);
            if (typeof thPinotFocusHit === 'function') thPinotFocusHit(livePinot.displaySource(), search.exact());
        } else elapsed = Math.max(0, Math.min(duration, timeline.offset + (at - segFrom)));
        update(0);
    }, fail);
    let originalAgent = root.dataset.agentHarness, originalMouse = root.dataset.mouseReporting;
    const selection = typeof thSelection === 'function' ? thSelection(root, frame, () => source,
        (e) => Boolean(liveSource && !livePinot?.detached && ((source?.f?.mouseMode || 0) & 7) && !e.shiftKey),
        () => { if (source) drawCursor(0, draw(true)); }) : null;
    const surface = thSurface(stage, root, lens, () => [source, liveSource || root.hasAttribute('data-search') ? null : recording?.history], () => { search.resume(); update(0); }, fail);

    function syncLiveTimeline(endSec) {
        if (!livePinot || typeof thSyncLiveTimeline !== 'function') return;
        const r = thSyncLiveTimeline({seek, jog, time, button, speed}, endSec, liveSession && liveSession.isLive(), elapsed, duration, jog.rate());
        duration = r.duration; elapsed = r.elapsed;
        search.paintTrack?.(elapsed, duration);
    }

    function fitSpatial(src) {
        if (!src?.spH || (src.spFl & 1) || !src.resizeViewport) return;
        const [width, height] = stageViewport();
        if (!width || !height) return;
        const rows = livePinot && (src === livePinot || src === livePinot.preview)
            ? Math.max(src.spH, textRows || src.f.rows)
            : Math.max(src.spH, Math.floor(height * src.grid.cols * cellRatio / width));
        if (rows !== src.f.rows) src.resizeViewport(src.wPlay, rows);
    }
    function update(dtSec) {
        if (liveSource) {
            source = livePinot && typeof livePinot.displaySource === 'function' ? livePinot.displaySource() : liveSource;
            fitSpatial(source);
            size.disabled = false;
            sizeLabel?.toggleAttribute('data-spatial', false);
            controls?.geometry(source.f.cols * cellRatio / Math.max(1, source.f.rows));
            thTerminalModes(root, source.f.extra, originalAgent, originalMouse, source.f);
            thScrollBar(root);
            const isRewound = Boolean(livePinot && source !== livePinot);
            const liveMouse = (isRewound || controls?.isAgentView?.()) && livePinot && !root.hasAttribute('data-search')
                ? pointer?.read(source, isRewound ? elapsed : livePinot.endNs / 1e9) : null;
            currentMouse = liveMouse;
            if (livePinot && source?.syncSpinners) {
                source.syncSpinners(isRewound ? elapsed : source.liveSpinnerSec(performance.now()));
            }
            const original = source;
            source = search.paint(source);
            drawCursor(dtSec || 0, draw());
            source = original;
            pointer?.paint((isRewound && !controls?.isAgentView?.()) ? liveMouse : null, source.f, padBounds, crt, lcd?.active ? lcd : null, source.rowOffset || 0);
            inspector?.sync(source, currentMouse);
            if (livePinot) syncLiveTimeline(livePinot.endNs / 1e9);
            else time.value = 'LIVE';
            return;
        }
        const next = timeline.single ? timeline.index : timeline.locate(elapsed), changed = next !== timeline.index;
        if (changed && !loadSegmentData(next, null, true)) throw Error('Missing chapter');
        const at = segFrom + (elapsed - timeline.offset);
        source = search.show(recording, at, elapsed < duration || clipped);
        fitSpatial(recording);
        size.disabled = true;
        sizeLabel?.toggleAttribute('data-spatial', true);
        thTerminalModes(root, recording.f.extra, originalAgent, originalMouse, recording.f);
        controls?.geometry(source.f.cols * cellRatio / source.f.rows);
        recording.history ??= thPinotHistory(recording);
        recording.history.select(root.dataset.mouseReporting === 'on');
        const [width, height] = stageViewport();
        const rows = Math.floor(height * source.f.cols * cellRatio / Math.max(1, width));
        const grid = recording.history.terminal() && (root.dataset.agentHarness === 'yes' || (thFrameFlags(recording.f) & 64));
        if (recording.history.terminal() && !grid && !recording.spH) {
            size.disabled = false;
            sizeLabel?.toggleAttribute('data-spatial', false);
            if (!textCols || (size.value === 'fit' && fitCols() !== lastFitCols)) resize();
        }
        if (!search.exact()) source = root.hasAttribute('data-search')
            ? recording.history.view() : grid ? recording.history.view(Math.max(1, rows), recording.f.cols)
            : recording.history.view(textRows || rows, textCols || source.f.cols);
        thScrollBar(root);
        const mouse = recording && !root.hasAttribute('data-search')
            ? pointer?.read(recording, at, clipped ? Infinity : segTo) : null;
        currentMouse = mouse;
        const original = source;
        source = search.paint(source);
        drawCursor(dtSec || 0, draw());
        source = original;
        pointer?.paint(controls?.isAgentView?.() ? null : mouse, source.f, padBounds, crt, lcd?.active ? lcd : null, source.rowOffset);
        inspector?.sync(source, currentMouse);
        if (changed) timeline.notify();
        seek.value = elapsed;
        seek.style.setProperty('--pos', (duration ? 100 * elapsed / duration : 0) + '%');
        search.paintTrack?.(elapsed, duration);
        time.value = thFormatTimePair(elapsed, duration, jog.rate());
        time.title = elapsed.toFixed(2) + 's / ' + duration.toFixed(2) + 's';
    }

    function makeOrchestratorHost() {
        return {
            chapter: goToChapter, search: search.action, play: () => start(), pause: () => stop(),
            setSpeed: (r) => jog.setRate(r, false), setJog: jog.drive,
            seekSec: (s) => { search.resume(); elapsed = Math.max(0, Math.min(duration, s)); update(0); },
            setControlsVisible: (v) => { nav.hidden = !v || head.controls === 0; if (nav.hidden) crtCtl.closePanel(); },
            setShowControlsButton: (v) => { showControlsBtn.hidden = !v; }, setScene: c => controls.scene(c),
            setAgentView: (on) => controls?.setAgentView?.(Boolean(on)),
            setAspect: (m) => crtCtl.setAspect(m), isCrtEnabled: () => Boolean(crt && crt.on),
            setCrtEnabled: (v) => { if (crt) { if (v) lcd?.show(false); crt.set(v); crtBox.checked = v; crtCtl.syncChrome(); relayout(); ensureLoop(); } },
            getCrtParams: () => (crt ? crt.getParams() : {}),
            setCrtParams: (p) => { if (crt) { crt.setParams(p); crtCtl.syncSliders(); ensureLoop(); } },
            setCrtProfile: (id, p) => crtCtl.applyProfile(id, p, 0), loadSegment: (i, seg) => loadSegmentData(i, seg),
        };
    }

    const crtCtl = thPlayerController({
        root, frame, crt, crtProfiles, head,
        hooks: {
            play: () => { if (jog.rate() === 0) jog.setRate(1, false); start(); }, pause: () => stop(),
            seek: (s) => { search.resume(); stop(); elapsed = Math.max(0, Math.min(duration, Number(s) || 0)); update(0); },
            setSpeed: (r) => jog.setRate(Number(r) || 0, false), setJog: jog.drive,
            setLoop: (on) => { loopPlayback = Boolean(on); },
            ensureLoop: () => ensureLoop(), redrawCursor: () => { if (source) drawCursor(0); },
            currentFrame: () => (source && source.f) || null,
            invalidateMonitor: () => { if (monitorCtl) monitorCtl.invalidate(); },
            onLayoutChanged: relayout, sync: () => controls?.sync(), close: () => controls?.close(),
            timeline, goToChapter, pointer, lcd, surface, lens, monitor: monitorCtl,
            scene: c => controls.scene(c), views: () => controls.choices.slice(), cycleZoom: () => controls?.cycleZoom?.(),
            isAgentView: () => Boolean(controls?.isAgentView?.()),
            setAgentView: (on) => controls?.setAgentView?.(Boolean(on)),
            setLiveSource: (src) => {
                liveSource = src; livePinot = src && typeof src.exportSearchSnapshot === 'function' ? src : null;
                root.dataset.live = src ? 'yes' : '';
                if (src) { stop(); status.hidden = true; source = src; if (livePinot) syncLiveTimeline(livePinot.endNs / 1e9); update(0); ensureLoop(); }
                else if (recording) update(0);
            },
            renderLive: (src) => {
                source = src; shown = null;
                if (src && livePinot && src !== livePinot && src.liveBeat !== undefined) elapsed = src.liveBeat / 16;
                update(0); ensureLoop();
            },
            onLiveTimeline: (endSec) => syncLiveTimeline(endSec),
            onLiveHistory: () => search.onLiveHistory?.(),
            onCatchupState: (active) => {
                if (active) { if (savedLiveRate === null) savedLiveRate = jog.rate() || 1; jog.setRate(1024, false); ensureLoop(); }
                else if (savedLiveRate !== null) { jog.setRate(savedLiveRate, false); savedLiveRate = null; }
            },
            getPlaybackState: () => ({ chapter: timeline.index, playing, elapsed, duration, speed: jog.rate(), loop: loopPlayback, orchestrating: Boolean(orchestrator && orchestrator.isActive()) }),
            orchestrate: (spec) => {
                if (typeof thOrchestrator === 'undefined') return null;
                orchestrator = thOrchestrator(spec, makeOrchestratorHost(), crtProfiles);
                showControlsBtn.onclick = () => orchestrator.takeControl();
                orchestrator.start(); ensureLoop(); return orchestrator;
            },
            takeControl: () => { if (orchestrator) orchestrator.takeControl(); },
        },
    });

    const shouldLoop = () => playing || Boolean(liveSession?.isCatchingUp?.()) || Boolean(livePinot && !playing && livePinot.displaySource?.()?.hasActiveSpinners?.()) || crtCtl.hasActiveTween() || (orchestrator && orchestrator.isActive()) || (crt && crt.needsContinuousRender());
    const ensureLoop = () => { if (!rafId && shouldLoop()) { lastFrameTime = performance.now(); rafId = requestAnimationFrame(tick); } };
    function start() {
        if (liveSource && !livePinot) return;
        search.resume();
        const rate = jog.rate();
        if (rate === 0 || duration === 0) return;
        const mFrames = search.matchFrames?.();
        if (liveSession?.isLive?.()) {
            if (mFrames?.length) { liveSession.detachLive(); elapsed = mFrames[0].at / 1e9; }
            else if (rate > 0) { elapsed = 0; liveSession.seek(0, false); }
            else liveSession.detachLive();
        } else if (mFrames?.length) {
            if (rate > 0 && elapsed >= mFrames[mFrames.length - 1].at / 1e9 - 1e-6) elapsed = mFrames[0].at / 1e9;
            else if (rate < 0 && elapsed <= mFrames[0].at / 1e9 + 1e-6) elapsed = mFrames[mFrames.length - 1].at / 1e9;
        } else {
            if (elapsed === duration && rate > 0) elapsed = 0;
            if (elapsed === 0 && rate < 0) elapsed = duration;
        }
        playing = true; button.lastChild.data = 'Pause'; button.setAttribute('data-playing', '');
        ensureLoop();
    }
    const stop = () => { playing = false; button.lastChild.data = 'Play'; button.removeAttribute('data-playing'); };
    function fail(error) {
        stop(); if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
        seek.disabled = speed.disabled = button.disabled = size.disabled = true; jog.setDisabled(true);
        status.hidden = false; status.textContent = 'Could not play this recording.'; console.error(error);
    }

    document.addEventListener('visibilitychange', () => { lastFrameTime = null; });
    function tick(now) {
        try {
            const dt = document.hidden || lastFrameTime === null ? 0 : Math.max(0, (now - lastFrameTime) / 1000);
            const previousTime = lastFrameTime; lastFrameTime = now;
            const tweened = crtCtl.tickTween(dt);
            if (orchestrator && orchestrator.isActive()) orchestrator.tick(dt);
            if (liveSession?.isCatchingUp?.()) {
                liveSession.tickCatchup(dt);
            } else if (playing) {
                const rate = jog.rate();
                if (rate === 0) stop();
                else {
                    const hitStep = search.stepPlay?.(elapsed, dt, rate, loopPlayback);
                    if (hitStep) {
                        elapsed = hitStep.sec;
                        if (livePinot && liveSession) liveSession.seek(elapsed, false);
                        else if (recording?.seekBeat) recording.playRate = Math.abs(rate);
                        if (hitStep.ended) stop();
                        update(dt);
                    } else {
                        const target = advanceClock(elapsed, duration, rate, dt ? previousTime : now, now);
                        if (livePinot && liveSession) {
                            const res = thJog.liveStep(livePinot, elapsed, target, $('[data-idle]'));
                            if (res.atLiveEdge) { stop(); liveSession.snapLive(); update(0); }
                            else { elapsed = res.elapsed; liveSession.seek(elapsed, false); update(dt); if (rate < 0 && !elapsed) { stop(); update(0); } }
                        } else {
                            elapsed = skipIdle(recording, elapsed, target, timeline.offset, segFrom, segTo);
                            if (recording?.seekBeat) recording.playRate = Math.abs(rate);
                            update(dt);
                            if ((rate > 0 ? elapsed === duration : !elapsed) && !(orchestrator?.isActive() && orchestrator.onSegmentEnded())) {
                                if (loopPlayback && duration > 0) elapsed = rate > 0 ? 0 : duration;
                                else { stop(); update(0); }
                            }
                        }
                    }
                }
            } else if (livePinot && !playing && livePinot.displaySource?.()?.hasActiveSpinners?.()) {
                const ls = livePinot.displaySource();
                if (ls.syncSpinners(ls.liveSpinnerSec(now))) drawCursor(dt, draw());
            } else if ((tweened || (crt && crt.on)) && lastCursorBox) {
                crt.draw(lastCursorBox, lastCursorShown, dt);
            }
            rafId = shouldLoop() ? requestAnimationFrame(tick) : 0;
        } catch (error) { fail(error); }
    }

    button.onclick = () => { if (playing) stop(); else { if (jog.rate() === 0) jog.setRate(1, false); start(); } };
    seek.onpointerdown = () => { seek.dataset.dragging = '1'; };
    const endSeekDrag = () => {
        if (!seek.dataset.dragging) return;
        delete seek.dataset.dragging;
        const target = search.isFiltering?.() ? search.snapScrub(Number(seek.value)) : Number(seek.value);
        elapsed = target; seek.value = target;
        if (liveSession && livePinot) { liveSession.seek(target, !search.isFiltering?.()); syncLiveTimeline(livePinot.endNs / 1e9); }
    };
    seek.onpointerup = seek.onpointercancel = seek.onchange = endSeekDrag;
    seek.oninput = () => {
        if (liveSource && !liveSession) return;
        search.resume(); stop();
        elapsed = search.isFiltering?.() ? search.snapScrub(Number(seek.value)) : Number(seek.value);
        seek.value = elapsed;
        if (liveSession && livePinot) {
            seek.style.setProperty('--pos', (duration ? 100 * elapsed / duration : 0) + '%');
            liveSession.seek(elapsed, !seek.dataset.dragging && !search.isFiltering?.());
            syncLiveTimeline(livePinot.endNs / 1e9); return;
        }
        if (!scrub) scrub = requestAnimationFrame(() => { scrub = 0; try { update(0); } catch (error) { fail(error); } });
    };
    function fitCols() {
        const at = segFrom + (elapsed - timeline.offset);
        let w = 0;
        if (segWidths && segWidths.length) { w = segWidths[0][1]; for (const [t, cols] of segWidths) if (t <= at) w = cols; }
        if (w <= 0) w = source?.grid?.cols || livePinot?.arch?.cols || recording?.arch?.cols || (recording ? recording.width(at) : 0);
        return (crt?.on && crtCtl.getAspect() !== 'fit-browser') ? Math.max(80, w || 80) : (w || 80);
    }
    function cellHeight() {
        if (size.value !== 'fit') return Number(size.value) * 1.2;
        const [vw, vh] = stageViewport();
        const fit = vw ? vw / (fitCols() * cellRatio) : 14 * 1.2;
        return Math.max(8 * 1.2, Math.min(128 * 1.2, fit, vh || fit));
    }
    function resize() {
        const [vw, vh] = stageViewport();
        const fixedTube = crt?.on && crtCtl.getAspect() !== 'fit-browser';
        lastFitCols = size.value === 'fit' ? fitCols() : 0;
        const height = cellHeight(), width = height * cellRatio;
        textCols = lastFitCols && !fixedTube && !livePinot ? Math.max(1, Math.min(lastFitCols, Math.floor(vw / width + 1e-6))) : Math.max(1, Math.floor(vw / width + 1e-6));
        textRows = Math.max(1, Math.floor(vh / height));
        if (livePinot && liveSession?.sendResize && !fixedTube && !lcd?.active) { livePinot.resizeViewport(textCols, textRows); liveSession.sendResize(textRows, textCols, Math.round(vw), Math.round(vh)); }
    }
    size.onchange = () => { resize(); try { update(0); } catch (e) { fail(e); } };
    document.addEventListener('fullscreenchange', () => { if (isFullscreenTerminal()) lens.set(0, 0); try { relayout(); } catch (e) { fail(e); } });
    new ResizeObserver(() => {
        root.style.setProperty('--room', Math.max(48, stage.clientHeight - 18) + 'px');
        try { relayout(); } catch (e) { fail(e); }
    }).observe(stage);
    root.tabIndex = 0;
    root.onkeydown = (event) => {
        if (liveSource || (event.target !== root && event.target !== document.body)) return;
        const step = {ArrowLeft: -0.0625, ArrowRight: 0.0625}[event.key];
        if (event.key === ' ') button.click();
        else if (event.key === '0') { controls?.resetZoom?.(); lens.set(0, 0.28); }
        else if (step) {
            search.resume(); stop();
            const jumped = search.isFiltering?.() ? search.stepFrame?.(elapsed, step > 0 ? 1 : -1) : null;
            elapsed = jumped ?? Math.max(0, Math.min(duration, (Math.round(elapsed / 0.0625) * 0.0625) + step));
            try { update(0); } catch (e) { fail(e); }
        } else return;
        event.preventDefault();
    };

    const segment = thSegments(root, bytes);
    function loadSegmentData(idx, segMeta, drawing = false) {
        const meta = timeline.list[idx];
        if (!meta) return false;
        const {rec} = segment(idx);
        if (!rec) return false;
        search.reset(idx);
        timeline.enter(idx, !!segMeta);
        recording = rec;
        recording.endNs = Math.round(meta.to * 1e9);
        originalAgent = meta.agent === undefined ? originalAgent : meta.agent ? 'yes' : 'no';
        originalMouse = meta.reporting === undefined ? originalMouse : meta.reporting ? 'on' : 'off';
        if (meta.theme) applyTheme(meta.theme);
        segFrom = meta.from + (segMeta?.startSec || 0);
        segTo = segMeta?.endSec != null ? meta.from + Number(segMeta.endSec) : meta.to;
        clipped = meta.clipped || segTo < meta.to;
        segWidths = meta.widths || [];
        duration = segMeta ? Math.max(0, segTo - segFrom) : timeline.total;
        if (!drawing) elapsed = timeline.offset;
        shown = null; seek.max = duration;
        seek.disabled = speed.disabled = button.disabled = duration === 0;
        jog.setDisabled(duration === 0);
        if (!drawing) update(0);
        return true;
    }

    try {
        const hasStatic = loadSegmentData(0, null);
        if (hasStatic) status.hidden = true; else status.textContent = 'Waiting for stream…';
        controls = thControls(root, monitorCtl, crt, crtCtl, lcd, relayout, lens, head);
        if (typeof thAgentInspector === 'function') {
            inspector = thAgentInspector({
                root, frame, head,
                isEnabled: () => Boolean(controls?.isAgentView?.()),
                setEnabled: (on) => controls?.setAgentView?.(Boolean(on)),
                getPalette: () => ({ color, fg: foreground, bg: background }),
                getLiveSession: () => liveSession,
                onTargetChange: () => { if (source) { drawCursor(0, draw(true)); inspector.sync(source, currentMouse); } },
            });
        }
        if (lcd && !monitorCtl && (!(Number(root.dataset.views) & 1) || head.startLcd)) controls.scene({view: 'lcd'});
        crtCtl.initFromHead();
        if (source) update(0);
        crtCtl.registerPublicApi(crtCtl.createPublicApi());
        if (head.live && head.wsUrl && typeof thConnectLive === 'function') {
            controls.scene({view: 'terminal'});
            const conn = thConnectLive(root.thPlayer, head, status);
            if (conn) { liveSession = conn.session; livePinot = conn.session.pinot; resize(); }
        }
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
                if (hideControlsBtn) { hideControlsBtn.hidden = false; hideControlsBtn.onclick = () => { crtCtl.closePanel(); nav.hidden = true; showControlsBtn.hidden = false; root.querySelector('[data-pinot-ime]')?.focus?.({preventScroll: true}); }; }
                showControlsBtn.onclick = () => { nav.hidden = false; showControlsBtn.hidden = true; };
            } else if (vis === 'hidden' || vis === 'on-complete') {
                nav.hidden = showControlsBtn.hidden = true;
            }
            if (hasStatic && autoplay && duration > 0 && jog.rate() !== 0) start();
            ensureLoop();
        }
    } catch (error) { fail(error); }
})();
