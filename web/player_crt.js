// CRT display controls, monitor housing, aspect ratio, external JS API,
// and live Format 6 (`THSTRM06`) streaming + keyboard/mouse backchannel for web/player.js.
function thPlayerController(env) {
    'use strict';
    const {root, frame, crt, crtProfiles, head, hooks} = env;
    const $ = (sel) => root.querySelector(sel);
    const crtGroup = $('[data-crt-group]');
    const crtBox = $('[data-crt] input');
    const crtProfileSel = $('[data-crt-profile]');
    const aspectSel = $('[data-aspect]');
    const crtBodyLabel = $('[data-crt-body]');
    const crtBodyBox = $('[data-crt-body] input');
    const crtTuneBtn = $('[data-crt-tune]');
    const crtPanel = $('[data-crt-panel]');
    const crtSlidersEl = $('[data-crt-sliders]');
    const crtResetBtn = $('[data-crt-reset]');
    const crtCloseBtn = $('[data-crt-close]');

    let currentProfileId = (crtProfiles && crtProfiles.canonicalId(head.crtProfile)) ||
        (crtBox && crtBox.checked ? 'classic' : 'modern');
    let currentAspect = crtProfiles ? crtProfiles.normalizeAspect(head.aspect) : '4:3';
    const monitor = hooks.monitor, terminal = !!(Number(root.dataset.views) & 1);
    function chooseAspect(mode) {
        if (!monitor || mode === 'fit-browser') return mode;
        const isWide = mode === '16:9';
        const candidate = monitor.names.find(n => (n === 'wide') === isWide);
        if (candidate && (monitor.view === 'wide') !== isWide) monitor.select(candidate);
        return monitor.view === 'wide' ? '16:9' : '4:3';
    }
    currentAspect = chooseAspect(currentAspect);
    let monitorBody = head.monitorBody !== false;
    let manualTween = null;
    let streamSession = null;
    const sliderInputs = [];

    const crtCtrlHidden = $('label[data-crt]').hidden;
    if (crtGroup && crtCtrlHidden) crtGroup.hidden = true;

    function syncChrome() {
        hooks.sync();
        if (crtBodyBox) crtBodyBox.checked = monitorBody;
        if (crtBodyLabel) {
            crtBodyLabel.hidden = crtCtrlHidden || !(crt && crt.on) || currentAspect === 'fit-browser';
        }
    }

    function syncSliders() {
        if (!crt) return;
        const p = crt.getParams();
        for (const item of sliderInputs) {
            const v = item.def.read ? item.def.read(p) : p[item.def.key];
            if (v !== undefined) {
                item.input.value = String(v);
                item.out.value = Number(v).toFixed(2);
            }
        }
    }

    function setAspect(mode) {
        currentAspect = crtProfiles ? crtProfiles.normalizeAspect(mode) : (mode === 'fit-browser' ? 'fit-browser' : '4:3');
        currentAspect = chooseAspect(currentAspect);
        root.dataset.thAspect = currentAspect;
        if (aspectSel) aspectSel.value = currentAspect;
        syncChrome();
        hooks.onLayoutChanged();
        return currentAspect;
    }

    function setMonitorBody(on) {
        monitorBody = Boolean(on);
        syncChrome();
        hooks.onLayoutChanged();
        return monitorBody;
    }

    function applyProfile(id, customParams, durationSec) {
        if (!crt || !crtProfiles) return;
        const nextId = !terminal && id === 'modern' ? 'classic' : crtProfiles.canonicalId(id) || 'classic';
        currentProfileId = nextId;
        const resolved = customParams ? crtProfiles.mergeParams(crtProfiles.resolveProfile(nextId), customParams)
            : crtProfiles.resolveProfile(nextId);
        const dur = Math.max(0, Number(durationSec) || 0);
        if (dur > 1e-4) {
            const from = crt.on ? crt.getParams() : Object.assign(crtProfiles.resolveProfile('modern'), {enabled: true});
            if (resolved.enabled && !crt.on) crt.set(true);
            manualTween = {elapsed: 0, duration: dur, from, to: resolved, profileId: nextId};
            if (crtBox) crtBox.checked = resolved.enabled || crt.on;
            if (crtProfileSel) crtProfileSel.value = nextId;
            syncChrome();
            hooks.onLayoutChanged();
            hooks.ensureLoop();
            return;
        }
        manualTween = null;
        const wasOn = crt.on;
        crt.setParams(resolved);
        crt.set(resolved.enabled);
        if (crtBox) crtBox.checked = resolved.enabled;
        if (crtProfileSel) crtProfileSel.value = nextId;
        syncSliders();
        syncChrome();
        if (wasOn !== crt.on || crt.on) hooks.onLayoutChanged();
        else hooks.redrawCursor();
        hooks.ensureLoop();
    }

    function applyParams(patch, durationSec) {
        if (!crt || !patch) return;
        const from = crt.getParams();
        const to = crtProfiles ? crtProfiles.mergeParams(from, patch) : Object.assign({}, from, patch);
        if (patch.enabled === undefined && !crt.on) to.enabled = true;
        const dur = Math.max(0, Number(durationSec) || 0);
        if (dur > 1e-4 && crtProfiles) {
            if (to.enabled && !crt.on) { crt.set(true); if (crtBox) crtBox.checked = true; syncChrome(); hooks.onLayoutChanged(); }
            manualTween = {elapsed: 0, duration: dur, from, to, profileId: null};
            hooks.ensureLoop();
            return;
        }
        manualTween = null;
        const wasOn = crt.on;
        crt.setParams(to);
        if (to.enabled !== crt.on) {
            crt.set(to.enabled);
            if (crtBox) crtBox.checked = to.enabled;
        }
        syncSliders();
        syncChrome();
        if (wasOn !== crt.on || patch.power !== undefined) hooks.onLayoutChanged();
        else hooks.redrawCursor();
        hooks.ensureLoop();
    }

    function tickTween(dtSec) {
        if (!manualTween || !crt || !crtProfiles) return false;
        manualTween.elapsed += Math.max(0, dtSec || 0);
        const raw = Math.min(1, manualTween.elapsed / Math.max(1e-5, manualTween.duration));
        const u = raw * raw * (3 - 2 * raw);
        const p = crtProfiles.lerpParams(manualTween.from, manualTween.to, u);
        crt.setParams(p);
        syncSliders();
        if (raw >= 1) {
            const endTo = manualTween.to;
            manualTween = null;
            crt.set(endTo.enabled);
            if (crtBox) crtBox.checked = endTo.enabled;
            syncChrome();
            hooks.onLayoutChanged();
            return false;
        }
        return true;
    }

    if (aspectSel) {
        aspectSel.hidden = crtCtrlHidden;
        aspectSel.disabled = false;
        aspectSel.value = currentAspect;
        aspectSel.onchange = () => setAspect(aspectSel.value);
    }
    if (crtBodyBox) {
        crtBodyBox.checked = monitorBody;
        crtBodyBox.onchange = () => setMonitorBody(crtBodyBox.checked);
    }
    root.dataset.thAspect = currentAspect;

    if (crt && crtProfiles) {
        for (const prof of crtProfiles.PROFILES) {
            const opt = document.createElement('option');
            opt.value = prof.id;
            opt.textContent = prof.label;
            crtProfileSel.appendChild(opt);
        }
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
            input.dataset.crtSlider = def.key;
            input.oninput = () => {
                const v = Number(input.value);
                out.value = v.toFixed(2);
                const turnedOn = !crt.on;
                if (turnedOn) { crt.set(true); crtBox.checked = true; syncChrome(); }
                const patch = def.apply ? def.apply(v, crt.getParams()) : {[def.key]: v};
                patch.enabled = true;
                manualTween = null;
                crt.setParams(patch);
                if (turnedOn) hooks.onLayoutChanged();
                else hooks.redrawCursor();
                hooks.ensureLoop();
            };
            label.append(name, out, input);
            crtSlidersEl.appendChild(label);
            sliderInputs.push({def, input, out});
        }
        crtBox.onchange = () => {
            if (crtBox.checked) {
                if (currentProfileId === 'modern') currentProfileId = 'classic';
                applyProfile(currentProfileId);
            } else {
                manualTween = null;
                crt.set(false);
                if (crtProfileSel) crtProfileSel.value = 'modern';
                syncChrome();
                hooks.onLayoutChanged();
            }
        };
        crtProfileSel.onchange = () => applyProfile(crtProfileSel.value);
        crtTuneBtn.onclick = () => { crtPanel.hidden = !crtPanel.hidden; syncSliders(); };
        crtCloseBtn.onclick = () => { crtPanel.hidden = true; };
        crtResetBtn.onclick = () => applyProfile(currentProfileId);
    } else if (crtBox) {
        crtBox.disabled = true;
        crtBox.checked = false;
    }
    syncChrome();

    function cellFromPointer(event) {
        const f = hooks.currentFrame();
        if (!f) return null;
        if (typeof root._thCellAt === 'function') {
            const pos = root._thCellAt(event.clientX, event.clientY, f);
            if (!pos || pos.col < 0 || pos.col >= f.cols || pos.row < 0 || pos.row >= f.rows) return null;
            return pos;
        }
        const box = frame.getBoundingClientRect();
        if (!box.width || !box.height) return null;
        const nx = (event.clientX - box.left) / box.width;
        const ny = (event.clientY - box.top) / box.height;
        const [ux, uy] = crt && crt.on ? crt.screenUv(nx, ny) : [nx, ny];
        const col = Math.floor(ux * f.cols);
        const row = Math.floor(uy * f.rows);
        if (col < 0 || col >= f.cols || row < 0 || row >= f.rows) return null;
        return {col, row};
    }

    function attachStream(options) {
        if (typeof thStream === 'undefined') throw new Error('thStream module unavailable');
        if (streamSession) streamSession.detach();
        const opts = options || {};
        const client = thStream.createClient(fzstd.decompress);
        const emit = (pkt, meta) => { if (pkt && typeof opts.onInput === 'function') opts.onInput(pkt, meta); };
        let draggingBtn = -1;
        const disposers = [];
        const listen = (el, ev, fn, cfg) => {
            el.addEventListener(ev, fn, cfg);
            disposers.push(() => el.removeEventListener(ev, fn, cfg));
        };

        hooks.setLiveSource(client.source);
        if (opts.sendHello !== false) {
            const f = client.source.f;
            emit(thStream.encodeClientHello({
                wantBootstrap: opts.wantBootstrap !== false,
                readonly: Boolean(opts.readonly),
                rows: f.rows,
                cols: f.cols,
            }), {type: 'hello'});
        }

        if (!opts.readonly && opts.captureKeyboard !== false) {
            listen(root, 'keydown', (e) => {
                if (e.target !== root && e.target !== document.body) return;
                if (e.key === 'Shift' || e.key === 'Control' || e.key === 'Alt' || e.key === 'Meta') return;
                const pkt = thStream.encodeKeyInput(e.key, e);
                if (pkt) {
                    e.preventDefault();
                    e.stopImmediatePropagation();
                    emit(pkt, {type: 'key', key: e.key});
                }
            }, true);
            listen(root, 'paste', (e) => {
                const txt = e.clipboardData && e.clipboardData.getData('text');
                if (txt) {
                    e.preventDefault();
                    emit(thStream.encodePasteInput(txt), {type: 'paste', text: txt});
                }
            });
        }

        if (!opts.readonly && opts.captureMouse !== false) {
            listen(frame, 'mousedown', (e) => {
                root.focus({preventScroll: true});
                if (!opts.alwaysMouse && !client.mouseReporting()) return;
                const cell = cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                draggingBtn = e.button;
                emit(thStream.encodeMouseInput('press', cell.col, cell.row, e.button, e), {type: 'mouse', kind: 'press', ...cell});
            });
            listen(window, 'mousemove', (e) => {
                if (draggingBtn < 0) return;
                const cell = cellFromPointer(e);
                if (!cell) return;
                emit(thStream.encodeMouseInput('drag', cell.col, cell.row, draggingBtn, e), {type: 'mouse', kind: 'drag', ...cell});
            });
            listen(window, 'mouseup', (e) => {
                if (draggingBtn < 0) return;
                const btn = draggingBtn;
                draggingBtn = -1;
                const cell = cellFromPointer(e) || {col: 0, row: 0};
                emit(thStream.encodeMouseInput('release', cell.col, cell.row, btn, e), {type: 'mouse', kind: 'release', ...cell});
            });
            listen(frame, 'wheel', (e) => {
                if (!opts.alwaysMouse && !client.mouseReporting()) return;
                const cell = cellFromPointer(e);
                if (!cell || !e.deltaY) return;
                e.preventDefault();
                e.stopImmediatePropagation();
                const kind = e.deltaY < 0 ? 'wheelUp' : 'wheelDown';
                emit(thStream.encodeMouseInput(kind, cell.col, cell.row, 0, e), {type: 'mouse', kind, ...cell});
            }, {capture: true, passive: false});
        }

        streamSession = {
            client,
            feed(bytes) {
                const evs = client.feed(bytes);
                hooks.renderLive(client.source);
                return evs;
            },
            sendKey: (key, mods) => emit(thStream.encodeKeyInput(key, mods), {type: 'key', key}),
            sendMouse: (kind, col, row, btn, mods) => emit(thStream.encodeMouseInput(kind, col, row, btn, mods), {type: 'mouse', kind, col, row}),
            sendPaste: (text) => emit(thStream.encodePasteInput(text), {type: 'paste'}),
            sendResize: (rows, cols) => emit(thStream.encodeResizeInput(rows, cols), {type: 'resize', rows, cols}),
            sendRaw: (raw) => emit(thStream.encodeRawInput(raw), {type: 'raw'}),
            detach() {
                for (const fn of disposers) fn();
                disposers.length = 0;
                if (streamSession === this) {
                    streamSession = null;
                    hooks.setLiveSource(null);
                }
            },
        };
        return streamSession;
    }

    function createPublicApi() {
        return {
            element: root,
            play: () => hooks.play(),
            pause: () => hooks.pause(),
            seek: (sec) => hooks.seek(sec),
            setSpeed: (rate) => hooks.setSpeed(rate),
            setJog: (rate) => hooks.setJog(rate),
            setLoop: (on) => hooks.setLoop(on),
            setCrt: (on) => {
                manualTween = null;
                if (crt) {
                    if (on && currentProfileId === 'modern') currentProfileId = 'classic';
                    if (on) applyProfile(currentProfileId);
                    else { crt.set(false); if (crtBox) crtBox.checked = false; syncChrome(); hooks.onLayoutChanged(); }
                }
            },
            setProfile: (id, overrides, durationSec) => applyProfile(id, overrides, durationSec),
            setParams: (patch, durationSec) => applyParams(patch, durationSec),
            setPhosphor: (persistence, bloom, durationSec) => {
                const p = {};
                if (persistence !== undefined) p.persistence = Number(persistence);
                if (bloom !== undefined) p.bloom = Number(bloom);
                applyParams(p, durationSec);
            },
            setCurve: (cx, cy, durationSec) => {
                const vx = Number(cx) || 0;
                const vy = cy !== undefined ? Number(cy) : vx;
                applyParams({curvatureX: vx, curvatureY: vy}, durationSec);
            },
            setBezel: (bezel, durationSec) => applyParams({bezel: Math.max(0, Math.min(1, Number(bezel) || 0))}, durationSec),
            setScene: hooks.scene, getViews: hooks.views,
            setAspect: (mode) => setAspect(mode),
            setMonitorBody: (on) => setMonitorBody(on),
            setMonitorSvg: (idOrFamily, spec) => {
                if (typeof thMonitorSvg !== 'undefined') {
                    thMonitorSvg.register(idOrFamily, spec);
                    hooks.invalidateMonitor();
                    hooks.onLayoutChanged();
                }
            },
            getProfiles: () => (crtProfiles ? crtProfiles.PROFILES.map((p) => ({id: p.id, label: p.label})) : []),
            getAspectModes: () => (crtProfiles ? crtProfiles.ASPECT_MODES.slice() : []),
            getState: () => Object.assign(hooks.getPlaybackState(), {
                crt: Boolean(crt && crt.on),
                profile: currentProfileId,
                aspect: currentAspect,
                monitorBody: Boolean(monitorBody && crt && crt.on && currentAspect !== 'fit-browser'),
                crtParams: crt ? crt.getParams() : null,
                view: crt?.on ? monitor.view : 'terminal', angle: monitor?.yaw || 0, zoom: monitor?.zoom || 0,
                streaming: Boolean(streamSession),
            }),
            orchestrate: (spec) => hooks.orchestrate(spec),
            takeControl: () => hooks.takeControl(),
            attachStream,
        };
    }

    function registerPublicApi(api) {
        root.thPlayer = api;
        const g = window;
        if (!g.THPlayer) {
            const waiters = [];
            g.THPlayer = {
                players: [],
                profiles: crtProfiles,
                monitorSvg: typeof thMonitorSvg !== 'undefined' ? thMonitorSvg : null,
                registerMonitorSvg(idOrFamily, spec) {
                    for (const p of this.players) p.setMonitorSvg(idOrFamily,spec);
                },
                stream: typeof thStream !== 'undefined' ? thStream : null,
                first() { return this.players[0] || null; },
                onReady(fn) {
                    if (this.players.length) fn(this.players[0]);
                    else waiters.push(fn);
                },
                _notify(p) {
                    this.players.push(p);
                    while (waiters.length) waiters.shift()(p);
                },
            };
        }
        g.THPlayer.profiles ??= crtProfiles;
        g.THPlayer.monitorSvg ??= thMonitorSvg;
        g.THPlayer._notify(api);
        root.dispatchEvent(new CustomEvent('th:ready', {detail: api, bubbles: true}));
    }

    return {
        getAspect: () => currentAspect,
        getProfile: () => currentProfileId,
        disable() { manualTween=null; crt.set(false); crtBox.checked=false; syncChrome(); hooks.onLayoutChanged(); },
        hasMonitorBody: () => Boolean(monitorBody && crt && crt.on && currentAspect !== 'fit-browser'),
        setAspect,
        setMonitorBody,
        syncChrome,
        applyProfile,
        applyParams,
        syncSliders,
        tickTween,
        hasActiveTween: () => manualTween !== null,
        closePanel: () => { hooks.close(); if (crtPanel) crtPanel.hidden = true; },
        initFromHead() {
            setAspect(currentAspect);
            if (head.monitorBody !== undefined) setMonitorBody(head.monitorBody);
            if (crt && crtProfiles && (head.crtProfile || head.crtParams || (crtBox && crtBox.checked))) {
                const initId = crtProfiles.canonicalId(head.crtProfile) || (crtBox && crtBox.checked ? 'classic' : 'modern');
                applyProfile(initId, head.crtParams, 0);
            }
            syncChrome();
        },
        createPublicApi,
        registerPublicApi,
    };
}
