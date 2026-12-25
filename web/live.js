// Unified live streaming adapter supporting both native PNSTRM01 (with
// DN_TIMED_FRAME 0x08, DN_FRAG 0x07, IME, ?2004h paste, Q4 mouse, detached-to-LIVE
// single-forward, resizeOwner gating, local scrollback/OSC 8) and legacy THSTRM06.
function thLive({root, frame, hooks, crt}, options, clear) {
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
        const fc = ux * f.cols, fr = uy * f.rows;
        const col = Math.floor(fc), row = Math.floor(fr);
        if (col < 0 || col >= f.cols || row < 0 || row >= f.rows) return null;
        const fx = Math.max(0, Math.min(15, Math.floor((fc - col) * 16)));
        const fy = Math.max(0, Math.min(15, Math.floor((fr - row) * 16)));
        return {col, row, subcellQ4: (fx << 4) | fy};
    }

    function encodePinotUpMouseFallback(kind, col, row, button, mods, subcellQ4) {
        const k = (kind === 'move' || kind === 'drag') ? 0 : kind === 'press' ? 1 : kind === 'release' ? 2
            : kind === 'wheelUp' ? 3 : kind === 'wheelDown' ? 4 : kind === 'wheelLeft' ? 5 : 6;
        const isWheelOrMove = kind === 'move' || kind === 'wheelUp' || kind === 'wheelDown' || kind === 'wheelLeft' || kind === 'wheelRight';
        const b = isWheelOrMove ? 3 : button === 1 ? 1 : button === 2 ? 2 : 0;
        const m = (mods && mods.shiftKey ? 1 : 0) | (mods && mods.altKey ? 2 : 0) | (mods && mods.ctrlKey ? 4 : 0);
        return Uint8Array.of(0x30, 8, k, b, m, subcellQ4 & 0xff, col & 0xff, (col >>> 8) & 0xff, row & 0xff, (row >>> 8) & 0xff);
    }

    function attachStream(optsIn) {
        const opts = optsIn || {};
        const usePinot = opts.protocol === 'pinot' && !opts.useLegacyStream &&
            typeof globalThis.thPinotWire !== 'undefined' && typeof thPinotRecording === 'function';
        if (!usePinot && typeof thStream === 'undefined') throw new Error('thStream module unavailable');

        let streamSession;
        const wire = usePinot ? globalThis.thPinotWire : null;
        const pinotRec = usePinot ? thPinotRecording(fzstd.decompress).createLive(opts.rows || 24, opts.cols || 80) : null;
        const decoder = usePinot ? wire.createDecoder() : null;
        const client = usePinot ? null : thStream.createClient(fzstd.decompress);
        const link = usePinot ? null : thStream.createMouseLink();
        const emit = (pkt, meta) => (pkt && typeof opts.onInput === 'function') ? opts.onInput(pkt, meta) !== false : false;

        let queued = 0, lastMove, last, liveDetached = false, historyInFlight = false;
        let catchupMode = usePinot && opts.catchup ? 'arming' : 'off';
        let catchupIdx = 0, catchupTransferDone = catchupMode === 'off';
        let canResize = Boolean(opts.resizeOwner), pendingResize = null;
        let lastSentRows = 0, lastSentCols = 0;
        const held = new Set(), localHeld = new Set(), disposers = [];
        const listen = (el, ev, fn, cfg) => {
            el.addEventListener(ev, fn, cfg);
            disposers.push(() => el.removeEventListener(ev, fn, cfg));
        };

        const currentSource = () => (usePinot ? pinotRec.displaySource() : client.source);
        const encMouse = (kind, col, row, button, mods, q4) =>
            usePinot ? wire.encodeUpMouse(kind, col, row, button, mods, q4)
                : encodePinotUpMouseFallback(kind, col, row, button, mods, q4);
        const encText = (txt) => (usePinot ? wire.encodeUpText(txt) : thStream.encodeRawInput(txt));
        const encKey = (key, mods) => (usePinot ? wire.encodeKeyOrText(key, mods) : thStream.encodeKeyInput(key, mods));
        const encPaste = (txt) => (usePinot ? wire.encodeUpPastePackets(txt) : thStream.encodePasteInput(txt));

        function flush() {
            if (!link) return;
            cancelAnimationFrame(queued);
            queued = 0;
            while (link.hasPending()) emit(link.flushPacket(), lastMove);
        }

        function sendMouse(kind, col, row, button, mods, subcellQ4) {
            const q4 = (subcellQ4 | 0) & 0xff;
            if (opts.protocol === 'pinot') {
                lastMove = {type: 'mouse', kind, col, row, subcellQ4: q4};
                emit(encMouse(kind, col, row, button, mods, q4), lastMove);
                return;
            }
            if (!link.push(kind, col, row, button, mods)) return;
            lastMove = {type: 'mouse', kind, col, row, subcellQ4: q4};
            if (kind === 'move' || kind === 'drag') queued ||= requestAnimationFrame(flush);
            else flush();
        }

        function isMouseReporting() {
            const src = currentSource();
            const mm = src && src.f && src.f.mouseMode;
            if (opts.protocol === 'pinot' && typeof mm === 'number') return (mm & 0x07) !== 0;
            return client ? Boolean(client.mouseReporting()) : false;
        }

        // Detached-to-LIVE single-forward rule: typing/pasting while detached
        // emits CTRL_LIVE once, restores live baseline, and forwards the input once.
        let liveBtn = null;
        function updateLiveBadge() {
            if (!liveBtn) return;
            const outOfLive = liveDetached || catchupMode === 'playing';
            liveBtn.hidden = !outOfLive;
            liveBtn.dataset.liveState = liveDetached ? 'history' : 'live';
            liveBtn.textContent = catchupMode === 'playing' ? '⏩ 1024× · Go LIVE' : liveDetached ? '○ HISTORY · Go LIVE' : '';
        }
        function endCatchup(notifyServer) {
            if (catchupMode === 'off') return;
            const wasPlaying = catchupMode === 'playing';
            catchupMode = 'off';
            catchupTransferDone = true;
            if (pinotRec) pinotRec.catchingUp = false;
            if (wasPlaying) hooks.onCatchupState?.(false);
            if (wasPlaying && notifyServer && usePinot) emit(wire.encodeCtrlLive(), {type: 'ctrl_live'});
        }
        function snapLive(skipRender) {
            const wasCatchup = catchupMode === 'playing';
            endCatchup(!catchupTransferDone);
            if (!liveDetached && !wasCatchup) return;
            liveDetached = false;
            updateLiveBadge();
            if (usePinot) {
                if (!wasCatchup) emit(wire.encodeCtrlLive(), {type: 'ctrl_live'});
                pinotRec.exitPreview();
                if (!skipRender) hooks.renderLive(pinotRec.displaySource());
                flushPendingResize();
            }
            if (typeof opts.onLiveSnap === 'function') opts.onLiveSnap();
        }
        function forwardInput(pkt, meta) {
            if (!pkt) return;
            flush();
            snapLive(true);
            emit(pkt, meta);
        }

        function openOsc8At(cell) {
            if (!usePinot || !cell) return;
            const src = currentSource(), f = src && src.f;
            if (!f || !f.s || !f.s[f.active]) return;
            const lid = f.s[f.active][5][cell.row * f.cols + cell.col];
            const url = lid && src.arch && src.arch.logical && src.arch.logical.osc8[lid];
            if (url && /^https?:\/\//i.test(url) && typeof window !== 'undefined' && window.open) {
                window.open(url, '_blank', 'noopener,noreferrer');
            }
        }

        let ime = null;
        if (!opts.readonly && opts.captureKeyboard !== false && typeof document !== 'undefined' && document.createElement) {
            ime = document.createElement('textarea');
            ime.setAttribute('aria-label', 'Terminal input');
            ime.setAttribute('autocapitalize', 'off');
            ime.setAttribute('autocomplete', 'off');
            ime.setAttribute('spellcheck', 'false');
            ime.dataset.pinotIme = '1';
            ime.style.cssText = 'position:fixed;left:-9999px;top:0;width:1px;height:1px;opacity:0;';
            if (root && root.appendChild) {
                root.appendChild(ime);
                disposers.push(() => ime.remove());
            }
            listen(ime, 'compositionend', (e) => {
                if (e.data) forwardInput(encText(e.data), {type: 'text', text: e.data});
                ime.value = '';
            });
            listen(ime, 'input', (e) => {
                if (e.isComposing || !ime.value) return;
                const txt = ime.value;
                ime.value = '';
                forwardInput(encText(txt), {type: 'text', text: txt});
            });
        }

        if (opts.showLiveButton !== false && typeof document !== 'undefined' && document.createElement && root && root.appendChild) {
            liveBtn = document.createElement('button');
            liveBtn.type = 'button';
            liveBtn.dataset.pinotLive = '1';
            updateLiveBadge();
            listen(liveBtn, 'click', () => snapLive(false));
            root.appendChild(liveBtn);
            disposers.push(() => liveBtn.remove());
        }

        hooks.setLiveSource(currentSource());
        if (!usePinot && opts.sendHello !== false) {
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
                if (root.hasAttribute?.('data-search')) return;
                if (e.key === 'F12' || ((e.ctrlKey || e.metaKey) && e.shiftKey && /^[IJCKM]$/i.test(e.key))
                    || (e.metaKey && e.altKey && /^[IJCKU]$/i.test(e.key))) return;
                if (e.target !== root && e.target !== document.body && e.target !== ime) return;
                if (e.isComposing || e.key === 'Process') return;
                if (catchupMode === 'playing') { if (e.key === 'Escape') { e.preventDefault(); snapLive(false); } return; }
                if (e.key === 'Shift' || e.key === 'Control' || e.key === 'Alt' || e.key === 'Meta') return;
                const plainChar = !e.ctrlKey && !e.altKey && !e.metaKey && Array.from(String(e.key)).length === 1;
                if (e.target === ime && plainChar) return;
                const pkt = encKey(e.key, e);
                if (pkt) { e.preventDefault(); e.stopImmediatePropagation(); forwardInput(pkt, {type: 'key', key: e.key}); }
            }, true);
            listen(root, 'paste', (e) => {
                if (root.hasAttribute?.('data-search') || catchupMode === 'playing') return;
                const txt = e.clipboardData && e.clipboardData.getData('text');
                if (txt) { e.preventDefault(); forwardInput(encPaste(txt), {type: 'paste', text: txt}); }
            });
        }

        if (!opts.readonly && opts.captureMouse !== false) {
            listen(frame, 'mousedown', (e) => {
                if (ime && ime.focus) ime.focus({preventScroll: true});
                else root.focus({preventScroll: true});
                if (!opts.alwaysMouse && !isMouseReporting()) {
                    localHeld.add(e.button);
                    return;
                }
                const cell = cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                last = cell;
                held.add(e.button);
                sendMouse('press', cell.col, cell.row, e.button, e, cell.subcellQ4);
            });
            listen(frame, 'click', (e) => {
                if (e.button === 0 && !isMouseReporting()) openOsc8At(cellFromPointer(e));
            });
            listen(window, 'mousemove', (e) => {
                if (localHeld.size > 0) return;
                const src = currentSource();
                const tracking = usePinot ? ((src.mouseMode & 0x04) ? 2 : (src.mouseMode & 0x02) ? 1 : 0)
                    : ((client.source.f.extra?.[5] >> 3) & 3);
                if (held.size > 0) {
                    if (!opts.alwaysMouse && tracking < 1) return;
                } else if (!opts.alwaysMouse && (!isMouseReporting() || tracking < 2)) {
                    return;
                }
                const cell = cellFromPointer(e);
                if (!cell) return;
                last = cell;
                sendMouse(held.size ? 'drag' : 'move', cell.col, cell.row, held.size ? held.values().next().value : 3, e, cell.subcellQ4);
            });
            function release(btn, e) {
                if (localHeld.delete(btn)) return;
                if (!held.delete(btn)) return;
                const cell = cellFromPointer(e) || last;
                sendMouse('release', cell.col, cell.row, btn, e, cell.subcellQ4);
            }
            listen(window, 'mouseup', (e) => release(e.button, e));
            listen(window, 'blur', () => {
                localHeld.clear();
                for (const btn of held) release(btn, {clientX: -1, clientY: -1});
            });
            listen(frame, 'wheel', (e) => {
                if (localHeld.size > 0 || (!opts.alwaysMouse && !isMouseReporting())) {
                    if (usePinot && e.deltaY && !e.ctrlKey && !root.hasAttribute('data-search')) {
                        const target = pinotRec.displaySource();
                        const pinned = (target.spFl & 2) !== 0;
                        const total = (target.f.rWrapped || 0) + (pinned ? 0 : target.spH);
                        const avail = pinned ? Math.max(0, target.f.rows - target.spH) : target.f.rows;
                        const maxUp = Math.max(0, total - avail);
                        const next = Math.max(0, Math.min(maxUp, target.scrollUp + (e.deltaY < 0 ? 3 : -3)));
                        if (next !== target.scrollUp) {
                            target.scrollUp = next;
                            target.compose();
                            hooks.renderLive(target);
                        }
                    }
                    return;
                }
                const cell = cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                e.stopImmediatePropagation();
                if (e.deltaY) sendMouse(e.deltaY < 0 ? 'wheelUp' : 'wheelDown', cell.col, cell.row, 3, e, cell.subcellQ4);
                if (e.deltaX) sendMouse(e.deltaX < 0 ? 'wheelLeft' : 'wheelRight', cell.col, cell.row, 3, e, cell.subcellQ4);
            }, {capture: true, passive: false});
        }

        function feedPinot(bytes) {
            const evs = decoder.feed(bytes);
            let needRender = false;
            for (const ev of evs) {
                if (ev.type === 'welcome') {
                    pinotRec.applyWelcome(ev);
                    needRender = !liveDetached;
                } else if (ev.type === 'dict') {
                    pinotRec.applyDictBytes(ev.bytes);
                } else if (ev.type === 'history') {
                    historyInFlight = false;
                    pinotRec.ingestHistory(ev.bytes);
                    if (typeof hooks.onLiveHistory === 'function') hooks.onLiveHistory();
                    needRender = !liveDetached;
                } else if (ev.type === 'timed_frame') {
                    pinotRec.ingestTimedFrame(ev, ev.kind !== wire.TIMED_KIND.SEEK_PREVIEW);
                    if (ev.kind === wire.TIMED_KIND.SEEK_PREVIEW) {
                        endCatchup(false);
                        liveDetached = true;
                        updateLiveBadge();
                        needRender = true;
                    } else if (ev.kind === wire.TIMED_KIND.LIVE_RESYNC) {
                        historyInFlight = false;
                        catchupTransferDone = true;
                        if (catchupMode === 'arming') {
                            catchupMode = 'off';
                            pinotRec.catchingUp = false;
                        }
                        if (catchupMode !== 'playing') {
                            liveDetached = false;
                            updateLiveBadge();
                            needRender = true;
                        }
                    } else if (catchupMode === 'arming' && (pinotRec.received?.length || 0) >= 2) {
                        catchupMode = 'playing';
                        pinotRec.catchingUp = true;
                        liveDetached = true;
                        catchupIdx = 0;
                        pinotRec.localSeek(pinotRec.received[0].at * 64);
                        updateLiveBadge();
                        hooks.onCatchupState?.(true);
                        needRender = true;
                    } else if (!liveDetached) {
                        needRender = true;
                    } else if (typeof hooks.onLiveTimeline === 'function') {
                        hooks.onLiveTimeline(pinotRec.endNs / 1e9);
                    }
                } else if (ev.type === 'frame' && !liveDetached) {
                    pinotRec.ingestTimedFrame({kind: 0, absTick: pinotRec.liveBeat * 64, snapshotGen: pinotRec.liveSnapshotGen, dictBytes: new Uint8Array(0), frameBytes: ev.bytes});
                    needRender = true;
                } else if (ev.type === 'event') {
                    if (ev.event === 'resize_owner') setResizeOwner(ev.owner);
                    if (typeof opts.onEvent === 'function') opts.onEvent(ev);
                }
            }
            if (needRender) {
                const disp = pinotRec.displaySource();
                disp.compose();
                hooks.renderLive(disp);
            }
            if (typeof hooks.onLiveTimeline === 'function') hooks.onLiveTimeline(pinotRec.endNs / 1e9);
            if (pinotRec.minLoadedLine > 0 && !historyInFlight) {
                historyInFlight = true;
                if (!emit(wire.encodeCtrlHistory(pinotRec.activeThalt || 0, pinotRec.minLoadedLine, 512), {type: 'history', beforeLine: pinotRec.minLoadedLine, count: 512})) {
                    historyInFlight = false;
                }
            }
            return evs;
        }

        function sendResize(rows, cols, xpx = 0, ypx = 0) {
            if (usePinot) {
                pendingResize = {rows, cols, xpx, ypx};
                if (opts.readonly || !canResize || liveDetached) return;
                if (rows === lastSentRows && cols === lastSentCols) return;
                if (emit(wire.encodeCtrlResize(rows, cols, xpx, ypx), {type: 'resize', rows, cols})) {
                    lastSentRows = rows;
                    lastSentCols = cols;
                }
                return;
            }
            emit(thStream.encodeResizeInput(rows, cols), {type: 'resize', rows, cols});
        }
        function flushPendingResize() {
            if (pendingResize) sendResize(pendingResize.rows, pendingResize.cols, pendingResize.xpx, pendingResize.ypx);
        }
        function setResizeOwner(on) {
            const next = Boolean(on);
            if (canResize === next) return;
            canResize = next;
            if (canResize) {
                lastSentRows = 0;
                lastSentCols = 0;
                flushPendingResize();
            }
        }

        streamSession = {
            client,
            pinot: pinotRec,
            ime,
            liveButton: liveBtn,
            cellFromPointer,
            isLive: () => !liveDetached,
            isCatchingUp: () => catchupMode === 'playing',
            tickCatchup(dtSec) {
                if (catchupMode !== 'playing' || !usePinot || typeof thJog?.catchupStep !== 'function') return;
                const step = thJog.catchupStep(pinotRec, catchupIdx, dtSec);
                if (!step) { snapLive(false); return; }
                catchupIdx = step.idx;
                hooks.renderLive(pinotRec.displaySource());
                if (step.done && catchupTransferDone) snapLive(false);
            },
            detachLive() {
                endCatchup(false);
                liveDetached = true;
                updateLiveBadge();
            },
            snapLive: () => snapLive(false),
            seek(seconds, commit = false) {
                if (!usePinot) return;
                endCatchup(false);
                const tick = Math.max(0, Math.floor(seconds * 1024));
                const endSec = pinotRec.endNs / 1e9;
                if (commit && endSec > 0 && seconds >= endSec - 0.0625) {
                    snapLive(false);
                    return;
                }
                liveDetached = true;
                updateLiveBadge();
                if (pinotRec.localSeek(tick)) {
                    hooks.renderLive(pinotRec.displaySource());
                    return;
                }
                emit(wire.encodeCtrlSeek(tick), {type: 'seek', tick});
            },
            requestHistory(beforeLine, count = 128) {
                if (usePinot) emit(wire.encodeCtrlHistory(pinotRec.activeThalt || 0, beforeLine, count), {type: 'history', beforeLine, count});
            },
            feed(bytes) {
                if (usePinot) return feedPinot(bytes);
                const evs = client.feed(bytes);
                if (!liveDetached) hooks.renderLive(client.source);
                return evs;
            },
            sendKey: (key, mods) => forwardInput(encKey(key, mods), {type: 'key', key}),
            sendMouse,
            sendPaste: (text) => forwardInput(encPaste(text), {type: 'paste', text}),
            sendResize,
            flushPendingResize,
            setResizeOwner,
            sendRaw: (raw) => forwardInput(encText(raw), {type: 'raw', text: raw}),
            detach() {
                flush();
                for (const fn of disposers) fn();
                disposers.length = 0;
                if (typeof opts.onDetach === 'function') opts.onDetach();
                if (streamSession === this) {
                    streamSession = null;
                    clear();
                    hooks.setLiveSource(null);
                }
            },
        };
        return streamSession;
    }

    return attachStream(options);
}

function thSyncLiveTimeline(ui, endSec, isLive, elapsed, duration, rate) {
    const nextDur = Math.max(duration, endSec || 0);
    if (ui.seek.dataset && ui.seek.dataset.dragging) {
        ui.time.value = thFormatTimePair(elapsed, nextDur, rate);
        return { duration: nextDur, elapsed };
    }
    ui.seek.max = nextDur;
    ui.seek.disabled = nextDur <= 0;
    if (ui.button) ui.button.disabled = nextDur <= 0;
    if (ui.speed) ui.speed.disabled = nextDur <= 0;
    ui.jog.setDisabled(nextDur <= 0);
    if (isLive) {
        ui.seek.value = nextDur;
        ui.seek.style.setProperty('--pos', '100%');
        ui.time.value = thFormatTimePair(nextDur, nextDur, rate);
        return { duration: nextDur, elapsed: nextDur };
    }
    ui.seek.value = elapsed;
    ui.seek.style.setProperty('--pos', (nextDur ? 100 * elapsed / nextDur : 0) + '%');
    ui.time.value = thFormatTimePair(elapsed, nextDur, rate);
    return { duration: nextDur, elapsed };
}

function thConnectLive(api, head, statusEl) {
    if (!head || !head.live || !head.wsUrl || typeof globalThis.thPinotWire === 'undefined') return null;
    let session = null;
    const wantCatchup = head.catchup !== false;
    const wsUrl = !wantCatchup || /[?&]catchup=/.test(head.wsUrl)
        ? head.wsUrl
        : head.wsUrl + (head.wsUrl.includes('?') ? '&' : '?') + 'catchup=1';
    const ws = globalThis.thPinotWire.createPinotLiveClient({
        wsUrl,
        onOpen() { if (statusEl) statusEl.hidden = true; if (session) session.flushPendingResize(); },
        onClose() { if (statusEl) { statusEl.hidden = false; statusEl.textContent = 'Stream closed.'; } },
        onError() { if (statusEl) { statusEl.hidden = false; statusEl.textContent = 'Stream error.'; } },
        onBytes(bytes) { if (session) session.feed(bytes); },
    });
    session = api.attachStream({
        protocol: 'pinot',
        catchup: wantCatchup,
        readonly: !head.control,
        resizeOwner: Boolean(head.resizeOwner),
        onInput: (pkt) => ws.send(pkt),
        onDetach: () => ws.close(),
    });
    return {ws, session};
}
