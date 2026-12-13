// Embedded by src/rec/html.rs.
(() => {
    'use strict';
    const root = document.currentScript.parentElement;
    const $ = (sel) => root.querySelector(sel);
    const stage = $('figure'), frame = $('[data-frame]'), canvas = $('canvas');
    const cursor = $('[data-cursor]'), button = $('[data-playback]'), speed = $('[data-speed] select');
    const seek = $('[data-scrub]'), time = $('[data-time]'), status = $('[role=status]');
    const size = $('[data-size] select'), crtBox = $('[data-crt] input');
    const crtProfileSel = $('[data-crt-profile]'), crtTuneBtn = $('[data-crt-tune]');
    const crtPanel = $('[data-crt-panel]'), crtSlidersEl = $('[data-crt-sliders]');
    const crtResetBtn = $('[data-crt-reset]'), crtCloseBtn = $('[data-crt-close]');
    const jogSlider = $('[data-jog]'), jogSpeed = $('[data-jog-speed]');
    const nav = $('nav'), showControlsBtn = $('[data-show-controls]');
    const ctx = canvas.getContext('2d');
    const crtProfiles = typeof thCrtProfiles !== 'undefined' ? thCrtProfiles : null;
    const crt = thCrt(frame, canvas);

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

    let recording, lines, source, shown, elapsed = 0, playing = false;
    let rafId = 0, lastFrameTime = null, scrub = 0, lastFitCols = 0;
    let lastCursorBox = null, lastCursorShown = false;
    let currentProfileId = head.crtProfile || (crtBox && crtBox.checked ? 'classic' : 'modern');
    let orchestrator = null;
    const sliderInputs = new Map();

    // Populate CRT profile dropdown and collapsible tuning drawer.
    function syncSlidersFromCrt() {
        if (!crt) return;
        const p = crt.getParams();
        for (const [key, pair] of sliderInputs) {
            if (key in p) {
                pair.input.value = String(p[key]);
                pair.out.value = Number(p[key]).toFixed(2);
            }
        }
    }
    function applyCrtProfile(id, customParams) {
        if (!crt || !crtProfiles) return;
        const nextId = crtProfiles.hasProfile(id) ? id : 'classic';
        currentProfileId = nextId;
        const resolved = customParams ? crtProfiles.mergeParams(customParams) : crtProfiles.resolveProfile(nextId);
        crt.setParams(resolved);
        crt.set(resolved.enabled);
        if (crtBox) crtBox.checked = resolved.enabled;
        if (crtProfileSel) crtProfileSel.value = nextId;
        syncSlidersFromCrt();
        if (source) drawCursor(0);
        ensureLoop();
    }
    if (crt && crtProfiles) {
        for (const prof of crtProfiles.PROFILES) {
            const opt = document.createElement('option');
            opt.value = prof.id;
            opt.textContent = prof.label;
            crtProfileSel.appendChild(opt);
        }
        const crtCtrlHidden = $('label[data-crt]').hidden;
        crtProfileSel.hidden = crtCtrlHidden;
        crtTuneBtn.hidden = crtCtrlHidden;
        crtProfileSel.disabled = false;
        crtTuneBtn.disabled = false;
        crtBox.disabled = false;
        for (const def of crtProfiles.SLIDERS) {
            const label = document.createElement('label');
            const name = document.createElement('span');
            name.textContent = def.label;
            const out = document.createElement('output');
            const input = document.createElement('input');
            input.type = 'range';
            input.min = String(def.min);
            input.max = String(def.max);
            input.step = String(def.step);
            input.oninput = () => {
                const v = Number(input.value);
                out.value = v.toFixed(2);
                if (!crt.on) { crt.set(true); crtBox.checked = true; }
                crt.setParams({[def.key]: v, enabled: true});
                if (source) drawCursor(0);
                ensureLoop();
            };
            label.append(name, out, input);
            crtSlidersEl.appendChild(label);
            sliderInputs.set(def.key, {input, out});
        }
        crtBox.onchange = () => {
            if (crtBox.checked) {
                if (currentProfileId === 'modern') currentProfileId = 'classic';
                applyCrtProfile(currentProfileId);
            } else {
                crt.set(false);
                if (crtProfileSel) crtProfileSel.value = 'modern';
                if (source) drawCursor(0);
            }
        };
        crtProfileSel.onchange = () => applyCrtProfile(crtProfileSel.value);
        crtTuneBtn.onclick = () => { crtPanel.hidden = !crtPanel.hidden; syncSlidersFromCrt(); };
        crtCloseBtn.onclick = () => { crtPanel.hidden = true; };
        crtResetBtn.onclick = () => applyCrtProfile(currentProfileId);
    } else if (crtBox) {
        crtBox.disabled = true;
        crtBox.checked = false;
    }

    const jog = thJog(jogSlider, jogSpeed, speed, (rate, fromJog) => {
        if (rate === 0) { if (playing) stop(); return; }
        if (fromJog && !playing && duration > 0) start();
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

    const colors = new Map();
    function color(value, def) {
        if (value === 0) return def;
        if (value <= 256) return palette[value - 1];
        let css = colors.get(value);
        if (!css) {
            if (colors.size > 4096) colors.clear();
            colors.set(value, css = cssColor(value - 257));
        }
        return css;
    }

    const fonts = '"Iosevka Term", "DejaVu Sans Mono", "Cascadia Mono", Consolas, Menlo, ' +
        '"Liberation Mono", "Noto Sans Mono", "Symbols Nerd Font Mono", "Noto Sans Symbols 2", ' +
        '"Noto Color Emoji", "Apple Color Emoji", "Segoe UI Emoji", monospace';
    ctx.font = '100px ' + fonts;
    const cellRatio = ctx.measureText('M').width / 120;
    const fill = (x0, y0, x1, y1) => ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
    const drawShape = thShapes(ctx);
    const colorEmoji = /\p{Emoji_Presentation}|\uFE0F/u;

    function draw(everything) {
        const f = source && source.f;
        if (!f) return;
        const {cols, rows} = f, layers = f.s[f.active], glyphs = source.glyphs;
        const height = source === lines || source.logical ? cellHeight() :
            Math.min(stage.clientHeight / rows, stage.clientWidth / (cols * cellRatio));
        if (!height) return;
        const width = height * cellRatio, ratio = window.devicePixelRatio || 1;
        frame.style.width = cols * width + 'px';
        frame.style.height = rows * height + 'px';
        const pixelsWide = Math.max(1, Math.round(cols * width * ratio));
        const pixelsHigh = Math.max(1, Math.round(rows * height * ratio));
        let all = everything === true || source.all || shown !== f;
        if (canvas.width !== pixelsWide || canvas.height !== pixelsHigh) {
            canvas.width = pixelsWide;
            canvas.height = pixelsHigh;
            all = true;
        }
        shown = f;
        const edgeX = (c) => Math.round(c * pixelsWide / cols);
        const edgeY = (r) => Math.round(r * pixelsHigh / rows);
        const line = Math.max(1, Math.round(pixelsHigh / rows / 16));
        const fontSize = pixelsHigh / rows / 1.2;
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.textBaseline = 'middle';
        ctx.textAlign = 'center';
        let font = '';
        for (let row = 0; row < rows; row++) {
            if (!all && !source.rows[row]) continue;
            source.rows[row] = 0;
            const y = edgeY(row), h = edgeY(row + 1) - y, first = row * cols;
            ctx.globalAlpha = 1;
            ctx.fillStyle = background;
            ctx.fillRect(0, y, pixelsWide, h);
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
                    if (text.length === 1 && text < '\x7f') ctx.fillText(text, x + w / 2, y + h / 2);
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
    }

    function drawCursor(dtSec) {
        if (!source || !source.f) return;
        const {cols, rows, col, row, flags} = source.f, shape = flags >> 2;
        cursor.hidden = !(flags & 1) || col >= cols || row >= rows || (flags & 2 && elapsed % 1 >= 0.5);
        const left = col / cols, top = (row + (shape === 1 ? 0.85 : 0)) / rows;
        const width = (shape === 2 ? 0.15 : 1) / cols, height = (shape === 1 ? 0.15 : 1) / rows;
        Object.assign(cursor.style, {
            left: 100 * left + '%', top: 100 * top + '%', width: 100 * width + '%', height: 100 * height + '%',
        });
        lastCursorBox = [left, top, left + width, top + height];
        lastCursorShown = !cursor.hidden;
        if (crt) crt.draw(lastCursorBox, lastCursorShown, dtSec);
    }

    const search = thSearch(root,stage,frame,()=>({f:source.f,lines,rec:recording,at:segFrom+elapsed,start:segFrom,end:segTo,
        place:lines?lines.place(segFrom+elapsed,recording?.starts||[]):{at:segFrom+elapsed,lines:false},
        smooth:elapsed<duration||clipped}),()=>update(0),at=>{stop();elapsed=Math.max(0,Math.min(duration,at-segFrom));update(0);}, fail);
    const originalAgent = root.dataset.agentHarness, originalMouse = root.dataset.mouseReporting;
    thWheel(stage, frame, () => [source?.f, source === lines ? lines : recording?.history],
        () => update(0), fail);

    function update(dtSec) {
        const at = segFrom + elapsed;
        const place = lines ? lines.place(at, recording ? recording.starts : []) : {lines: false, at};
        source = place.lines ? lines : recording;
        size.disabled = source !== lines;
        if (source === lines && size.value === 'fit' && fitCols() !== lastFitCols) resize();
        source = search.show(source,lines,recording,place.at, elapsed < duration || (source === recording && clipped));
        thTerminalModes(root, source === recording && recording.f.extra, place.lines, originalAgent, originalMouse);
        if (source === recording) {
            recording.history ??= thHistory(recording);
            recording.history.select(root.dataset.mouseReporting === 'on');
            if (!search.exact()) source = recording.history.view();
        }
        thScrollBar(root, source === lines ? lines.bar() : recording.history.bar(), source.f.rows);
        const original = source;
        source = search.paint(source);
        draw();
        drawCursor(dtSec || 0);
        source = original;
        seek.value = elapsed;
        time.value = elapsed.toFixed(2) + ' / ' + duration.toFixed(2) + ' s';
    }

    function shouldLoop() {
        return playing || (orchestrator && orchestrator.isActive()) || (crt && crt.needsContinuousRender());
    }
    function ensureLoop() {
        if (!rafId && shouldLoop()) {
            lastFrameTime = null;
            rafId = requestAnimationFrame(tick);
        }
    }
    function start() {
        search.resume();
        const rate = jog.rate();
        if (rate === 0 || duration === 0) return;
        if (elapsed === duration && rate > 0) elapsed = 0;
        if (elapsed === 0 && rate < 0) elapsed = duration;
        playing = true;
        button.textContent = 'Pause';
        ensureLoop();
    }
    function stop() {
        playing = false;
        button.textContent = 'Play';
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
        // Keep the frame registered while presentation cues call ensureLoop().
        try {
            const dt = lastFrameTime === null ? 0 : Math.max(0, Math.min(0.25, (now - lastFrameTime) / 1000));
            lastFrameTime = now;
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
                            if (loopPlayback && duration > 0) {
                                elapsed = rate > 0 ? 0 : duration;
                            } else {
                                stop();
                                update(0);
                            }
                        }
                    }
                }
            } else if (crt && crt.on && lastCursorBox) {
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
        search.resume();
        stop();
        elapsed = Number(seek.value);
        if (!scrub) scrub = requestAnimationFrame(() => {
            scrub = 0;
            try { update(0); } catch (error) { fail(error); }
        });
    };
    function fitCols() {
        const at = segFrom + elapsed;
        if (segWidths && segWidths.length) {
            let w = segWidths[0][1];
            for (const [t, cols] of segWidths) if (t <= at) w = cols;
            if (w > 0) return w;
        }
        const w = recording ? recording.width(at) : 0;
        return w > 0 ? w : (lines ? lines.maxWidth() : 80);
    }
    function cellHeight() {
        if (size.value !== 'fit') return Number(size.value) * 1.2;
        const cols = fitCols();
        const fit = stage.clientWidth ? stage.clientWidth / (cols * cellRatio) : 14 * 1.2;
        return Math.max(8 * 1.2, Math.min(128 * 1.2, fit, stage.clientHeight || fit));
    }
    function resize() {
        if (!lines) return;
        const fit = size.value === 'fit' ? fitCols() : 0;
        lastFitCols = fit;
        const height = cellHeight(), width = height * cellRatio;
        const cols = fit
            ? Math.max(1, Math.min(fit, Math.floor(stage.clientWidth / width + 1e-6)))
            : Math.max(1, Math.floor(stage.clientWidth / width));
        const rows = Math.max(1, Math.floor(stage.clientHeight / height));
        if (lines.cols !== cols || lines.height !== rows) lines.resize(cols, rows);
    }
    size.onchange = () => { resize(); try { update(0); } catch (e) { fail(e); } };
    new ResizeObserver(() => {
        if (!lines) { draw(true); drawCursor(0); return; }
        resize();
        try { update(0); } catch (e) { fail(e); }
    }).observe(stage);
    root.tabIndex = 0;
    root.onkeydown = (event) => {
        if (event.target !== root && event.target !== document.body) return;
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

    const Recording = thRecording(fzstd.decompress);
    const segmentCache = new Map();
    function loadSegmentData(idx, segMeta) {
        search.reset(idx);
        let entry = segmentCache.get(idx);
        if (!entry) {
            const blocks = new Map();
            const sel = idx === 0 && !root.querySelector('[data-th-seg]')
                ? '[data-th-chunk]' : `[data-th-chunk][data-th-seg="${idx}"]`;
            for (const b of root.querySelectorAll(sel)) blocks.set(Number(b.dataset.thChunk), b);
            const rec = blocks.size
                ? new Recording([...blocks.keys()].sort((a, b) => a - b), (s) => bytes(blocks.get(s).textContent))
                : null;
            const lineSel = idx === 0 && !root.querySelector('[data-th-seg]')
                ? '[data-th-lines]' : `[data-th-lines][data-th-seg="${idx}"]`;
            const lb = root.querySelector(lineSel);
            const ln = lb ? new (thLines())(lb.dataset.thLines === 'zstd' ? fzstd.decompress(bytes(lb.textContent)) : bytes(lb.textContent)) : null;
            entry = {rec, ln};
            segmentCache.set(idx, entry);
        }
        recording = entry.rec;
        lines = entry.ln;
        if (!recording && !lines) throw new Error('segment holds no recording');
        const meta = (head.segments && head.segments[idx]) || head;
        if (meta.theme) applyTheme(meta.theme);
        segFrom = segMeta && segMeta.startSec != null ? (meta.from || 0) + Number(segMeta.startSec) : (meta.from || 0);
        segTo = segMeta && segMeta.endSec != null ? (meta.from || 0) + Number(segMeta.endSec) : (meta.to || 0);
        clipped = meta.clipped || segTo < meta.to;
        segWidths = meta.widths || [];
        duration = Math.max(0, segTo - segFrom);
        elapsed = 0;
        shown = null;
        if (lines) resize();
        seek.max = duration;
        seek.disabled = speed.disabled = button.disabled = duration === 0;
        jog.setDisabled(duration === 0);
        update(0);
    }

    try {
        loadSegmentData(0, null);
        status.hidden = true;
        if (crt && crtProfiles) {
            if (head.crtProfile || head.crtParams || crtBox.checked) {
                const initId = head.crtProfile || (crtBox.checked ? 'classic' : 'modern');
                const merged = crtProfiles.resolveProfile(initId, head.crtParams);
                applyCrtProfile(initId, merged);
            }
        }
        const presEl = root.querySelector('[data-th-presentation]');
        const presCfg = presEl ? JSON.parse(presEl.textContent) : (head.presentation || null);
        if (presCfg && typeof thOrchestrator !== 'undefined') {
            const host = {
                search: search.action,
                play: () => start(),
                pause: () => stop(),
                setSpeed: (r) => jog.setRate(r, false),
                setJog: (r) => { jog.setRate(r, false); if (r !== 0 && !playing && duration > 0) start(); },
                seekSec: (s) => { search.resume(); elapsed = Math.max(0, Math.min(duration, s)); update(0); },
                setControlsVisible: (v) => { nav.hidden = !v; if (!v) crtPanel.hidden = true; },
                setShowControlsButton: (v) => { showControlsBtn.hidden = !v; },
                isCrtEnabled: () => Boolean(crt && crt.on),
                setCrtEnabled: (v) => { if (crt) { crt.set(v); crtBox.checked = v; if (source) drawCursor(0); ensureLoop(); } },
                getCrtParams: () => (crt ? crt.getParams() : {}),
                setCrtParams: (p) => { if (crt) { crt.setParams(p); syncSlidersFromCrt(); ensureLoop(); } },
                setCrtProfile: (id, p) => applyCrtProfile(id, p),
                loadSegment: (i, seg) => loadSegmentData(i, seg),
            };
            orchestrator = thOrchestrator(presCfg, host, crtProfiles);
            showControlsBtn.onclick = () => orchestrator.takeControl();
            orchestrator.start();
            ensureLoop();
        } else {
            const vis = head.controlVisibility || (nav.hidden ? 'hidden' : 'always');
            if (vis === 'button') {
                nav.hidden = true;
                showControlsBtn.hidden = false;
                showControlsBtn.onclick = () => { nav.hidden = false; showControlsBtn.hidden = true; };
            } else if (vis === 'hidden' || vis === 'on-complete') {
                nav.hidden = true;
                showControlsBtn.hidden = true;
            }
            if (autoplay && duration > 0 && jog.rate() !== 0) start();
            ensureLoop();
        }
    } catch (error) {
        fail(error);
    }
})();
