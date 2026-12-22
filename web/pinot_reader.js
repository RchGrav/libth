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
            this.dictEvents = [];
            let lastFull = -1;
            for (const [i,b] of this.arch.blocks.entries()) {
                b.previousFull = lastFull;
                for (const [bit,r] of b.map) {
                    if (r.kf) lastFull = i;
                    else if (r.glyphs || r.glyphAdds.length) this.dictEvents.push([b.index*BLOCK_BEATS+bit, r]);
                }
            }
            this.pointerAt = playback.pointerTimeline(this.arch.blocks);
            this.wPlay = this.arch.cols;
            this.hPlay = this.arch.rows;
            this.scrollUp = 0;
            this.lineCreatedBeat = new Map();
            this.liveBeat = 0;
            this.liveSnapshotGen = 0;
            this.sessionGen = 1;
            this.detached = false;
            this.preview = null;
            this.spatialHistory = [];
            this._spatialLast = [];
            this.resetPicture();
            this.f = { pinot: true, rows: this.hPlay, cols: this.wPlay, active: 0, cursor: [0, 0, 1], s: [[], []], ySpatial: 0, visibleSpatial: 0, mouseMode: 0 };
            this.all = true;
            if (this.isLive) this.compose();
            else this.show(0);
        }

        static createLive(rows = 24, cols = 80) { return new PinotRecording({ live: true, rows, cols }); }
        resetPicture() {
            this.wrapIndex = this.wholeBeat = this.baseGrid = null;
            this.lineOv = new Map(); this.wrapCache = new Map();
            this.logicalHead = 0; this.tailBytes = 0; this.mouseMode = 0; this.spH = 0; this.spFl = 0;
            this.grid = newGrid(0, this.arch.cols);
            this.cursor = { domain: 0, byteOffset: 0, row: 0, col: 0, flags: 1 };
            this.glyphs = ['', ...ASCII];
            this.glyphIdx = new Map(this.glyphs.map((g, i) => [g, i]));
        }
        internGlyph(ch) {
            let id = this.glyphIdx.get(ch);
            if (id === undefined) { id = this.glyphs.length; this.glyphs.push(ch); this.glyphIdx.set(ch, id); }
            return id;
        }
        getLine(id) { return this.lineOv.get(id) || this.arch.logical.lines[id]; }
        wrapCached(id, line, wPlay, clamp) {
            const ver = line.version || 0, hit = this.wrapCache.get(id);
            if (hit && hit.line === line && hit.version === ver && hit.wPlay === wPlay && hit.clamp === clamp) return hit.rows;
            const rows = wrapLine(id, line, wPlay, clamp);
            this.wrapCache.set(id, { line, version: ver, wPlay, clamp, rows });
            return rows;
        }

        unwindUndo(minOff) {
            this.wrapIndex = null;
            this.lineOv.clear();
            const entries = decodeUndoEntries(this.arch.undoRaw, minOff);
            for (let i = entries.length - 1; i >= 0; i--) {
                const e = entries[i];
                if (e.kind === 1) this.lineOv.set(e.lineId, e.line);
                else if (e.kind === 2) {
                    for (let id = e.newHead; id < e.oldHead; id++) {
                        const base = this.arch.logical.lines[id];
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
                    playback.applyReflow(this, e.reflow, false);
                }
            }
        }

        applyDictBytes(dictBytes) {
            const snap = decodeDictSnapshot(dictBytes);
            if (!snap) return;
            this.glyphs = ['', ...ASCII, ...snap.entries];
            this.glyphIdx = new Map(this.glyphs.map((g, i) => [g, i]));
        }
        applyWelcome(w) {
            if (!w) return;
            this.mouseMode = w.termModes !== undefined ? (w.termModes & 0xff) : this.mouseMode;
            if (w.cols > 0 && w.rows > 0) {
                this.arch.cols = w.cols; this.arch.rows = w.rows;
                if (!this.logicalHead && !this.spH) { this.wPlay = w.cols; this.hPlay = w.rows; }
            }
            this.compose();
        }
        ingestHistory(hBytes) {
            this.wrapIndex = null;
            const sl = decodeHistorySlice(hBytes);
            if (sl.osc8.length > this.arch.logical.osc8.length) this.arch.logical.osc8 = sl.osc8;
            for (let i = 0; i < sl.lines.length; i++) {
                const id = sl.startLine + i;
                if (!this.lineOv.has(id)) this.lineOv.set(id, sl.lines[i]);
            }
            this.sessionGen++;
            this.compose();
        }
        recordSpatialSearch(absBeat) {
            const g = this.grid, { rows, cols } = g;
            if (!rows || !cols) return;
            if (this._spatialLast.length !== rows) this._spatialLast = new Array(rows);
            const at = absBeat * BEAT_NS;
            for (let y = 0; y < rows; y++) {
                let s = '';
                for (let x = 0; x < cols; x++) {
                    const idx = y * cols + x, id = g.data[idx*6];
                    s += id ? (this.glyphs[id] || ' ') : ' ';
                }
                const text = s.replace(/ +$/, '');
                if (text !== this._spatialLast[y]) {
                    this._spatialLast[y] = text;
                    if (text) {
                        this.spatialHistory.push({ text, at, line: y });
                        if (this.spatialHistory.length > MAX_SPATIAL_HISTORY) this.spatialHistory.shift();
                    }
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
            if (rec.glyphs) {
                const old=this.glyphs;
                this.glyphs = ['', ...ASCII, ...rec.glyphs.entries];
                this.glyphIdx = new Map(this.glyphs.map((g, i) => [g, i]));
                if (rec.flags & 128) playback.remap(this.grid,old,this.glyphIdx);
            } else for (const [id, txt] of rec.glyphAdds) { this.glyphs[id] = txt; this.glyphIdx.set(txt, id); }
            const trackBeat = absBeat !== undefined ? absBeat : this.liveBeat;
            if (rec.kf) {
                if (!this.isLive && !skipUnwind && this.arch.undoRaw.length) this.unwindUndo(rec.kf.uo);
                this.logicalHead = rec.kf.lh; this.tailBytes = rec.kf.tb;
                this.spH = rec.kf.spH; this.spFl = rec.kf.spFl;
                this.grid = newGrid(rec.kf.spH, rec.kf.termCols);
                applySpatialXor(this.grid, rec.kf.snap);
                this.baseGrid = { rows: this.grid.rows, cols: this.grid.cols, data: this.grid.data.slice() };
                if (!this.isLive) {
                    for (const op of rec.ops) if (op.op === 0x12) this.cursor = op;
                    return;
                }
                // Live full pictures can also patch or withdraw text.
                const n = rec.ops.reduce((v, op) => v + (op.op === 1 ? op.lines.length : 0), 0);
                this.logicalHead = Math.max(0, rec.kf.lh - n);
            }
            for (const op of rec.ops) {
                if (rec.kf && op.op >= 0x10 && op.op !== 0x12) continue;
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
                else if (op.op === 0x10 && (rec.flags & 128)) {
                    this.spH = op.newH; this.spFl = op.flags; this.grid = newGrid(op.newH, op.newW); applySpatialXor(this.grid, op.kf);
                } else if (op.op === 0x11) applySpatialXor(this.grid, op.payload);
                else if (op.op === 0xf4) { rotateRows(this.grid, op.top, op.bot, op.k); applySpatialXor(this.grid, op.payload); }
                else if (op.op === 0x12) this.cursor = op;
            }
            if (rec.kf) { this.logicalHead = rec.kf.lh; this.tailBytes = rec.kf.tb; }
            else if (!(rec.flags & 128)) playback.direct(this, rec);
        }

        // Apply a DN_TIMED_FRAME (0x08). SeekPreview updates an isolated preview
        // snapshot and NEVER mutates the live baseline or timeline duration.
        ingestTimedFrame(tf) {
            const absBeat = Math.floor((tf.absTick || 0) / 64);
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
            // A resync may bridge missing frames. Never interpolate over that gap.
            if (tf.kind === 2) this.received = [];
            if (tf.frameBytes && tf.frameBytes.length) {
                const [rec] = decodeBeatRecord(tf.frameBytes, 0, absBeat % BLOCK_BEATS);
                playback.remember(this,rec,absBeat,tf.kind);
                if (tf.dictBytes?.length) this.applyDictBytes(tf.dictBytes);
                this.applyRec(rec, absBeat);
            } else if (tf.dictBytes?.length) this.applyDictBytes(tf.dictBytes);
            this.liveBeat = Math.max(this.liveBeat, absBeat);
            this.endNs = Math.max(this.endNs, (absBeat + 1) * BEAT_NS);
            if (tf.snapshotGen) this.liveSnapshotGen = tf.snapshotGen;
            this.sessionGen++;
            this.recordSpatialSearch(absBeat);
            if (tf.kind === 2) {
                this.preview = null;
                this.detached = false;
            }
            this.compose();
            this.all = true;
            return this;
        }

        localSeek(tick) { return playback.rewind(this,tick); }
        exitPreview() { this.preview = null; this.detached = false; return this.compose(); }
        displaySource() { return (this.detached && this.preview) ? this.preview : this; }
        exportSearchSnapshot() {
            const lines = [];
            for (let id = 0; id < this.logicalHead; id++) {
                const l = this.getLine(id);
                if (l && !l.truncated && l.text) lines.push({ id, text: l.text, at: (this.lineCreatedBeat.get(id) ?? 0) * BEAT_NS });
            }
            return { sessionGen: this.sessionGen, endNs: this.endNs, rows: this.hPlay, cols: this.wPlay, lines, spatial: this.spatialHistory.slice() };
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
            this.compose();
            this.all = true;
        }

        compose() {
            this.paintScroll = this.scrollUp;
            // Keep the requested viewport separate so seeking to pure console
            // restores reflow. Scale the entire grid, including the last column.
            const w = this.width(), h = (this.spFl & 1) ? this.grid.rows : this.hPlay, cells = w * h;
            const scr = (this.spFl & 1 && this.grid.flat) || Array.from({length: LAYERS}, () => new Uint32Array(cells));
            const alt = (this.spFl & 1) !== 0, pinned = (this.spFl & 2) !== 0;
            const cFlags = this.cursor.flags !== undefined ? this.cursor.flags : 1;
            if (alt) {
                if (!this.grid.flat) { this.blitSpatial(scr, 0, h, w); this.grid.flat = scr; }
                const cr = Math.min(Math.max(0, h - 1), this.cursor.row || 0);
                const cc = Math.min(Math.max(0, w - 1), this.cursor.col || 0);
                this.f = { pinot: true, rows: h, cols: w, active: 0, row: cr, col: cc, flags: cFlags, cursor: [cr, cc, cFlags], s: [scr, scr], ySpatial: 0, visibleSpatial: Math.min(h, this.spH), mouseMode: this.mouseMode };
                return this.f;
            }
            const hLog = Math.max(0, h - this.spH);
            const {allWrapped, tailLine, tailWrapCount} = playback.wrapped(this, w);
            // At zero offset bit 5 distinguishes a CR on the open line
            // from the next unwritten row after a hard break.
            const next = !this.spH && !this.cursor.domain && !this.cursor.byteOffset &&
                !(cFlags & 32) && !!tailLine?.hardNl && this.tailBytes === enc.encode(tailLine.text).length;
            const rWrapped = allWrapped.length + Number(next);
            const displaced = pinned ? 0 : Math.min(h, this.spH, this.scrollUp);
            const endIdx = Math.max(0, rWrapped - this.scrollUp + displaced);
            const startIdx = Math.max(0, endIdx - hLog - displaced);
            for (let r = startIdx; r < Math.min(endIdx, allWrapped.length); r++) {
                const wr = allWrapped[r], rowBase = (r - startIdx) * w, spans = wr.spans || [];
                let si = 0, col = 0;
                for (const c of wr.cells) {
                    if (col + c.cw > w) break;
                    while (si < spans.length && spans[si].offset + spans[si].byteLen <= c.byteOff) si++;
                    const sp = si < spans.length && c.byteOff >= spans[si].offset && c.byteOff < spans[si].offset + spans[si].byteLen ? spans[si] : null;
                    const fg = sp ? sp.fg : 0, bg = sp ? sp.bg : 0, attrs = sp ? sp.attrs : 0, ul = sp ? sp.ul : 0, link = sp ? sp.linkId : 0;
                    const gid = (c.ch === ' ' && bg === 0 && attrs === 0 && link === 0) ? 0 : this.internGlyph(c.ch);
                    const idx = rowBase + col;
                    scr[0][idx] = gid; scr[1][idx] = fg; scr[2][idx] = bg;
                    scr[3][idx] = c.cw === 2 ? (attrs | 0x0800) : attrs; scr[4][idx] = ul; scr[5][idx] = link;
                    if (c.cw === 2 && col + 1 < w) {
                        scr[0][idx + 1] = 0; scr[1][idx + 1] = fg; scr[2][idx + 1] = bg;
                        scr[3][idx + 1] = attrs | 0x1000; scr[4][idx + 1] = ul; scr[5][idx + 1] = link;
                    }
                    col += c.cw;
                }
            }
            const yBase = pinned ? hLog : Math.min(rWrapped, hLog);
            const ySp = yBase + displaced, visSp = Math.min(h - ySp, this.spH);
            if (visSp > 0 && ySp < h) this.blitSpatial(scr, ySp, visSp, w);
            this._wrapped = allWrapped;
            this._topRow = startIdx;
            let cr = 0, cc = 0;
            if (this.cursor.domain === 1) {
                cr = Math.min(Math.max(0, h - 1), ySp + (this.cursor.row || 0));
                cc = Math.min(Math.max(0, w - 1), this.cursor.col || 0);
            } else if (next) {
                cr = Math.min(h - 1, allWrapped.length - startIdx);
            } else if (tailLine) {
                const [lr, lc] = logicalCursorPos(tailLine, this.cursor.byteOffset || 0, w);
                cr = Math.min(Math.max(0, h - 1), Math.max(0, (rWrapped - tailWrapCount) + lr - startIdx));
                cc = Math.min(Math.max(0, w - 1), lc);
            }
            const flags = this.cursor.domain === 1 && this.cursor.row >= visSp ? 0 : cFlags;
            this.f = { pinot: true, rows: h, cols: w, active: 0, row: cr, col: cc, flags, cursor: [cr, cc, flags], s: [scr, scr], ySpatial: ySp, visibleSpatial: visSp, rWrapped, mouseMode: this.mouseMode };
            return this.f;
        }

        blitSpatial(scr, yDst, maxRows, wPlay) {
            const cr = Math.min(maxRows, this.grid.rows, scr[0].length / wPlay - yDst);
            const cc = Math.min(wPlay, this.grid.cols);
            for (let r = 0; r < cr; r++) {
                for (let c = 0; c < cc; c++) {
                    const si = r * this.grid.cols + c, di = (yDst + r) * wPlay + c;
                    for (let l = 0; l < LAYERS; l++) {
                        scr[l][di] = this.grid.data[si*6+l];
                    }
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

        seekSubbeat(beat, sub, fraction) {
            const s = sub & 63;
            const block = this.byBlock.get(Math.floor(beat / BLOCK_BEATS));
            const rec = block?.map.get(beat % BLOCK_BEATS);
            this.seekBeat(beat);
            if (rec) this.reversePictures(rec,s,fraction);
        }
        reversePictures(rec,s,fraction,geometry) {
            let undo = 0;
            if (fraction != null) {
                let count = 0;
                for (const op of rec.ops) if (op.pictures)
                    for (const pic of op.pictures) if ((pic.subtick & 63) === s) count++;
                if (count > 1) undo = count - Math.floor(count * fraction + .5);
            }
            let boundary, changed = false, withdrawn = 0;
            outer: for (let i = rec.ops.length - 1; i >= 0; i--) {
                const op = rec.ops[i];
                if (op.op === 0x10) boundary = op;
                if (op.op !== 0x13) continue;
                for (let j = op.pictures.length - 1; j >= 0; j--) {
                    const picture = op.pictures[j];
                    const prevTick = j > 0 ? (op.pictures[j - 1].subtick & 63) : 0;
                    const ptick = picture.subtick & 63, isRun = (picture.subtick & 0x80) !== 0;
                    if (ptick < s || (!isRun && ptick === s && !undo)) break outer;
                    if (isRun && ptick === s && !undo) break outer;
                    if (boundary) {
                        const before = rec.ops.slice(0, i).reverse().find(r => r.op === 0x10);
                        const old = before || geometry || decodeUndoEntries(this.arch.undoRaw, boundary.prevUndo)[0];
                        this.spH = old.newH ?? old.oldH;
                        this.spFl = old.flags ?? old.oldFl;
                        this.grid = newGrid(this.spH, old.newW ?? old.oldW);
                        if (this.spH === 1 && !(this.spFl & 1)) withdrawn++;
                        boundary = null;
                    }
                    if (isRun) {
                        const st = { undo };
                        const res = applySpatialXor.peelRun(this.grid, picture.payload, prevTick, ptick, s, st);
                        undo = st.undo;
                        if (res.changed) changed = true;
                        if (res.stopped) break outer;
                    } else {
                        if (ptick === s) undo--;
                        applySpatialXor(this.grid, picture.payload);
                        changed = true;
                    }
                }
            }
            if (withdrawn) {
                this.logicalHead = Math.max(0, this.logicalHead - withdrawn);
                this.tailBytes = enc.encode(this.getLine(this.logicalHead - 1)?.text || "").length;
            }
            if (changed) { this.wholeBeat = null; this.compose(); this.all = true; }
        }

        show(seconds) {
            const tick = Math.max(0, Math.floor(seconds * 1024));
            const beat = Math.floor(tick / 64);
            if (this.playRate >= 8) this.seekBeat(beat);
            else this.seekSubbeat(beat, tick % 64, seconds * 1024 - tick);
        }
        width() { return this.spH ? this.grid.cols : this.wPlay; }
    }
    return PinotRecording;
};
if (typeof module !== 'undefined') module.exports = thPinotRecording;
