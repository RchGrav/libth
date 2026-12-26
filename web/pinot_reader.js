// Pinot v2.0 (PINOT002) archive + live Quad-Stream Split-Plane state model.
// Depends on web/pinot_codec.js (thPinotCodec).
const thPinotRecording = inflate => {
    'use strict';
    const C = globalThis.thPinotCodec || require('./pinot_codec.js');
    const {
        BLOCK_BEATS, LAYERS, BEAT_NS, ASCII, dec, enc,
        bmPrev, bmNext, decodeUndoEntries, decodeBeatRecord, decodeDictSnapshot,
        decodeHistorySlice, newGrid, rotateRows, applySpatialXor, parseArchive,
        wrapLine, logicalCursorPos,
    } = C;

    const playback = globalThis.thPinotStep || require('./pinot_step.js');
    const ptrMod = globalThis.thPinotPointer || require('./pinot_pointer.js');
    const dedupMod = globalThis.thSpinnerDedup || require('./search_dedup.js');
    const MAX_SPATIAL_HISTORY = 4096;

    class PinotRecording {
        constructor(bytesOrOpts) {
            if (bytesOrOpts && bytesOrOpts.live) {
                this.isLive = true;
                const rows = Math.max(1, bytesOrOpts.rows || 24);
                const cols = Math.max(1, bytesOrOpts.cols || 80);
                this.arch = { rows, cols, totalBeats: 0, blocks: [], logical: { inherited: 0, osc8: [''], sparse: [], lines: [] }, undoRaw: new Uint8Array(0) };
                this.endNs = 0;
            } else {
                this.isLive = false;
                this.arch = parseArchive(bytesOrOpts, inflate);
                this.endNs = this.arch.totalBeats * BEAT_NS;
            }
            this.byBlock = new Map(this.arch.blocks.map(b => [b.index, b]));
            let lastFull = -1;
            for (const [i,b] of this.arch.blocks.entries()) {
                b.previousFull = lastFull;
                for (const [,r] of b.map) {
                    if (r.kf) lastFull = i;
                }
            }
            if (this.isLive) {
                this._livePtr = ptrMod.createLivePointer();
                this.pointerAt = t => this._livePtr.at(t);
            } else {
                this.pointerAt = playback.pointerTimeline(this.arch.blocks);
            }
            this.wPlay = this.arch.cols;
            this.hPlay = this.arch.rows;
            this.scrollUp = 0;
            this.minLoadedLine = 0;
            this.resyncHead = 0;
            this.resyncBeat = 0;
            this.lineCreatedBeat = new Map();
            this.liveBeat = 0;
            this.liveSnapshotGen = 0;
            this.sessionGen = 1;
            this.detached = false;
            this.preview = null;
            this.spatialHistory = [];
            this._spatialDedup = dedupMod.createHistory(this.spatialHistory, MAX_SPATIAL_HISTORY, 3);
            this._spatialLast = [];
            this._spatialRowHash = [];
            this._inlineSpatial = [];
            this.resetPicture();
            this.f = { pinot: true, rows: this.hPlay, cols: this.wPlay, active: 0, cursor: [0, 0, 1], s: [[], []], ySpatial: 0, visibleSpatial: 0, mouseMode: 0 };
            this.all = true;
            if (this.isLive) this.compose();
            else this.show(0);
        }

        static createLive(rows = 24, cols = 80) { return new PinotRecording({ live: true, rows, cols }); }
        resetPicture() {
            this.wrapIndex = this.wholeBeat = this.baseGrid = null;
            this.activeThalt = 0; this.altOverlays = new Map(); this.thaltHeads = new Map(); this.thaltMinLoaded = new Map();
            this.lineOv = new Map(); this.wrapCache = new Map();
            this.logicalHead = 0; this.tailBytes = 0; this.mouseMode = 0; this.spH = 0; this.spFl = 0;
            this.termRows = this.arch.rows;
            this.minLoadedLine = 0; this.resyncHead = 0; this.resyncBeat = 0;
            this.grid = newGrid(0, this.arch.cols);
            this.cursor = { domain: 0, byteOffset: 0, row: 0, col: 0, flags: 1 };
            this._spatialRowHash = [];
            playback.syncGlyphs(this, ['', ...ASCII]);
        }
        internGlyph(ch) {
            let id = this.glyphIdx.get(ch);
            if (id === undefined) { id = this.glyphs.length; this.glyphs.push(ch); this.glyphIdx.set(ch, id); }
            return id;
        }
        baseArena(slot) { return slot === 0 ? this.arch.logical : this.arch.alts?.[slot - 1]; }
        getLine(id) { return this.lineOv.get(id) || this.baseArena(this.activeThalt || 0)?.lines[id]; }
        wrapCached(id, line, wPlay, clamp) {
            const ver = line.version || 0, hit = this.wrapCache.get(id);
            if (hit && hit.line === line && hit.version === ver && hit.wPlay === wPlay && hit.clamp === clamp) return hit.rows;
            const rows = wrapLine(id, line, wPlay, clamp);
            this.wrapCache.set(id, { line, version: ver, wPlay, clamp, rows });
            return rows;
        }

        unwindUndo(minOff) {
            this.wrapIndex = null;
            this.activeThalt = this.arch.activeThalt || 0;
            this.altOverlays = new Map(); this.thaltHeads = new Map(); this.thaltMinLoaded = new Map();
            this.lineOv.clear();
            let vHead = this.baseArena(this.activeThalt)?.lines.length || 0;
            const entries = decodeUndoEntries(this.arch.undoRaw, minOff);
            for (let i = entries.length - 1; i >= 0; i--) {
                const e = entries[i];
                if (e.kind === 1) this.lineOv.set(e.lineId, e.line);
                else if (e.kind === 2) {
                    vHead = Math.max(vHead, e.oldHead);
                    for (let id = e.newHead; id < e.oldHead; id++) {
                        const base = this.getLine(id);
                        if (base) this.lineOv.set(id, { ...base, truncated: false });
                    }
                } else if (e.kind === 4) {
                    const cur = this.getLine(e.lineId);
                    if (cur) {
                        const raw = enc.encode(cur.text);
                        const merged = new Uint8Array(e.prefix + e.oldBytes.length + Math.max(0, raw.length - e.prefix - e.newLen));
                        merged.set(raw.subarray(0, e.prefix), 0);
                        merged.set(e.oldBytes, e.prefix);
                        merged.set(raw.subarray(e.prefix + e.newLen), e.prefix + e.oldBytes.length);
                        this.lineOv.set(e.lineId, { ...cur, version: Math.max(0, (cur.version || 0) - 1), text: dec.decode(merged) });
                    }
                } else if (e.kind === 5) {
                    vHead = playback.applyReflow(this, e.reflow, false, vHead);
                } else if (e.kind === 6) {
                    this.logicalHead = vHead;
                    playback.switchThalt(this, e.delta);
                    vHead = this.logicalHead;
                }
            }
        }

        applyDictBytes(dictBytes) {
            const snap = decodeDictSnapshot(dictBytes);
            if (!snap) return;
            playback.syncGlyphs(this, ['', ...ASCII, ...snap.entries]);
        }
        applyWelcome(w) {
            if (!w) return;
            this.mouseMode = w.termModes !== undefined ? (w.termModes & 0xff) : this.mouseMode;
            if (!this._welcomed) {
                this._welcomed = true;
                this.activeThalt = w.activeThalt || 0;
            }
            if (w.cols > 0 && w.rows > 0) {
                this.arch.cols = w.cols; this.arch.rows = w.rows;
                if (!this.logicalHead && !this.spH) { this.wPlay = w.cols; this.hPlay = w.rows; this.termRows = w.rows; }
            }
            this.compose();
        }
        ingestHistory(hBytes) {
            this.wrapIndex = null;
            const sl = decodeHistorySlice(hBytes);
            if (sl.osc8.length > this.arch.logical.osc8.length) this.arch.logical.osc8 = sl.osc8;
            const slot = sl.thaltSlot || 0;
            if (slot !== this.activeThalt) {
                let target = this.thaltSlots.get(slot);
                if (!target) { target = new Map(); this.thaltSlots.set(slot, target); }
                const prevMin = this.thaltMinLoaded.get(slot) ?? Infinity;
                if (sl.lines.length) this.thaltMinLoaded.set(slot, Math.min(prevMin, sl.startLine));
                for (let i = 0; i < sl.lines.length; i++) {
                    const id = sl.startLine + i;
                    if (!target.has(id)) target.set(id, sl.lines[i]);
                }
                const prevHead = this.thaltHeads.get(slot)?.[0] || 0;
                this.thaltHeads.set(slot, [Math.max(prevHead, sl.startLine + sl.lines.length), 0]);
                return;
            }
            this.minLoadedLine = sl.lines.length ? Math.min(this.minLoadedLine, sl.startLine) : 0;
            for (let i = 0; i < sl.lines.length; i++) {
                const id = sl.startLine + i;
                if (!this.lineOv.has(id)) this.lineOv.set(id, sl.lines[i]);
                if (!this.lineCreatedBeat.has(id)) {
                    const est = this.resyncHead > 0 ? Math.floor((id * this.resyncBeat) / this.resyncHead) : 0;
                    this.lineCreatedBeat.set(id, est);
                }
            }
            this.sessionGen++;
            this.compose();
        }
        recordSpatialSearch(absBeat) {
            const g = this.grid, { rows, cols } = g, alt = (this.spFl & 1) !== 0;
            if (!rows || !cols) { if (!alt) this._inlineSpatial.length = 0; this._spatialActive = null; return; }
            if (this._spatialLast.length !== rows) { this._spatialLast = new Array(rows); this._spatialRowHash = []; }
            if (!this._spatialActive || this._spatialActive.length !== rows) this._spatialActive = new Array(rows);
            if (!alt && this._inlineSpatial.length > rows) this._inlineSpatial.length = rows;
            const at = absBeat * BEAT_NS;
            for (let y = 0; y < rows; y++) {
                let rh = 0x811c9dc5;
                const rStart = y * cols * 6, rEnd = rStart + cols * 6;
                for (let k = rStart; k < rEnd; k++) rh = Math.imul(rh ^ (g.data[k] | 0), 0x01000193) >>> 0;
                if (this._spatialRowHash[y] === rh) {
                    if (this._spatialActive[y]) this._spatialActive[y].endAt = at;
                    continue;
                }
                this._spatialRowHash[y] = rh;
                const spans = [];
                let s = '', bytePos = 0;
                for (let x = 0; x < cols; x++) {
                    const b6 = (y * cols + x) * 6, attrs = g.data[b6 + 3];
                    if (attrs & 0x1000) continue;
                    const id = g.data[b6], ch = id ? (this.glyphs[id] || ' ') : ' ';
                    const bLen = enc.encode(ch).length, fg = g.data[b6 + 1], bg = g.data[b6 + 2], ul = g.data[b6 + 4], a = attrs & 0x7ff;
                    if (fg || bg || a || ul) {
                        const last = spans[spans.length - 1];
                        if (last && last.offset + last.byteLen === bytePos && last.fg === fg && last.bg === bg && last.attrs === a && last.ul === ul) last.byteLen += bLen;
                        else spans.push({ offset: bytePos, byteLen: bLen, fg, bg, attrs: a, ul });
                    }
                    bytePos += bLen;
                    s += ch;
                }
                const text = s.replace(/ +$/, '');
                if (text !== this._spatialLast[y]) {
                    this._spatialLast[y] = text;
                    if (!text) {
                        this._spatialActive[y] = null;
                        if (!alt) this._inlineSpatial[y] = null;
                        else this._spatialDedup.clearRow(y);
                        continue;
                    }
                    const maxB = bytePos - (s.length - text.length);
                    while (spans.length && spans[spans.length - 1].offset >= maxB) spans.pop();
                    const tail = spans[spans.length - 1];
                    if (tail && tail.offset + tail.byteLen > maxB) tail.byteLen = maxB - tail.offset;
                    const hit = { text, spans: spans.length ? spans : undefined, startAt: at, at, endAt: at, line: y };
                    this._spatialActive[y] = hit;
                    if (!alt) this._inlineSpatial[y] = hit;
                    else this._spatialDedup.push(hit, y);
                } else if (this._spatialActive[y]) {
                    this._spatialActive[y].endAt = at;
                }
            }
        }

        applyRec(rec, absBeat, skipUnwind) {
            if (rec.kf) this.wrapIndex = null;
            for (const op of rec.ops) {
                if ([1,2,3,4,7,8].includes(op.op)) this.changedLine = Math.min(this.changedLine ?? Infinity,
                    op.reflow?.startLine ?? op.lineId ?? op.newCount ?? Math.max(0, this.logicalHead - 1));
            }
            this.cursor = rec.cursor;
            this.mouseMode = rec.kf?.mm ?? rec.mouseMode ?? 0;
            if (!rec.kf) {
                if (rec.glyphs) playback.syncGlyphs(this, ['', ...ASCII, ...rec.glyphs.entries]);
                else if (rec.glyphAdds.length) {
                    for (const [id, txt] of rec.glyphAdds) this.wireGlyphs[id] = txt;
                    playback.syncGlyphs(this);
                }
            }
            const trackBeat = absBeat !== undefined ? absBeat : this.liveBeat;
            if (rec.kf) {
                const hasSwitch = this.isLive && rec.ops.some(op => op.op === 9);
                if (this.isLive && !hasSwitch && rec.kf.at !== undefined && rec.kf.at !== this.activeThalt) {
                    playback.switchThalt(this, this.activeThalt ^ rec.kf.at);
                }
                if (!this.isLive && !skipUnwind && this.arch.undoRaw.length) this.unwindUndo(rec.kf.uo);
                if (!hasSwitch) { this.logicalHead = rec.kf.lh; this.tailBytes = rec.kf.tb; }
                this.spH = rec.kf.spH; this.spFl = rec.kf.spFl;
                this.termRows = rec.kf.termRows || this.arch.rows;
                this.grid = newGrid(rec.kf.spH, rec.kf.termCols);
                if (rec.glyphs) {
                    playback.syncGlyphs(this, ['', ...ASCII, ...rec.glyphs.entries]);
                    applySpatialXor(this.grid, rec.kf.snap);
                } else {
                    const wg = ['', ...ASCII];
                    applySpatialXor(this.grid, rec.kf.snap, s => { const id = wg.length; wg.push(s); return id; });
                    const newcomers = rec.kfOrd !== undefined ? this.arch.kfNewcomers?.[rec.kfOrd] : null;
                    if (newcomers) for (const s of newcomers) wg.push(s);
                    for (const [id, txt] of rec.glyphAdds) wg[id] = txt;
                    playback.syncGlyphs(this, wg);
                }
                this.baseGrid = { rows: this.grid.rows, cols: this.grid.cols, data: this.grid.data.slice() };
                this.baseKfMajor = rec.kf.kfMajor ?? 0;
                this.baseKfMinor = rec.kf.kfMinor ?? 0;
                if (!this.isLive) {
                    for (const op of rec.ops) if (op.op === 0x12) this.cursor = op;
                    return;
                }
                // Live full pictures can also patch, reflow, or withdraw text.
                if (!hasSwitch) {
                    const n = rec.ops.reduce((v, op) => v + (op.op === 1 ? op.lines.length : op.op === 8 ? (op.reflow.newLines - op.reflow.oldLines) : 0), 0);
                    const startLine = Math.max(0, rec.kf.lh - n);
                    this.logicalHead = startLine;
                    if (this.resyncHead === 0) {
                        this.minLoadedLine = startLine;
                        this.resyncHead = rec.kf.lh;
                        this.resyncBeat = trackBeat;
                    } else {
                        this.minLoadedLine = Math.min(this.minLoadedLine, startLine);
                    }
                }
            }
            const canDirect = !rec.kf && !(rec.flags & 128) && !!this.baseGrid && !!rec.differential
                && (rec.differential.baseKfMajor ?? 0) === (this.baseKfMajor ?? 0) && (this.baseKfMinor ?? 0) === 0;
            for (const op of rec.ops) {
                if (rec.kf && op.op >= 0x10 && op.op !== 0x12) continue;
                if (canDirect && (op.op === 0x11 || op.op === 0xf4)) continue;
                if (op.op === 0x01) {
                    for (const l of op.lines) {
                        const id = this.logicalHead++;
                        this.lineOv.set(id, l);
                        if (!this.lineCreatedBeat.has(id)) this.lineCreatedBeat.set(id, trackBeat);
                        this.tailBytes = enc.encode(l.text).length;
                    }
                } else if (op.op === 0x02 && this.logicalHead > 0) {
                    const id = this.logicalHead - 1, prev = this.getLine(id) || { text: '', spans: [], hardNl: false, version: 0 };
                    const base = enc.encode(prev.text).length;
                    const spans = prev.spans ? prev.spans.slice() : [];
                    for (const sp of op.spans || []) spans.push({ ...sp, offset: sp.offset + base });
                    const l = { ...prev, version: (prev.version || 0) + 1, text: prev.text + op.text, spans, hardNl: prev.hardNl || op.hardNl };
                    this.lineOv.set(id, l); this.tailBytes = enc.encode(l.text).length;
                } else if (op.op === 0x03) {
                    this.lineOv.set(op.lineId, op.line);
                    if (op.lineId + 1 === this.logicalHead) this.tailBytes = enc.encode(op.line.text).length;
                } else if (op.op === 0x04) {
                    for (let id = op.newCount; id < op.oldCount; id++) { const b = this.getLine(id); if (b) this.lineOv.set(id, { ...b, truncated: true }); }
                } else if (op.op === 0x05) {
                    this.logicalHead += op.count;
                    if (op.openTail !== undefined) this.tailBytes = op.openTail;
                    else { const tl = this.getLine(this.logicalHead - 1); this.tailBytes = tl ? enc.encode(tl.text).length : 0; }
                } else if (op.op === 0x06) { this.tailBytes += op.delta; }
                else if (op.op === 0x07) {
                    const cur = this.getLine(op.lineId);
                    if (cur) {
                        const raw = enc.encode(cur.text);
                        const merged = new Uint8Array(op.prefix + op.newBytes.length + Math.max(0, raw.length - op.prefix - op.oldBytes.length));
                        merged.set(raw.subarray(0, op.prefix), 0);
                        merged.set(op.newBytes, op.prefix);
                        merged.set(raw.subarray(op.prefix + op.oldBytes.length), op.prefix + op.newBytes.length);
                        this.lineOv.set(op.lineId, { ...cur, version: (cur.version || 0) + 1, text: dec.decode(merged) });
                        if (op.lineId + 1 === this.logicalHead) this.tailBytes = merged.length;
                    }
                } else if (op.op === 0x08) { playback.applyReflow(this, op.reflow, false); }
                else if (op.op === 0x09) { playback.switchThalt(this, op.delta); }
                else if (op.op === 0x10 && (rec.flags & 128)) {
                    this.spH = op.newH; this.spFl = op.flags; this.termRows = op.newRows || this.termRows; this.grid = newGrid(op.newH, op.newW); applySpatialXor(this.grid, op.kf);
                } else if (op.op === 0x11) applySpatialXor(this.grid, op.payload);
                else if (op.op === 0xf4) { rotateRows(this.grid, op.top, op.bot, op.k); applySpatialXor(this.grid, op.payload); }
                else if (op.op === 0x12) this.cursor = op;
            }
            if (rec.kf) { this.logicalHead = rec.kf.lh; this.tailBytes = rec.kf.tb; }
            else if (canDirect) playback.direct(this, rec);
        }

        // Apply a DN_TIMED_FRAME (0x08). SeekPreview updates an isolated preview
        // snapshot and NEVER mutates the live baseline or timeline duration.
        ingestTimedFrame(tf, deferCompose) {
            const absBeat = Math.floor((tf.absTick || 0) / 16);
            if (tf.kind === 1) {
                const pv = PinotRecording.createLive(this.hPlay, this.wPlay);
                pv.arch.logical.osc8 = this.arch.logical.osc8.slice();
                if (tf.dictBytes && tf.dictBytes.length) pv.applyDictBytes(tf.dictBytes);
                if (tf.frameBytes && tf.frameBytes.length) {
                    const [rec] = decodeBeatRecord(tf.frameBytes, 0, absBeat % BLOCK_BEATS);
                    pv.applyRec(rec, absBeat);
                }
                pv.endNs = this.endNs;
                pv.liveBeat = absBeat;
                pv.liveSnapshotGen = tf.snapshotGen || 0;
                pv.compose();
                pv.all = true;
                this.preview = pv;
                this.detached = true;
                return pv;
            }
            // Keep contiguous catch-up history intact across silent gaps; only reset if time jumps backward.
            if (tf.kind === 2 && this.received?.length && absBeat < this.received[this.received.length - 1].at) {
                this.received = [];
            }
            if (tf.frameBytes && tf.frameBytes.length) {
                const [rec] = decodeBeatRecord(tf.frameBytes, 0, absBeat % BLOCK_BEATS);
                playback.remember(this,rec,absBeat,tf.kind);
                if (tf.dictBytes?.length) this.applyDictBytes(tf.dictBytes);
                this.applyRec(rec, absBeat);
            } else if (tf.dictBytes?.length) this.applyDictBytes(tf.dictBytes);
            this.liveBeat = Math.max(this.liveBeat, absBeat);
            const nextEndNs = Math.max(this.endNs, (absBeat + 1) * BEAT_NS);
            if (nextEndNs > this.endNs) {
                this.endNs = nextEndNs;
                this._liveFramePerfMs = typeof performance !== 'undefined' ? performance.now() : 0;
            }
            if (tf.snapshotGen) this.liveSnapshotGen = tf.snapshotGen;
            this.sessionGen++;
            this.recordSpatialSearch(absBeat);
            if (tf.kind === 2 && !this.catchingUp) {
                this.preview = null;
                this.detached = false;
            }
            if (!deferCompose) this.compose();
            this.all = true;
            return this;
        }

        localSeek(tick) { return playback.rewind(this,tick); }
        exitPreview() { this.preview = null; this.detached = false; return this.compose(); }
        displaySource() { return (this.detached && this.preview) ? this.preview : this; }
        exportSearchSnapshot() {
            const lines = [];
            const active = this.activeThalt || 0;
            const slots = 1 + (this.arch.alts?.length || 0);
            const maxSlot = Math.max(slots, active + 1, ...Array.from(this.thaltHeads?.keys() || []).map(k => k + 1));
            for (let slot = 0; slot < maxSlot; slot++) {
                const head = slot === active ? this.logicalHead : (this.thaltHeads?.get(slot)?.[0] ?? (this.baseArena(slot)?.lines.length || 0));
                const ov = slot === active ? this.lineOv : this.altOverlays?.get(slot);
                const base = this.baseArena(slot);
                for (let id = 0; id < head; id++) {
                    const l = ov?.get(id) || base?.lines[id];
                    if (l && !l.truncated && l.text) {
                        const text = playback.canonicalText(l);
                        lines.push({ id, thalt: slot, text, spans: l.spans?.length ? l.spans : undefined, at: (slot === 0 ? (this.lineCreatedBeat.get(id) ?? 0) : this.liveBeat) * BEAT_NS });
                    }
                }
            }
            const spatial = this.spatialHistory.concat(this._inlineSpatial.filter(Boolean));
            const activeBeats = this.received ? this.received.map(e => e.at) : [];
            return { sessionGen: this.sessionGen, endNs: this.endNs, rows: this.hPlay, cols: this.wPlay, lines, spatial, activeBeats };
        }

        seekBeat(target) {
            if (playback.step(this, target)) return;
            this.wholeBeat = target;
            const blocks = this.arch.blocks;
            if (!blocks.length) { this.compose(); return; }
            const tBlk = Math.floor(target / BLOCK_BEATS), tIn = target % BLOCK_BEATS;
            let lo = 0, hi = blocks.length;
            while (lo < hi) {
                const mid = Math.floor((lo + hi) / 2);
                if (blocks[mid].index <= tBlk) lo = mid + 1;
                else hi = mid;
            }
            let tPos = lo - 1;
            if (tPos < 0) { this.resetPicture(); this.compose(); return; }
            let bit = bmPrev(blocks[tPos].activeBm, blocks[tPos].index === tBlk ? tIn : BLOCK_BEATS - 1);
            if (bit < 0 && --tPos >= 0) bit = bmPrev(blocks[tPos].activeBm, BLOCK_BEATS - 1);
            if (bit < 0) { this.resetPicture(); this.compose(); return; }
            let k = tPos, kb = bmPrev(blocks[k].kfBm, bit);
            if (kb < 0) {
                k = blocks[k].previousFull;
                if (k < 0) throw new Error('missing base');
                kb = bmPrev(blocks[k].kfBm, BLOCK_BEATS - 1);
            }
            playback.replaySeek(this, blocks, k, kb, tPos, bit, target);
            this._beatEnd = { beat: target, spH: this.spH, spFl: this.spFl, termRows: this.termRows, cols: this.grid.cols, data: this.grid.data.slice(), logicalHead: this.logicalHead, tailBytes: this.tailBytes, unwound: 0 };
            this.compose();
            this.all = true;
        }

        compose() { return playback.composeViewport(this, LAYERS, enc, logicalCursorPos); }

        blitSpatial(scr, srcTop, yDst, maxRows, wPlay) {
            const cr = Math.min(maxRows, Math.max(0, this.grid.rows - srcTop), scr[0].length / wPlay - yDst);
            const cc = Math.min(wPlay, this.grid.cols);
            for (let r = 0; r < cr; r++) {
                for (let c = 0; c < cc; c++) {
                    const si = (srcTop + r) * this.grid.cols + c, di = (yDst + r) * wPlay + c;
                    for (let l = 0; l < LAYERS; l++) scr[l][di] = this.grid.data[si * 6 + l];
                }
            }
        }

        resizeViewport(newW, newH) {
            let anchor = null;
            if (this.scrollUp > 0 && this._wrapped && this._wrapped[this._topRow]) {
                const top = this._wrapped[this._topRow];
                anchor = [top.lineId, top.graphemeOff];
            }
            this.wPlay = Math.max(1, newW);
            this.hPlay = Math.max(1, newH);
            if (anchor) {
                const hLog = Math.max(0, this.hPlay - this.spH);
                const rebuilt = [];
                for (let id = 0; id < this.logicalHead; id++) {
                    const l = this.getLine(id);
                    if (!l || l.truncated) continue;
                    const clamp = id === this.logicalHead - 1 ? this.tailBytes : undefined;
                    for (const wr of this.wrapCached(id, l, this.width(), clamp)) rebuilt.push(wr);
                }
                let hit = 0;
                for (let i = 0; i < rebuilt.length; i++) {
                    if (rebuilt[i].lineId === anchor[0] && rebuilt[i].graphemeOff <= anchor[1]) hit = i;
                }
                this.scrollUp = Math.max(0, rebuilt.length - hit - hLog);
            }
            return this.compose();
        }

        syncSpinners(seconds) {
            if (!this.spinners?.size) return false;
            const tNsBig = BigInt(Math.max(0, Math.round(seconds * 1e9)));
            let changed = false;
            for (const [id, sp] of this.spinners) {
                const next = playback.evalSpinner(sp, tNsBig);
                if (this.glyphs[id] !== next) { this.glyphs[id] = next; changed = true; }
            }
            if (changed) this.all = true;
            return changed;
        }
        hasActiveSpinners() {
            if (!this.spinners?.size || !this.spH || !this.grid?.data) return false;
            const d = this.grid.data;
            for (let i = 0; i < d.length; i += 6) {
                if (this.spinners.has(d[i])) return true;
            }
            return false;
        }
        liveSpinnerSec(nowMs) {
            const base = (this.endNs || 0) / 1e9;
            if (!this._liveFramePerfMs) return base;
            return base + Math.max(0, (nowMs - this._liveFramePerfMs) / 1000);
        }

        seekSubbeat(beat, frac) {
            const block = this.byBlock.get(Math.floor(beat / BLOCK_BEATS));
            const rec = block?.map.get(beat % BLOCK_BEATS);
            if (!rec?.ops.some(op => op.op === 0x13)) {
                this.seekBeat(beat);
                return;
            }
            if (this.wholeBeat !== beat || this._beatEnd?.beat !== beat) {
                this.seekBeat(beat);
            }
            const end = this._beatEnd;
            if (!end || end.beat !== beat) return;
            const probeGrid = { rows: end.spH, cols: end.cols };
            let total = 0, boundary = null;
            for (let i = rec.ops.length - 1; i >= 0; i--) {
                const op = rec.ops[i];
                if (op.op === 0x10) { boundary = op; continue; }
                if (op.op !== 0x13) continue;
                for (let j = op.pictures.length - 1; j >= 0; j--) {
                    if (boundary) {
                        const before = rec.ops.slice(0, i).reverse().find(r => r.op === 0x10);
                        const old = before || decodeUndoEntries(this.arch.undoRaw, boundary.prevUndo)[0];
                        probeGrid.rows = old.newH ?? old.oldH;
                        probeGrid.cols = old.newW ?? old.oldW;
                        boundary = null;
                    }
                    const pic = op.pictures[j];
                    total += pic.isRun ? applySpatialXor.countRun(probeGrid, pic.payload) : 1;
                }
            }
            const f = Math.max(0, Math.min(1 - 1e-12, frac || 0));
            const k = Math.min(total, Math.floor(f * (total + 1)));
            const unwindSteps = total - k;
            if (end.unwound === unwindSteps) return;
            this.spH = end.spH; this.spFl = end.spFl; this.termRows = end.termRows;
            this.grid = { rows: end.spH, cols: end.cols, data: end.data.slice() };
            this.logicalHead = end.logicalHead; this.tailBytes = end.tailBytes;
            end.unwound = unwindSteps;
            if (unwindSteps > 0) this.reversePictures(rec, unwindSteps);
            else { this.compose(); this.all = true; }
        }
        reversePictures(rec, unwindSteps, geometry) {
            const state = { remaining: unwindSteps };
            let boundary, changed = false, withdrawn = 0;
            outer: for (let i = rec.ops.length - 1; i >= 0; i--) {
                const op = rec.ops[i];
                if (op.op === 0x10) boundary = op;
                if (op.op !== 0x13) continue;
                for (let j = op.pictures.length - 1; j >= 0; j--) {
                    if (state.remaining <= 0) break outer;
                    const picture = op.pictures[j];
                    if (boundary) {
                        const before = rec.ops.slice(0, i).reverse().find(r => r.op === 0x10);
                        const old = before || geometry || decodeUndoEntries(this.arch.undoRaw, boundary.prevUndo)[0];
                        this.spH = old.newH ?? old.oldH;
                        this.spFl = old.flags ?? old.oldFl;
                        this.grid = newGrid(this.spH, old.newW ?? old.oldW);
                        if (this.spH === 1 && !(this.spFl & 1)) withdrawn++;
                        boundary = null;
                    }
                    if (picture.isRun) {
                        const res = applySpatialXor.peelRun(this.grid, picture.payload, state);
                        if (res.changed) changed = true;
                        if (res.stopped) break outer;
                    } else {
                        applySpatialXor(this.grid, picture.payload);
                        state.remaining--;
                        changed = true;
                    }
                }
            }
            if (withdrawn) {
                this.logicalHead = Math.max(0, this.logicalHead - withdrawn);
                this.tailBytes = enc.encode(this.getLine(this.logicalHead - 1)?.text || "").length;
            }
            if (changed) { this.compose(); this.all = true; }
        }

        show(seconds) {
            const s = Math.max(0, seconds);
            const pos = s * 16;
            const beat = Math.floor(pos);
            if (this.playRate >= 8) this.seekBeat(beat);
            else this.seekSubbeat(beat, pos - beat);
            this.syncSpinners(s);
        }
        width() { return this.spH ? this.grid.cols : this.wPlay; }
    }
    return PinotRecording;
};
if (typeof module !== 'undefined') module.exports = thPinotRecording;
