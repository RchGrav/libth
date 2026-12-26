// Walk active records for continuous playback. Jumps use a full frame and direct diff.
(function(root) {
    'use strict';
    const {BLOCK_BEATS, BEAT_NS, ASCII, dec, enc, applySpatialXor, decodeBeatOp, rotateRows, readVar, decodeLineCompact, bmPrev, bmNext} = root.thPinotCodec || require('./pinot_codec.js');
    // Search the sparse block directory once per jump across a silent gap.
    function active(p, at, back) {
        const blocks = p.arch.blocks, idx = Math.floor(at / BLOCK_BEATS);
        const current = p.byBlock.get(idx);
        const bit = current ? (back ? bmPrev : bmNext)(current.activeBm, at % BLOCK_BEATS) : -1;
        if (bit >= 0) return idx * BLOCK_BEATS + bit;
        let lo = 0, hi = blocks.length;
        while (lo < hi) {
            const m = (lo + hi) >>> 1;
            if (blocks[m].index < idx + Number(!back)) lo = m + 1;
            else hi = m;
        }
        const b = blocks[back ? lo - 1 : lo];
        if (!b) return null;
        return b.index * BLOCK_BEATS + (back ? bmPrev(b.activeBm, BLOCK_BEATS - 1) : bmNext(b.activeBm, 0));
    }
    // Applying the current XOR again restores the full picture. A
    // destination XOR then works in either direction, even when empty.
    function change(grid, bytes, reverse) {
        if (bytes?.[0] !== 0xf4) return applySpatialXor(grid,bytes);
        const [op,n] = decodeBeatOp(bytes,0);
        if (n!==bytes.length || op.top>=op.bot || op.bot>=grid.rows || !op.k) throw new Error('invalid rotation');
        if (!reverse) rotateRows(grid,op.top,op.bot,op.k);
        applySpatialXor(grid,op.payload);
        if (reverse) rotateRows(grid,op.top,op.bot,-op.k);
    }
    function direct(p, rec) {
        if (!p.spH || !p.baseGrid) return;
        p.grid = { rows: p.baseGrid.rows, cols: p.baseGrid.cols, data: p.baseGrid.data.slice() };
        const next = rec.differential?.diffKf;
        if (next?.length) change(p.grid, next, false);
    }
    function step(p, target) {
        let at = p.wholeBeat;
        if (at == null || (!p.playRate && target !== at) || p.playRate >= 128) return false;
        if (p._beatEnd?.beat === at && p._beatEnd.unwound > 0) {
            p.spH = p._beatEnd.spH; p.spFl = p._beatEnd.spFl; p.termRows = p._beatEnd.termRows;
            p.grid = { rows: p._beatEnd.spH, cols: p._beatEnd.cols, data: p._beatEnd.data.slice() };
            p.logicalHead = p._beatEnd.logicalHead; p.tailBytes = p._beatEnd.tailBytes;
            p._beatEnd.unwound = 0;
        }
        const back = target < at;
        let changed = false;
        while (at !== target) {
            const b = active(p, back ? at : at + 1, back);
            if (b == null || (back ? b <= target : b > target)) break;
            const r = p.byBlock.get(Math.floor(b / BLOCK_BEATS))?.map.get(b % BLOCK_BEATS);
            at = back ? b - 1 : b;
            if (!r) return false;
            if (r.kf || (r.flags & 48)) return false;
            changed = true;
            if (!back) {
                p.applyRec(r, b);
                continue;
            }
            if (!(r.flags & 128) || (r.flags & 64) || r.ops.some(o => ![5,6,8,9,17,18,19,20,244].includes(o.op))) return false;
            for (let i = r.ops.length - 1; i >= 0; i--) {
                const o = r.ops[i];
                if (o.op === 5) p.logicalHead = Math.max(0, p.logicalHead - o.count);
                if (o.op === 8) applyReflow(p, o.reflow, true);
                if (o.op === 9) switchThalt(p, o.delta);
                if (o.op === 17 || o.op === 244) applySpatialXor(p.grid, o.payload);
                if (o.op === 244) rotateRows(p.grid, o.top, o.bot, -o.k);
            }
            at = active(p, at, true);
            if (at == null) return false;
            const prev=p.byBlock.get(Math.floor(at / BLOCK_BEATS))?.map.get(at % BLOCK_BEATS);
            if (!prev) return false;
            p.cursor=prev.cursor; p.mouseMode=prev.kf?.mm ?? prev.mouseMode ?? 0;
            const meta=prev.kf || prev.differential;
            p.logicalHead=meta.lh; p.tailBytes=meta.tb;
        }
        p.wholeBeat = target;
        p._beatEnd = { beat: target, spH: p.spH, spFl: p.spFl, termRows: p.termRows, cols: p.grid.cols, data: p.grid.data.slice(), logicalHead: p.logicalHead, tailBytes: p.tailBytes, unwound: 0 };
        if (changed || p.paintScroll !== p.scrollUp) { p.compose(); p.all = true; }
        return true;
    }

    // Reuse the stable prefix. An appended line releases the preceding
    // tail's byte clamp. A patch invalidates rows starting at the edit.
    function wrapped(p, width) {
        let cache = p.wrapIndex;
        if (!cache || cache.width !== width) {
            cache = p.wrapIndex = {width, offsets: [0], rows: [], head: 0};
        }
        const head = p.logicalHead;
        let start = Math.min(cache.head, head, p.changedLine ?? Infinity);
        if (cache.head !== head || cache.bytes !== p.tailBytes) start = Math.max(0, start - 1);
        cache.rows.length = cache.offsets[start];
        for (let id = start; id < head; id++) {
            const line = p.getLine(id);
            if (line && !line.truncated) {
                const clamp = id === head - 1 ? p.tailBytes : undefined;
                for (const r of p.wrapCached(id, line, width, clamp)) cache.rows.push(r);
            }
            cache.offsets[id + 1] = cache.rows.length;
        }
        cache.head = head;
        cache.bytes = p.tailBytes;
        p.changedLine = undefined;
        let tail = head - 1;
        while (tail >= 0 && cache.offsets[tail] === cache.rows.length) tail--;
        return {allWrapped: cache.rows, tailLine: tail >= 0 ? p.getLine(tail) : null,
            tailWrapCount: tail < 0 ? 0 : cache.rows.length - cache.offsets[tail]};
    }
    function parseSpinner(raw) {
        if (!raw || raw.charCodeAt(0) !== 0x1f) return null;
        const body = raw.slice(1);
        const c1 = body.indexOf(':');
        if (c1 < 1) return null;
        const c2 = body.indexOf(':', c1 + 1);
        if (c2 <= c1 + 1) return null;
        const phaseS = body.slice(0, c1);
        const dtS = body.slice(c1 + 1, c2);
        const frames = body.slice(c2 + 1).split('\x1f');
        if (!/^\d+$/.test(phaseS) || frames.length < 2 || frames.length > 128 ||
            frames.some(f => !f) || frames.every(f => f === frames[0])) return null;
        let dtUs;
        if (dtS.includes(',')) {
            const parts = dtS.split(',');
            if (parts.length !== frames.length || parts.some(s => !/^\d+$/.test(s))) return null;
            dtUs = parts.map(BigInt);
        } else {
            if (!/^\d+$/.test(dtS)) return null;
            const d = BigInt(dtS);
            dtUs = frames.map(() => d);
        }
        if (dtUs.some(d => d <= 0n)) return null;
        const cumUs = [];
        let totalUs = 0n;
        for (const d of dtUs) { totalUs += d; cumUs.push(totalUs); }
        const phaseUs = BigInt(phaseS);
        if (totalUs <= 0n || phaseUs < 0n || phaseUs >= totalUs) return null;
        return { phaseUs, totalUs, cumUs, frames };
    }
    function evalSpinner(sp, tNsBig) {
        const totalNs = sp.totalUs * 1000n;
        const phaseNs = sp.phaseUs * 1000n;
        const tNs = tNsBig >= 0n ? tNsBig : 0n;
        const posUs = (((tNs % totalNs) + phaseNs) % totalNs) / 1000n;
        let lo = 0, hi = sp.cumUs.length;
        while (lo < hi) {
            const m = (lo + hi) >>> 1;
            if (sp.cumUs[m] <= posUs) lo = m + 1;
            else hi = m;
        }
        return sp.frames[Math.min(lo, sp.frames.length - 1)];
    }
    function syncGlyphs(p, wire) {
        if (wire) p.wireGlyphs = wire;
        p.glyphs = p.wireGlyphs.slice();
        p.spinners = new Map();
        for (let i = 96; i < p.wireGlyphs.length; i++) {
            const sp = parseSpinner(p.wireGlyphs[i]);
            if (sp) { p.spinners.set(i, sp); p.glyphs[i] = evalSpinner(sp, 0n); }
        }
        p.glyphIdx = new Map(p.glyphs.map((g, i) => [g, i]));
    }

    // Capture inverse metadata on arrival. Immutable lines and old grids at
    // geometry changes can be retained by reference. Ordinary steps use XOR.
    function remember(p,r,at,kind) {
        const log=p.received ??= [];
        const wg=p.wireGlyphs || p.glyphs;
        const last=log[log.length-1];
        if (last && at<last.at) log.length=0;
        const lines=new Map();
        function save(id) { if (!lines.has(id)) lines.set(id,p.getLine(id)); }
        let replace = !!r.kf || !(r.flags & 128);
        for (const o of r.ops) {
            if (o.op===2 && p.logicalHead) save(p.logicalHead-1);
            if (o.op===3 || o.op===7) save(o.lineId);
            if (o.op===4) for(let i=o.newCount;i<o.oldCount;i++) save(i);
            if (o.op===16) replace=true;
        }
        const entry={r,at,lines,replace:replace?cloneGrid(p.grid):null,oldBase:r.kf?(p.baseGrid?cloneGrid(p.baseGrid):null):undefined,oldH:p.spH,oldW:p.grid.cols,
            oldFl:p.spFl,oldTermRows:p.termRows||p.arch.rows,cursor:p.cursor,mouse:p.mouseMode,head:p.logicalHead,tail:p.tailBytes,
            dict:r.glyphs || r.kf || kind===2 ? wg.slice() : null,
            adds:r.glyphAdds.map(([id])=>[id,wg[id]]),len:wg.length};
        if (kind===2 && last && at===last.at) {
            if (last.replace) entry.replace=last.replace;
            else {
                const prev=cloneGrid(p.grid);
                for (let i=last.r.ops.length-1;i>=0;i--) { const o=last.r.ops[i]; if (o.op===17||o.op===244) applySpatialXor(prev,o.payload); if (o.op===244) rotateRows(prev,o.top,o.bot,-o.k); }
                entry.replace=prev;
            }
            Object.assign(entry,{oldH:last.oldH,oldW:last.oldW,oldFl:last.oldFl,oldTermRows:last.oldTermRows,cursor:last.cursor,mouse:last.mouse,head:last.head,tail:last.tail});
            if (last.oldBase!==undefined) entry.oldBase=last.oldBase;
            if (last.lines.size) entry.lines=last.lines;
            if (last.dict) entry.dict=last.dict;
            log[log.length-1]=entry;
        } else log.push(entry);
        p._livePtr?.pushBeat(at,r);
    }
    function cloneGrid(g) { return {rows:g.rows,cols:g.cols,data:g.data.slice()}; }
    function reverseLive(v,e) {
        if (e.replace) v.grid=cloneGrid(e.replace);
        if (e.oldBase!==undefined) v.baseGrid=e.oldBase?cloneGrid(e.oldBase):null;
        for (let i=e.r.ops.length-1;i>=0;i--) {
            const o=e.r.ops[i];
            if (o.op===1) {
                for (let k=0;k<o.lines.length;k++) {
                    if (v.logicalHead>0) { v.logicalHead--; v.lineOv.delete(v.logicalHead); }
                }
            }
            if (o.op===8) applyReflow(v,o.reflow,true);
            if (o.op===9) switchThalt(v,o.delta);
            if (!e.replace && (o.op===17 || o.op===244)) applySpatialXor(v.grid,o.payload);
            if (!e.replace && o.op===244) rotateRows(v.grid,o.top,o.bot,-o.k);
        }
        if (e.dict) syncGlyphs(v,e.dict.slice());
        else if (e.adds.length) {
            const wg=v.wireGlyphs;
            for(const [id,g] of e.adds) wg[id]=g;
            wg.length=e.len;
            syncGlyphs(v);
        }
        for (const [id,line] of e.lines) if (line) v.lineOv.set(id,line);
        v.spH=e.oldH; v.spFl=e.oldFl; v.termRows=e.oldTermRows||v.arch.rows; v.cursor=e.cursor; v.mouseMode=e.mouse;
        v.logicalHead=e.head; v.tailBytes=e.tail;
    }
    function rewind(p,tick) {
        const log=p.received, beat=Math.floor(tick/16);
        if (!log?.length || beat<log[0].at || beat>p.liveBeat) return false;
        let lo=0,hi=log.length;
        while (lo<hi) {
            const mid=(lo+hi)>>>1;
            if(log[mid].at<=beat) lo=mid+1; else hi=mid;
        }
        const target=lo-1, prevScroll=p.preview?.scrollUp||0;
        let v=p.preview;
        if (!v || v.receivedLog!==log || v.partial) {
            v=p.constructor.createLive(p.hPlay,p.wPlay);
            v.arch.logical=p.arch.logical;
            v.arch.alts=p.arch.alts;
            v.activeThalt=p.activeThalt||0;
            v.altOverlays=new Map();
            for (const [k,m] of (p.altOverlays||[])) v.altOverlays.set(k,new Map(m));
            v.thaltHeads=new Map(p.thaltHeads||[]);
            v.thaltMinLoaded=new Map(p.thaltMinLoaded||[]);
            v.minLoadedLine=p.minLoadedLine||0;
            v.receivedLog=log; v.index=log.length-1;
            v.grid=cloneGrid(p.grid);
            v.baseGrid=p.baseGrid?cloneGrid(p.baseGrid):null;
            v.lineOv=new Map(p.lineOv);
            syncGlyphs(v,(p.wireGlyphs || p.glyphs).slice());
            v.pointerAt=p.pointerAt;
            for(const k of ['spH','spFl','termRows','cursor','mouseMode','tailBytes','logicalHead']) v[k]=p[k]; v.scrollUp=prevScroll;
        }
        const back=v.index>target;
        while (v.index>target) reverseLive(v,log[v.index--]);
        while (v.index<target) { const e=log[++v.index]; v.applyRec(e.r,e.at); }
        if (back) v.wrapIndex=null;
        v.liveBeat=beat; v.endNs=p.endNs;
        v.compose();
        const sub = tick & 15;
        if (log[target].at === beat && sub && log[target].r.ops.some(o => o.pictures)) {
            const rec = log[target].r;
            const probeGrid = { rows: v.spH, cols: v.grid.cols };
            let total = 0;
            for (const op of rec.ops) {
                if (op.op === 0x10) { probeGrid.rows = op.newH; probeGrid.cols = op.newW; }
                else if (op.op === 0x13) for (const pic of op.pictures) total += pic.isRun ? applySpatialXor.countRun(probeGrid, pic.payload) : 1;
            }
            const k = Math.min(total, Math.floor(((sub / 16) * (total + 1))));
            const unwindSteps = total - k;
            if (unwindSteps > 0) v.reversePictures(rec, unwindSteps, log[target]);
            v.partial = true;
        }
        p.detached=true; p.preview=v;
        return true;
    }
    const ptrMod = root.thPinotPointer || (typeof require !== 'undefined' ? require('./pinot_pointer.js') : null);
    function pointerTimeline(blocks) {
        return ptrMod.pointerTimeline(blocks);
    }
    function decodeReflow(b, off) {
        const [startLine, n1] = readVar(b, off);
        const [oldLines, n2] = readVar(b, n1);
        const [newLines, n3] = readVar(b, n2);
        const flags = b[n3];
        const [slen, n4] = readVar(b, n3 + 1), end = n4 + Number(slen);
        if ((flags & ~3) !== 0 || end > b.length) throw new Error('invalid reflow');
        return [{ startLine: Number(startLine), oldLines: Number(oldLines), newLines: Number(newLines),
            oldTailHard: (flags & 1) !== 0, newTailHard: (flags & 2) !== 0, stream: b.subarray(n4, end) }, end];
    }
    function sameKey(a, b) {
        return a.fg === b.fg && a.bg === b.bg && a.attrs === b.attrs && a.ul === b.ul && a.linkId === b.linkId;
    }
    function pushFlatSpan(out, start, end, sp) {
        if (start >= end || (!sp.fg && !sp.bg && !sp.attrs && !sp.ul && !sp.linkId)) return;
        const last = out[out.length - 1];
        if (last && last.end === start && sameKey(last, sp)) { last.end = end; return; }
        out.push({ start, end, fg: sp.fg || 0, bg: sp.bg || 0, attrs: sp.attrs || 0, ul: sp.ul || 0, linkId: sp.linkId || 0 });
    }
    function readSpliceHalf(s, off, hasSpans, decodeSpan) {
        const [bl, n1] = readVar(s, off);
        const endB = n1 + Number(bl), bytes = s.subarray(n1, endB);
        let cur = endB, spans = [];
        if (hasSpans) {
            const [sc, n2] = readVar(s, cur); cur = n2;
            let pe = 0;
            for (let k = 0; k < Number(sc); k++) {
                const [sp, n3] = decodeSpan(pe, s, cur);
                cur = n3; pe = sp.offset + sp.byteLen; spans.push(sp);
            }
        }
        return [bytes, spans, cur];
    }
    function readEllipsis(s, off, code) {
        if (code === 7) { const [len, n] = readVar(s, off); return [s.subarray(n, n + Number(len)), n + Number(len)]; }
        const map = ['', '...', '\u2026', '...)', '\u2026)'];
        return [enc.encode(map[code] || ''), off];
    }
    function canonicalText(line) {
        if (!line?.canonicalTail) return line?.text || '';
        const raw = enc.encode(line.text || '');
        return dec.decode(raw.subarray(0, line.cutLen || 0)) + line.canonicalTail;
    }
    function switchThalt(p, delta) {
        if (!delta) return;
        const prev = p.activeThalt || 0, next = prev ^ delta;
        (p.altOverlays ??= new Map()).set(prev, p.lineOv);
        (p.thaltHeads ??= new Map()).set(prev, [p.logicalHead, p.tailBytes]);
        (p.thaltMinLoaded ??= new Map()).set(prev, p.minLoadedLine || 0);
        p.activeThalt = next;
        p.lineOv = p.altOverlays.get(next) || new Map();
        p.altOverlays.delete(next);
        p.minLoadedLine = p.thaltMinLoaded.get(next) || 0;
        const saved = p.thaltHeads.get(next);
        if (saved) { [p.logicalHead, p.tailBytes] = saved; }
        else {
            const base = p.baseArena ? p.baseArena(next) : (next === 0 ? p.arch.logical : p.arch.alts?.[next - 1]);
            p.logicalHead = base ? base.lines.length : 0;
            p.tailBytes = base && base.lines.length ? enc.encode(base.lines[base.lines.length - 1].text || '').length : 0;
        }
        p.wrapIndex = null;
    }
    function splitTailSpans(spans, take) {
        const head = [], rest = [];
        for (const sp of spans || []) {
            const s = sp.offset, e = sp.offset + sp.byteLen;
            if (s < take) head.push({ ...sp, byteLen: Math.min(e, take) - s });
            if (e > take) { const rs = Math.max(s, take); rest.push({ ...sp, offset: rs - take, byteLen: e - rs }); }
        }
        return [head, rest];
    }
    function applyReflow(p, rop, rev, vHead) {
        const decodeSpan = (root.thPinotCodec || require('./pinot_codec.js')).decodeSpan;
        const start = rop.startLine, oldC = rev ? rop.newLines : rop.oldLines, newC = rev ? rop.oldLines : rop.newLines;
        const oldLines = [], inBounds = [], flatParts = [], inSpans = [];
        for (let i = 0; i < oldC; i++) {
            if (i) flatParts.push(10);
            const line = p.getLine(start + i), base = flatParts.length, raw = enc.encode(line?.text || '');
            oldLines.push(line); inBounds.push([base, base + raw.length]);
            for (let k = 0; k < raw.length; k++) flatParts.push(raw[k]);
            for (const sp of line?.spans || []) {
                if (sp.byteLen > 0 && sp.offset < raw.length) {
                    pushFlatSpan(inSpans, base + sp.offset, base + Math.min(raw.length, sp.offset + sp.byteLen), sp);
                }
            }
        }
        const inBytes = Uint8Array.from(flatParts), outBytes = [], outSpans = [], outTails = new Map(), droppedTails = new Set(), s = rop.stream;
        let inPos = 0, spCur = 0, off = 0, inLi = 0, outLi = 0, outLineStart = 0;
        const syncIn = () => { while (inLi + 1 < inBounds.length && inPos > inBounds[inLi][1]) inLi++; };
        const pushOut = b => { for (let k = 0; k < b.length; k++) { outBytes.push(b[k]); if (b[k] === 10) { outLi++; outLineStart = outBytes.length; } } };
        while (off < s.length) {
            syncIn();
            const rawOp = s[off++];
            const op = (rev && rawOp < 0x80) ? (rawOp ^ 0x40) : (rev && rawOp >= 0xc0 && rawOp < 0xe0) ? (rawOp ^ 0x10) : rawOp;
            if (op < 0x40) {
                const indent = op & 0x1f;
                if (op < 0x20) outBytes.push(32);
                inPos += 1 + indent;
            } else if (op < 0x80) {
                const indent = op & 0x1f;
                if (op < 0x60) inPos += 1;
                outBytes.push(10); outLi++; outLineStart = outBytes.length;
                for (let k = 0; k < indent; k++) outBytes.push(32);
            } else if ((op >= 0x80 && op < 0xc0) || op === 0xf1) {
                const n = op === 0xf1 ? (s[off++] | (s[off++] << 8)) : ((op & 0x3f) + 1);
                const inEnd = inPos + n, outStart = outBytes.length;
                while (spCur < inSpans.length && inSpans[spCur].end <= inPos) spCur++;
                for (let k = spCur; k < inSpans.length && inSpans[k].start < inEnd; k++) {
                    const a = Math.max(inSpans[k].start, inPos), b = Math.min(inSpans[k].end, inEnd);
                    if (b > a) pushFlatSpan(outSpans, outStart + (a - inPos), outStart + (b - inPos), inSpans[k]);
                    if (inSpans[k].end <= inEnd) spCur = k + 1;
                }
                for (let k = inPos; k < inEnd; k++) {
                    const b = inBytes[k];
                    if (b === 10) { outLi++; outLineStart = outStart + (k - inPos) + 1; }
                    else if (k + 1 === inEnd || inBytes[k + 1] === 10) {
                        while (inLi + 1 < inBounds.length && k > inBounds[inLi][1]) inLi++;
                        const sl = oldLines[inLi];
                        if (sl?.canonicalTail && k + 1 >= inBounds[inLi][1] && !outTails.has(outLi) && !droppedTails.has(outLi)) {
                            outTails.set(outLi, { cutLen: sl.cutLen || 0, tail: sl.canonicalTail, spans: sl.canonicalTailSpans || [] });
                        }
                    }
                    outBytes.push(b);
                }
                inPos = inEnd;
            } else if (op >= 0xc0 && op < 0xd0) {
                for (let k = (op & 0x0f) + 1; k > 0; k--) outBytes.push(32);
            } else if (op >= 0xd0 && op < 0xe0) {
                inPos += (op & 0x0f) + 1;
            } else if (op === 0xf4) {
                const hdr = s[off++], [cntB, n1] = readVar(s, off); off = n1;
                const count = Number(cntB), chLen = ((hdr >> 2) & 3) + 1, ch = s.subarray(off, off + chLen); off += chLen;
                let sp = null;
                if (hdr & 2) { const [dSp, n2] = decodeSpan(0, s, off); off = n2; sp = dSp; }
                const isDel = (((hdr & 1) !== 0) !== Boolean(rev));
                if (isDel) inPos += count * chLen;
                else {
                    const outStart = outBytes.length;
                    for (let c = 0; c < count; c++) for (let k = 0; k < chLen; k++) outBytes.push(ch[k]);
                    if (sp) pushFlatSpan(outSpans, outStart, outBytes.length, sp);
                }
            } else if (op === 0xf2) {
                const hdr = s[off++];
                const [daB, n1] = readVar(s, off), [dbB, n2] = readVar(s, n1);
                const da = Number(daB), db = Number(dbB), xlen = Math.max(da, db);
                const xbytes = s.subarray(n2, n2 + xlen); off = n2 + xlen;
                const oSp = [], nSp = [];
                if (hdr & 1) { const [sc, a1] = readVar(s, off); off = a1; let pe = 0; for (let k = 0; k < Number(sc); k++) { const [sp, a2] = decodeSpan(pe, s, off); off = a2; pe = sp.offset + sp.byteLen; oSp.push(sp); } }
                if (hdr & 2) { const [sc, a1] = readVar(s, off); off = a1; let pe = 0; for (let k = 0; k < Number(sc); k++) { const [sp, a2] = decodeSpan(pe, s, off); off = a2; pe = sp.offset + sp.byteLen; nSp.push(sp); } }
                const want = rev ? db : da, put = rev ? da : db, putSp = rev ? oSp : nSp, outStart = outBytes.length;
                for (let k = 0; k < put; k++) { const b = (k < want ? inBytes[inPos + k] : 0) ^ xbytes[k]; outBytes.push(b); if (b === 10) { outLi++; outLineStart = outBytes.length; } }
                for (const sp of putSp) pushFlatSpan(outSpans, outStart + sp.offset, outStart + sp.offset + sp.byteLen, sp);
                inPos += want;
            } else if (op === 0xf3) {
                const hdr = s[off++];
                const [oldM, o1] = readEllipsis(s, off, (hdr >> 1) & 7);
                const [newM, o2] = readEllipsis(s, o1, (hdr >> 4) & 7);
                const [dLenB, o3] = readVar(s, o2); off = o3;
                const dLen = Number(dLenB), doReveal = Boolean(hdr & 1) !== Boolean(rev), cutPos = outBytes.length - outLineStart;
                const [inM, outM] = rev ? [newM, oldM] : [oldM, newM];
                const curTail = outTails.get(outLi) || { cutLen: cutPos, tail: oldLines[inLi]?.canonicalTail || '', spans: oldLines[inLi]?.canonicalTailSpans || [] };
                outTails.delete(outLi);
                if (!doReveal) {
                    const hidden = dec.decode(inBytes.subarray(inPos, inPos + dLen));
                    const hSp = [];
                    let sc = spCur;
                    while (sc < inSpans.length && inSpans[sc].end <= inPos) sc++;
                    for (let k = sc; k < inSpans.length && inSpans[k].start < inPos + dLen; k++) {
                        const a = Math.max(inSpans[k].start, inPos) - inPos, b = Math.min(inSpans[k].end, inPos + dLen) - inPos;
                        if (b > a) hSp.push({ ...inSpans[k], offset: a, byteLen: b - a });
                    }
                    const mergedSp = hSp.concat((curTail.spans || []).map(sp => ({ ...sp, offset: sp.offset + dLen })));
                    outTails.set(outLi, { cutLen: cutPos, tail: hidden + curTail.tail, spans: mergedSp });
                    inPos += dLen + inM.length; pushOut(outM);
                } else {
                    const tailBytes = enc.encode(curTail.tail), outStart = outBytes.length;
                    for (let k = 0; k < dLen; k++) outBytes.push(tailBytes[k]);
                    const [revSp, remSp] = splitTailSpans(curTail.spans, dLen);
                    for (const sp of revSp) pushFlatSpan(outSpans, outStart + sp.offset, outStart + sp.offset + sp.byteLen, sp);
                    if (dLen < tailBytes.length) outTails.set(outLi, { cutLen: cutPos + dLen, tail: dec.decode(tailBytes.subarray(dLen)), spans: remSp });
                    inPos += inM.length; pushOut(outM);
                }
            } else if (op === 0xf5) {
                const hdr = s[off++];
                const [oldM, o1] = readEllipsis(s, off, (hdr >> 1) & 7);
                const [newM, o2] = readEllipsis(s, o1, (hdr >> 4) & 7);
                const [eLenB, o3] = readVar(s, o2); off = o3;
                const eLen = Number(eLenB), extB = s.subarray(off, off + eLen); off += eLen;
                const extSp = [];
                if (hdr & 0x80) { const [sc, a1] = readVar(s, off); off = a1; let pe = 0; for (let k = 0; k < Number(sc); k++) { const [sp, a2] = decodeSpan(pe, s, off); off = a2; pe = sp.offset + sp.byteLen; extSp.push(sp); } }
                const cutPos = outBytes.length - outLineStart;
                if (!rev) {
                    const outStart = outBytes.length;
                    for (let k = 0; k < extB.length; k++) outBytes.push(extB[k]);
                    for (const sp of extSp) pushFlatSpan(outSpans, outStart + sp.offset, outStart + sp.offset + sp.byteLen, sp);
                    inPos += oldM.length; pushOut(newM);
                } else {
                    const inTail = oldLines[inLi]?.canonicalTail || '', inTailSp = oldLines[inLi]?.canonicalTailSpans || [];
                    const extText = dec.decode(extB);
                    const extPlusInTail = extText + inTail;
                    const extPlusInSp = extSp.concat(inTailSp.map(sp => ({ ...sp, offset: sp.offset + eLen })));
                    const prev = outTails.get(outLi);
                    if (prev) {
                        const revBytes = enc.encode(prev.tail), inTailBytes = enc.encode(inTail);
                        const revLen = Math.max(0, revBytes.length - inTailBytes.length);
                        const revPrefix = dec.decode(revBytes.subarray(0, revLen));
                        const [headSp] = splitTailSpans(prev.spans, revLen);
                        const fullSp = headSp.concat(extPlusInSp.map(sp => ({ ...sp, offset: sp.offset + revLen })));
                        outTails.set(outLi, { cutLen: prev.cutLen, tail: revPrefix + extPlusInTail, spans: fullSp });
                    } else {
                        outTails.set(outLi, { cutLen: cutPos, tail: extPlusInTail, spans: extPlusInSp });
                    }
                    inPos += eLen + newM.length; pushOut(oldM);
                }
            } else if (op === 0xf6) {
                const hdr = s[off++];
                const [clB, o1] = readVar(s, off);
                const [tlB, o2] = readVar(s, o1);
                const tlen = Number(tlB);
                const tail = dec.decode(s.subarray(o2, o2 + tlen)); off = o2 + tlen;
                const hasSp = s[off++];
                const spans = [];
                if (hasSp) { const [sc, a1] = readVar(s, off); off = a1; let pe = 0; for (let k = 0; k < Number(sc); k++) { const [sp, a2] = decodeSpan(pe, s, off); off = a2; pe = sp.offset + sp.byteLen; spans.push(sp); } }
                if ((hdr !== 0) !== Boolean(rev)) {
                    droppedTails.delete(outLi);
                    outTails.set(outLi, { cutLen: Number(clB), tail, spans });
                } else {
                    outTails.delete(outLi);
                    droppedTails.add(outLi);
                }
            } else if (op === 0xff) break;
            else throw new Error('invalid reflow stream op ' + op);
        }
        const parts = newC ? dec.decode(Uint8Array.from(outBytes)).split('\n') : [];
        const tailHard = rev ? rop.oldTailHard : rop.newTailHard;
        let si = 0, lineStart = 0;
        const replaced = parts.map((t, i) => {
            const blen = enc.encode(t).length, lineEnd = lineStart + blen, spans = [];
            while (si < outSpans.length && outSpans[si].end <= lineStart) si++;
            for (let k = si; k < outSpans.length && outSpans[k].start < lineEnd; k++) {
                const a = Math.max(outSpans[k].start, lineStart) - lineStart, b = Math.min(outSpans[k].end, lineEnd) - lineStart;
                if (b > a) {
                    const prev = spans[spans.length - 1], cur = outSpans[k];
                    if (prev && prev.offset + prev.byteLen === a && sameKey(prev, cur)) prev.byteLen += b - a;
                    else spans.push({ offset: a, byteLen: b - a, fg: cur.fg, bg: cur.bg, attrs: cur.attrs, ul: cur.ul, linkId: cur.linkId });
                }
                if (outSpans[k].end <= lineEnd) si = k + 1;
            }
            lineStart = lineEnd + 1;
            const tm = outTails.get(i);
            return { text: t, spans, hardNl: i + 1 < newC || tailHard, version: 1, truncated: false, prevUndo: 0,
                cutLen: tm?.cutLen || 0, canonicalTail: tm?.tail || '', canonicalTailSpans: tm?.spans || [] };
        });
        let nextHead = vHead !== undefined ? vHead : p.logicalHead;
        if (newC === oldC) { for (let i = 0; i < newC; i++) p.lineOv.set(start + i, replaced[i]); }
        else {
            const oldHead = nextHead, tail = [];
            for (let i = start + oldC; i < oldHead; i++) tail.push(p.getLine(i));
            for (let i = 0; i < newC; i++) p.lineOv.set(start + i, replaced[i]);
            for (let i = 0; i < tail.length; i++) if (tail[i]) p.lineOv.set(start + newC + i, tail[i]);
            nextHead = start + newC + Math.max(0, oldHead - start - oldC);
            for (let i = nextHead; i < oldHead; i++) p.lineOv.delete(i);
            if (vHead === undefined) {
                p.logicalHead = nextHead;
                p.tailBytes = nextHead ? enc.encode(p.getLine(nextHead - 1)?.text || '').length : 0;
            }
        }
        p.wrapIndex = null;
        return nextHead;
    }
    function loadSpanGlyphs(p, blocks, baseMajor, k, kb, maxBi, maxBit) {
        for (let bi = maxBi; bi < blocks.length; bi++) {
            const blk = blocks[bi], startBit = bi === maxBi ? maxBit : 0;
            const hit = bmNext(blk.kfBm, startBit);
            if (hit >= 0) {
                const nr = blk.map.get(hit);
                if (nr?.kf && nr.glyphs) {
                    const sameSpare = nr.kf.kfMajor === baseMajor && nr.kf.kfMinor > 0;
                    const nextMajor = nr.kf.kfMajor === baseMajor + 1 && nr.kf.kfMinor === 0;
                    if (sameSpare || nextMajor) {
                        syncGlyphs(p, ['', ...ASCII, ...nr.glyphs.entries]);
                        return;
                    }
                }
                break;
            }
        }
        for (let bi = k; bi <= maxBi; bi++) {
            const blk = blocks[bi], lo = bi === k ? kb + 1 : 0, hi = bi === maxBi ? maxBit : BLOCK_BEATS - 1;
            for (let j = lo; j <= hi; j++) {
                const rr = blk.map.get(j);
                if (!rr) continue;
                if (rr.glyphs) syncGlyphs(p, ['', ...ASCII, ...rr.glyphs.entries]);
                else if (rr.glyphAdds.length) {
                    const wg = p.wireGlyphs;
                    for (const [id, txt] of rr.glyphAdds) wg[id] = txt;
                    syncGlyphs(p);
                }
            }
        }
    }
    function replaySeek(p, blocks, k, kb, tPos, bit, target) {
        const full = blocks[k].map.get(kb), base = blocks[k].index * BLOCK_BEATS + kb;
        const r = blocks[tPos].map.get(bit), d = r.differential;
        p.unwindUndo(d ? d.uo : full.kf.uo);
        p.applyRec(full, base, true);
        if (!d) return;
        loadSpanGlyphs(p, blocks, d.baseKfMajor ?? 0, k, kb, tPos, bit);
        let anchor = null, startPos = [k, kb + 1];
        const fullIsSpare = (full.flags & 0x40) !== 0;
        if (!fullIsSpare) {
            for (let bi = tPos; bi >= k; bi--) {
                const blk = blocks[bi], lo = bi === k ? kb + 1 : 0, hi = bi === tPos ? bit : BLOCK_BEATS - 1;
                for (let j = hi; j >= lo; j--) {
                    const rr = blk.map.get(j);
                    if (rr && !rr.kf && !(rr.flags & 128) && (rr.differential?.baseKfMajor ?? 0) === (full.kf?.kfMajor ?? 0)) {
                        anchor = [bi, j, blk.index * BLOCK_BEATS + j, rr]; break;
                    }
                }
                if (anchor) break;
            }
        }
        if (anchor) {
            const [, , , arec] = anchor;
            if (arec.differential?.diffKf?.length && p.spH > 0) change(p.grid, arec.differential.diffKf, false);
            startPos = [anchor[0], anchor[1] + 1];
        }
        for (let bi = startPos[0]; bi <= tPos; bi++) {
            const blk = blocks[bi], lo = bi === startPos[0] ? startPos[1] : 0, hi = bi === tPos ? bit : BLOCK_BEATS - 1;
            for (let j = lo; j <= hi; j++) {
                const rr = blk.map.get(j);
                if (!rr) continue;
                for (const o of rr.ops) {
                    if (o.op === 0x11) applySpatialXor(p.grid, o.payload);
                    else if (o.op === 0xf4) { rotateRows(p.grid, o.top, o.bot, o.k); applySpatialXor(p.grid, o.payload); }
                    else if (o.op === 0x10) { p.spH = o.newH; p.spFl = o.flags; p.termRows = o.newRows || p.termRows; p.grid = { rows: o.newH, cols: o.newW, data: new Uint32Array(o.newH * o.newW * 6) }; applySpatialXor(p.grid, o.kf); }
                }
            }
        }
        p.cursor = r.cursor; p.mouseMode = r.mouseMode ?? 0;
        p.logicalHead = d.lh; p.tailBytes = d.tb; p.spH = d.spH; p.spFl = d.spFl;
    }
    function composeViewport(p, LAYERS, enc, logicalCursorPos) {
        const heldScroll = p.scrollUp === p.paintScroll;
        // Keep the requested viewport separate so seeking to pure console restores reflow.
        const w = p.width(), h = (p.spFl & 1) ? p.grid.rows : p.hPlay, cells = w * h;
        const scr = (p.spFl & 1 && p.grid.flat) || Array.from({length: LAYERS}, () => new Uint32Array(cells));
        const alt = (p.spFl & 1) !== 0, pinned = (p.spFl & 2) !== 0;
        const cFlags = p.cursor.flags !== undefined ? p.cursor.flags : 1;
        if (alt) {
            if (!p.grid.flat) { p.blitSpatial(scr, 0, 0, h, w); p.grid.flat = scr; }
            const cr = Math.min(Math.max(0, h - 1), p.cursor.row || 0);
            const cc = Math.min(Math.max(0, w - 1), p.cursor.col || 0);
            p.paintScroll = p.scrollUp; p.f = {pinot: true, rows: h, cols: w, active: 0, row: cr, col: cc, flags: cFlags, cursor: [cr, cc, cFlags], s: [scr, scr], ySpatial: 0, visibleSpatial: Math.min(h, p.spH), mouseMode: p.mouseMode, termRows: p.termRows || p.arch.rows, spH: p.spH, spFl: p.spFl, spSrcTop: 0, topRow: 0, scrollUp: p.scrollUp};
            return p.f;
        }
        const {allWrapped, tailLine, tailWrapCount} = wrapped(p, w);
        const next = !p.spH && !p.cursor.domain && !p.cursor.byteOffset &&
            !(cFlags & 32) && !!tailLine?.hardNl && p.tailBytes === enc.encode(tailLine.text).length;
        const rWrapped = allWrapped.length + Number(next);
        let startIdx, endIdx, ySp, spSrcTop, visSp;
        if (pinned) {
            const hLog = Math.max(0, h - p.spH);
            endIdx = Math.max(0, rWrapped - p.scrollUp);
            startIdx = Math.max(0, endIdx - hLog);
            spSrcTop = p.spH > h ? p.spH - h : 0;
            ySp = hLog;
            visSp = Math.min(h - ySp, p.spH - spSrcTop);
        } else {
            const total = rWrapped + p.spH;
            if (p.scrollUp > 0 && heldScroll && p._scrollTotal && p._scrollW === w && total !== p._scrollTotal) p.scrollUp = Math.max(0, total - Math.max(h, p._scrollTotal - p.scrollUp));
            p._scrollTotal = p.scrollUp > 0 ? total : 0; p._scrollW = w;
            const effScroll = Math.min(p.scrollUp, Math.max(0, total - h));
            const vEnd = total - effScroll;
            const vStart = total <= h ? 0 : Math.max(0, vEnd - h);
            startIdx = Math.min(vStart, rWrapped);
            endIdx = Math.min(vEnd, rWrapped);
            ySp = endIdx - startIdx;
            spSrcTop = Math.max(0, vStart - rWrapped);
            visSp = Math.max(0, vEnd - Math.max(vStart, rWrapped));
        }
        for (let r = startIdx; r < Math.min(endIdx, allWrapped.length); r++) {
            const wr = allWrapped[r], rowBase = (r - startIdx) * w, spans = wr.spans || [];
            let si = 0, col = 0;
            for (const c of wr.cells) {
                if (col + c.cw > w) break;
                while (si < spans.length && spans[si].offset + spans[si].byteLen <= c.byteOff) si++;
                const sp = si < spans.length && c.byteOff >= spans[si].offset && c.byteOff < spans[si].offset + spans[si].byteLen ? spans[si] : null;
                const fg = sp ? sp.fg : 0, bg = sp ? sp.bg : 0, attrs = sp ? sp.attrs : 0, ul = sp ? sp.ul : 0, link = sp ? sp.linkId : 0;
                const gid = (c.ch === ' ' && bg === 0 && attrs === 0 && link === 0) ? 0 : p.internGlyph(c.ch);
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
        if (visSp > 0 && ySp < h) p.blitSpatial(scr, spSrcTop, ySp, visSp, w);
        p._wrapped = allWrapped;
        p._topRow = startIdx;
        let cr = 0, cc = 0, flags = cFlags;
        if (p.cursor.domain === 1) {
            const relRow = (p.cursor.row || 0) - spSrcTop;
            cr = Math.min(Math.max(0, h - 1), ySp + Math.max(0, relRow));
            cc = Math.min(Math.max(0, w - 1), p.cursor.col || 0);
            if (relRow < 0 || relRow >= visSp) flags = 0;
        } else if (next) {
            cr = Math.min(h - 1, allWrapped.length - startIdx);
        } else if (tailLine) {
            const [lr, lc] = logicalCursorPos(tailLine, p.cursor.byteOffset || 0, w);
            cr = Math.min(Math.max(0, h - 1), Math.max(0, (rWrapped - tailWrapCount) + lr - startIdx));
            cc = Math.min(Math.max(0, w - 1), lc);
        }
        p.paintScroll = p.scrollUp; p.f = {pinot: true, rows: h, cols: w, active: 0, row: cr, col: cc, flags, cursor: [cr, cc, flags], s: [scr, scr], ySpatial: ySp, visibleSpatial: visSp, rWrapped, mouseMode: p.mouseMode, termRows: p.termRows || p.arch.rows, spH: p.spH, spFl: p.spFl, spSrcTop: spSrcTop, topRow: startIdx, scrollUp: p.scrollUp};
        return p.f;
    }
    root.thPinotStep = {step, direct, wrapped, syncGlyphs, evalSpinner, pointerTimeline, remember, rewind, decodeReflow, applyReflow, switchThalt, canonicalText, replaySeek, composeViewport};
    if (typeof module !== 'undefined') module.exports = root.thPinotStep;
})(typeof globalThis !== 'undefined' ? globalThis : window);
