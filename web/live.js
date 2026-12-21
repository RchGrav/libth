function thLive({root,frame,hooks,crt}, options, clear) {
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

    function encodePinotUpMouse(kind, col, row, button, mods, subcellQ4) {
        const k = (kind === 'move' || kind === 'drag') ? 0 : kind === 'press' ? 1 : kind === 'release' ? 2
            : kind === 'wheelUp' ? 3 : kind === 'wheelDown' ? 4 : kind === 'wheelLeft' ? 5 : 6;
        const isWheelOrMove = kind === 'move' || kind === 'wheelUp' || kind === 'wheelDown' || kind === 'wheelLeft' || kind === 'wheelRight';
        const b = isWheelOrMove ? 3 : button === 1 ? 1 : button === 2 ? 2 : 0;
        const m = (mods && mods.shiftKey ? 1 : 0) | (mods && mods.altKey ? 2 : 0) | (mods && mods.ctrlKey ? 4 : 0);
        return Uint8Array.of(0x30, 8, k, b, m, subcellQ4 & 0xff, col & 0xff, (col >>> 8) & 0xff, row & 0xff, (row >>> 8) & 0xff);
    }

    function attachStream(options) {
        if (typeof thStream === 'undefined') throw new Error('thStream module unavailable');
        let streamSession;
        const opts = options || {};
        const client = thStream.createClient(fzstd.decompress);
        const emit = (pkt, meta) => { if (pkt && typeof opts.onInput === 'function') opts.onInput(pkt, meta); };
        const link = thStream.createMouseLink();
        // Coalesce motion on a paint boundary. Flush before discrete input
        // so a drag cannot arrive after its release, paste or keystroke.
        let queued=0, lastMove;
        function flush(){
            cancelAnimationFrame(queued);
            queued=0;
            while(link.hasPending()) emit(link.flushPacket(),lastMove);
        }
        function sendMouse(kind,col,row,button,mods,subcellQ4) {
            const q4 = (subcellQ4 | 0) & 0xff;
            if (opts.protocol === 'pinot') {
                const pkt = encodePinotUpMouse(kind, col, row, button, mods, q4);
                lastMove = {type: 'mouse', kind, col, row, subcellQ4: q4};
                emit(pkt, lastMove);
                return;
            }
            if (!link.push(kind,col,row,button,mods)) return;
            lastMove={type:'mouse',kind,col,row,subcellQ4:q4};
            if (kind==='move'||kind==='drag') queued ||= requestAnimationFrame(flush);
            else flush();
        }
        const held=new Set();
        const localHeld=new Set();
        function isMouseReporting() {
            const mm = client.source && client.source.f && client.source.f.mouseMode;
            if (opts.protocol === 'pinot' && typeof mm === 'number') return (mm & 0x07) !== 0;
            return Boolean(client.mouseReporting());
        }
        let last;
        let liveDetached = false;
        const disposers = [];
        const listen = (el, ev, fn, cfg) => {
            el.addEventListener(ev, fn, cfg);
            disposers.push(() => el.removeEventListener(ev, fn, cfg));
        };

        // Hidden <textarea> bridge for mobile soft keyboards & IME composition.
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
                if (e.data) {
                    flush();
                    snapLive();
                    emit(thStream.encodeRawInput(e.data), {type: 'text', text: e.data});
                }
                ime.value = '';
            });
            listen(ime, 'input', (e) => {
                if (e.isComposing || !ime.value) return;
                const txt = ime.value;
                ime.value = '';
                flush();
                snapLive();
                emit(thStream.encodeRawInput(txt), {type: 'text', text: txt});
            });
        }

        // ● LIVE playhead split: scrubbing backward detaches the camera while
        // live deltas keep recording; typing or clicking ● LIVE snaps back.
        let liveBtn = null;
        function updateLiveBadge() {
            if (!liveBtn) return;
            liveBtn.dataset.liveState = liveDetached ? 'history' : 'live';
            liveBtn.textContent = liveDetached ? '○ HISTORY · Go LIVE' : '● LIVE';
        }
        function snapLive() {
            if (!liveDetached) return;
            liveDetached = false;
            updateLiveBadge();
            if (typeof opts.onLiveSnap === 'function') opts.onLiveSnap();
        }
        if (opts.showLiveButton !== false && typeof document !== 'undefined' && document.createElement && root && root.appendChild) {
            liveBtn = document.createElement('button');
            liveBtn.type = 'button';
            liveBtn.dataset.pinotLive = '1';
            updateLiveBadge();
            listen(liveBtn, 'click', () => snapLive());
            root.appendChild(liveBtn);
            disposers.push(() => liveBtn.remove());
        }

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
                flush();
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
                    flush();
                    emit(thStream.encodePasteInput(txt), {type: 'paste', text: txt});
                }
            });
        }

        if (!opts.readonly && opts.captureMouse !== false) {
            listen(frame, 'mousedown', (e) => {
                root.focus({preventScroll: true});
                if (!opts.alwaysMouse && !isMouseReporting()) {
                    localHeld.add(e.button);
                    return;
                }
                const cell = cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                last=cell;
                held.add(e.button);
                sendMouse('press',cell.col,cell.row,e.button,e,cell.subcellQ4);
            });
            listen(window,'mousemove', e=>{
                if (localHeld.size > 0) return;
                const tracking=(client.source.f.extra?.[5]>>3)&3;
                if (held.size > 0) {
                    if (!opts.alwaysMouse && tracking < 1) return;
                } else if (!opts.alwaysMouse && (!isMouseReporting() || tracking < 2)) {
                    return;
                }
                const cell=cellFromPointer(e);
                if (!cell) return;
                last=cell;
                sendMouse(held.size?'drag':'move',cell.col,cell.row,held.size?held.values().next().value:3,e,cell.subcellQ4);
            });
            function release(btn,e) {
                if (localHeld.delete(btn)) return;
                if (!held.delete(btn)) return;
                const cell=cellFromPointer(e)||last;
                sendMouse('release',cell.col,cell.row,btn,e,cell.subcellQ4);
            }
            listen(window,'mouseup',e=>release(e.button,e));
            listen(window,'blur',()=>{
                localHeld.clear();
                for(const btn of held) release(btn,{clientX:-1,clientY:-1});
            });
            listen(frame,'wheel',e=>{
                if (localHeld.size > 0 || (!opts.alwaysMouse && !isMouseReporting())) return;
                const cell=cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                e.stopImmediatePropagation();
                if (e.deltaY) sendMouse(e.deltaY<0?'wheelUp':'wheelDown',cell.col,cell.row,3,e,cell.subcellQ4);
                if (e.deltaX) sendMouse(e.deltaX<0?'wheelLeft':'wheelRight',cell.col,cell.row,3,e,cell.subcellQ4);
            },{capture:true,passive:false});
        }

        streamSession = {
            client,
            ime,
            liveButton: liveBtn,
            cellFromPointer,
            isLive: () => !liveDetached,
            detachLive() {
                liveDetached = true;
                updateLiveBadge();
            },
            snapLive,
            feed(bytes) {
                const evs = client.feed(bytes);
                if (!liveDetached) hooks.renderLive(client.source);
                return evs;
            },
            sendKey: (key, mods) => { snapLive(); emit(thStream.encodeKeyInput(key, mods), {type: 'key', key}); },
            sendMouse,
            sendPaste: (text) => { snapLive(); emit(thStream.encodePasteInput(text), {type: 'paste'}); },
            sendResize: (rows, cols) => emit(thStream.encodeResizeInput(rows, cols), {type: 'resize', rows, cols}),
            sendRaw: (raw) => { snapLive(); emit(thStream.encodeRawInput(raw), {type: 'raw'}); },
            detach() {
                flush();
                for (const fn of disposers) fn();
                disposers.length = 0;
                if (streamSession === this) {
                    streamSession = null; clear();
                    hooks.setLiveSource(null);
                }
            },
        };
        return streamSession;
    }

    return attachStream(options);
}
