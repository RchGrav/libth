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
        const col = Math.floor(ux * f.cols);
        const row = Math.floor(uy * f.rows);
        if (col < 0 || col >= f.cols || row < 0 || row >= f.rows) return null;
        return {col, row};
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
        function sendMouse(kind,col,row,button,mods) {
            if (!link.push(kind,col,row,button,mods)) return;
            lastMove={type:'mouse',kind,col,row};
            if (kind==='move'||kind==='drag') queued ||= requestAnimationFrame(flush);
            else flush();
        }
        const held=new Set();
        let last;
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
                if (!opts.alwaysMouse && !client.mouseReporting()) return;
                const cell = cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                last=cell;
                held.add(e.button);
                sendMouse('press',cell.col,cell.row,e.button,e);
            });
            listen(window,'mousemove', e=>{
                const tracking=(client.source.f.extra?.[5]>>3)&3;
                if (!opts.alwaysMouse && (!client.mouseReporting() || tracking < (held.size?1:2))) return;
                const cell=cellFromPointer(e);
                if (!cell) return;
                last=cell;
                sendMouse(held.size?'drag':'move',cell.col,cell.row,held.values().next().value,e);
            });
            function release(btn,e) {
                if (!held.delete(btn)) return;
                const cell=cellFromPointer(e)||last;
                sendMouse('release',cell.col,cell.row,btn,e);
            }
            listen(window,'mouseup',e=>release(e.button,e));
            listen(window,'blur',()=>{for(const btn of held) release(btn,{clientX:-1,clientY:-1});});
            listen(frame,'wheel',e=>{
                if (!opts.alwaysMouse && !client.mouseReporting()) return;
                const cell=cellFromPointer(e);
                if (!cell) return;
                e.preventDefault();
                e.stopImmediatePropagation();
                if (e.deltaY) sendMouse(e.deltaY<0?'wheelUp':'wheelDown',cell.col,cell.row,0,e);
                if (e.deltaX) sendMouse(e.deltaX<0?'wheelLeft':'wheelRight',cell.col,cell.row,0,e);
            },{capture:true,passive:false});
        }

        streamSession = {
            client,
            feed(bytes) {
                const evs = client.feed(bytes);
                hooks.renderLive(client.source);
                return evs;
            },
            sendKey: (key, mods) => emit(thStream.encodeKeyInput(key, mods), {type: 'key', key}),
            sendMouse,
            sendPaste: (text) => emit(thStream.encodePasteInput(text), {type: 'paste'}),
            sendResize: (rows, cols) => emit(thStream.encodeResizeInput(rows, cols), {type: 'resize', rows, cols}),
            sendRaw: (raw) => emit(thStream.encodeRawInput(raw), {type: 'raw'}),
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
