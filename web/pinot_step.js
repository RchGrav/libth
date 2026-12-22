// Walk active records for continuous playback. Jumps use a full frame and direct diff.
(function(root) {
    'use strict';
    const {BLOCK_BEATS, ASCII, dec, enc, applySpatialXor, decodeBeatOp, rotateRows, readVar, decodeLineCompact, bmPrev, bmNext} = root.thPinotCodec || require('./pinot_codec.js');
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
        const next = rec.differential?.diffKf;
        if (p.appliedDiff === next) return;
        change(p.grid, p.appliedDiff, true);
        change(p.grid, next, false);
        p.appliedDiff = next;
    }
    function step(p, target) {
        let at = p.wholeBeat;
        if (at == null || (!p.playRate && target !== at) || p.playRate >= 128) return false;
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
                if (r.differential && !(r.flags & 128)) return false;
                p.applyRec(r, b);
                continue;
            }
            if (r.glyphs || r.glyphAdds.length || !(r.flags & 128) || r.ops.some(o => ![5,6,8,17,18,19,20,244].includes(o.op))) return false;
            for (let i = r.ops.length - 1; i >= 0; i--) {
                const o = r.ops[i];
                if (o.op === 8) applyReflow(p, o.reflow, true);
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
    function remap(grid,old,index) {
        grid.flat=null;
        for(let i=0;i<grid.data.length;i+=6) {
            const id=grid.data[i];
            if(id<96) continue;
            const mapped=index.get(old[id]);
            if(mapped===undefined) throw new Error('missing remapped glyph');
            grid.data[i]=mapped;
        }
    }

    // Capture inverse metadata on arrival. Immutable lines and old grids at
    // geometry changes can be retained by reference. Ordinary steps use XOR.
    function remember(p,r,at,kind) {
        const log=p.received ??= [];
        const last=log[log.length-1];
        if (last && at<last.at) log.length=0;
        const lines=new Map();
        function save(id) { if (!lines.has(id)) lines.set(id,p.getLine(id)); }
        let replace=!!r.kf;
        for (const o of r.ops) {
            if (o.op===2 && p.logicalHead) save(p.logicalHead-1);
            if (o.op===3 || o.op===7) save(o.lineId);
            if (o.op===4) for(let i=o.newCount;i<o.oldCount;i++) save(i);
            if (o.op===16) replace=true;
        }
        log.push({r,at,lines,replace:replace?p.grid:null,oldH:p.spH,oldW:p.grid.cols,
            oldFl:p.spFl,cursor:p.cursor,mouse:p.mouseMode,head:p.logicalHead,tail:p.tailBytes,
            dict:r.glyphs || kind===2 ? p.glyphs.slice() : null,
            adds:r.glyphAdds.map(([id])=>[id,p.glyphs[id]]),len:p.glyphs.length});
    }
    function cloneGrid(g) { return {rows:g.rows,cols:g.cols,data:g.data.slice()}; }
    function reverseLive(v,e) {
        if (e.replace) v.grid=cloneGrid(e.replace);
        for (let i=e.r.ops.length-1;i>=0;i--) {
            const o=e.r.ops[i];
            if (o.op===8) applyReflow(v,o.reflow,true);
            if (!e.replace && (o.op===17 || o.op===244)) applySpatialXor(v.grid,o.payload);
            if (!e.replace && o.op===244) rotateRows(v.grid,o.top,o.bot,-o.k);
        }
        if (e.dict) {
            const old=v.glyphs;
            v.glyphs=e.dict.slice();
            v.glyphIdx=new Map(v.glyphs.map((g,i)=>[g,i]));
            if (!e.replace && e.r.flags&128) remap(v.grid,old,v.glyphIdx);
        } else if (e.adds.length) {
            for(const [id,g] of e.adds) v.glyphs[id]=g;
            v.glyphs.length=e.len;
            v.glyphIdx=new Map(v.glyphs.map((g,i)=>[g,i]));
        }
        for (const [id,line] of e.lines) if (line) v.lineOv.set(id,line);
        v.spH=e.oldH; v.spFl=e.oldFl; v.cursor=e.cursor; v.mouseMode=e.mouse;
        v.logicalHead=e.head; v.tailBytes=e.tail;
    }
    function rewind(p,tick) {
        const log=p.received, beat=Math.floor(tick/64);
        if (!log?.length || beat<log[0].at || beat>p.liveBeat) return false;
        let lo=0,hi=log.length;
        while (lo<hi) {
            const mid=(lo+hi)>>>1;
            if(log[mid].at<=beat) lo=mid+1; else hi=mid;
        }
        const target=lo-1;
        let v=p.preview;
        if (!v || v.receivedLog!==log || v.partial) {
            v=p.constructor.createLive(p.hPlay,p.wPlay);
            v.arch.logical=p.arch.logical;
            v.receivedLog=log; v.index=log.length-1;
            v.grid=cloneGrid(p.grid);
            v.lineOv=new Map(p.lineOv);
            v.glyphs=p.glyphs.slice(); v.glyphIdx=new Map(p.glyphIdx);
            for(const k of ['spH','spFl','cursor','mouseMode','tailBytes','logicalHead']) v[k]=p[k];
        }
        while (v.index>target) reverseLive(v,log[v.index--]);
        while (v.index<target) { const e=log[++v.index]; v.applyRec(e.r,e.at); }
        v.wrapIndex=null; v.liveBeat=beat; v.endNs=p.endNs;
        v.compose();
        if (log[target].at===beat && (tick&63) && log[target].r.ops.some(o=>o.pictures)) {
            v.reversePictures(log[target].r,tick&63,null,log[target]);
            v.partial=true;
        }
        p.detached=true; p.preview=v;
        return true;
    }
    // Assign untimed reports their ordinal midpoints within the recorded beat.
    // Resolve a scrub by time so a backward seek also restores held buttons.
    function pointerTimeline(blocks) {
        const points=[];
        let held=0, click=-Infinity;
        for (const block of blocks) for (const [bit,rec] of block.map) {
            const beat=block.index*BLOCK_BEATS+bit;
            for (const {reports:b} of rec.ops) {
                if (!b?.length) continue;
                for (let i=0;i<b.length;i+=8) {
                    const kind=b[i], button=b[i+1], q=b[i+3];
                    if (kind>6 || button>3) throw new Error('invalid pointer event');
                    if (kind===1) held|=1<<button;
                    if (kind===2) held=button===3?0:held&~(1<<button);
                    const time=(beat+(i+4)/b.length)/16;
                    if (kind) click=time;
                    const x=(b[i+4]|b[i+5]<<8)+(q?((q>>4)+.5)/16:.5);
                    const y=(b[i+6]|b[i+7]<<8)+(q?((q&15)+.5)/16:.5);
                    points.push({time,valid:true,x,y,held,mods:b[i+2],click});
                }
            }
        }
        return t=>{
            let lo=0,hi=points.length;
            while (lo<hi) {
                const mid=(lo+hi)>>>1;
                if (points[mid].time<=t) lo=mid+1; else hi=mid;
            }
            const p=points[lo-1];
            return p?{...p,sinceDiscreteSec:t-p.click}:null;
        };
    }
    function decodeReflow(b, off) {
        let [startLine, n] = readVar(b, off); off = n;
        let [oldLines, n2] = readVar(b, off); off = n2;
        let [newLines, n3] = readVar(b, off); off = n3;
        const flags = b[off++];
        const [ecnt, n4] = readVar(b, off); off = n4;
        const edits = [];
        for (let i = 0; i < Number(ecnt); i++) {
            const tag = b[off++];
            if (tag === 0) { const [len, m] = readVar(b, off); off = m; edits.push({ tag, len: Number(len) }); }
            else if (tag === 1 || tag === 2) { edits.push({ tag, indent: b[off++] }); }
            else if (tag === 3) {
                const [ol, m1] = readVar(b, off); off = m1;
                const oldB = b.subarray(off, off + Number(ol)); off += Number(ol);
                const [nl, m2] = readVar(b, off); off = m2;
                const newB = b.subarray(off, off + Number(nl)); off += Number(nl);
                edits.push({ tag, oldB, newB });
            } else throw new Error('invalid reflow edit ' + tag);
        }
        const readSpanMap = () => {
            const [cnt, m] = readVar(b, off); off = m;
            const out = [];
            for (let i = 0; i < Number(cnt); i++) {
                const [idx, m1] = readVar(b, off); off = m1;
                const [sc, m2] = readVar(b, off); off = m2;
                const spans = [];
                let pe = 0;
                for (let j = 0; j < Number(sc); j++) {
                    const [sp, m3] = (root.thPinotCodec || require('./pinot_codec.js')).decodeSpan(pe, b, off);
                    off = m3; pe = sp.offset + sp.byteLen; spans.push(sp);
                }
                out.push([Number(idx), spans]);
            }
            return out;
        };
        const oldSpans = (flags & 4) ? readSpanMap() : [];
        const newSpans = (flags & 8) ? readSpanMap() : [];
        return [{ startLine: Number(startLine), oldLines: Number(oldLines), newLines: Number(newLines),
            edits, oldTailHard: (flags & 1) !== 0, newTailHard: (flags & 2) !== 0, oldSpans, newSpans }, off];
    }
    function applyReflow(p, rop, rev) {
        const start = rop.startLine, oldC = rev ? rop.newLines : rop.oldLines, newC = rev ? rop.oldLines : rop.newLines;
        const flatParts = [];
        for (let i = 0; i < oldC; i++) {
            if (i) flatParts.push(10);
            const raw = enc.encode(p.getLine(start + i)?.text || '');
            for (const x of raw) flatParts.push(x);
        }
        const flat = Uint8Array.from(flatParts), out = [];
        let pos = 0;
        for (const e of rop.edits) {
            if (e.tag === 0) { for (let k = 0; k < e.len; k++) out.push(flat[pos++]); }
            else if ((e.tag === 1 && !rev) || (e.tag === 2 && rev)) { out.push(32); pos += 1 + e.indent; }
            else if ((e.tag === 2 && !rev) || (e.tag === 1 && rev)) {
                out.push(10); for (let k = 0; k < e.indent; k++) out.push(32); pos += 1;
            } else {
                const want = rev ? e.newB : e.oldB, put = rev ? e.oldB : e.newB;
                for (const x of put) out.push(x); pos += want.length;
            }
        }
        const text = newC ? dec.decode(Uint8Array.from(out)).split('\n') : [];
        const tailHard = rev ? rop.oldTailHard : rop.newTailHard;
        const spanMap = new Map(rev ? rop.oldSpans : rop.newSpans);
        const replaced = text.map((t, i) => ({ text: t, spans: spanMap.get(i) || [], hardNl: i + 1 < newC || tailHard, version: 1, truncated: false, prevUndo: 0 }));
        if (newC === oldC) { for (let i = 0; i < newC; i++) p.lineOv.set(start + i, replaced[i]); }
        else {
            const oldHead = p.logicalHead, tail = [];
            for (let i = start + oldC; i < oldHead; i++) tail.push(p.getLine(i));
            for (let i = 0; i < newC; i++) p.lineOv.set(start + i, replaced[i]);
            for (let i = 0; i < tail.length; i++) if (tail[i]) p.lineOv.set(start + newC + i, tail[i]);
            const nextHead = start + newC + Math.max(0, oldHead - start - oldC);
            for (let i = nextHead; i < oldHead; i++) p.lineOv.delete(i);
            p.logicalHead = nextHead;
            p.tailBytes = nextHead ? enc.encode(p.getLine(nextHead - 1)?.text || '').length : 0;
        }
        p.wrapIndex = null;
    }
    function replaySeek(p, blocks, k, kb, tPos, bit, target) {
        const full = blocks[k].map.get(kb), base = blocks[k].index * BLOCK_BEATS + kb;
        const r = blocks[tPos].map.get(bit), d = r.differential;
        p.unwindUndo(d ? d.uo : full.kf.uo);
        p.applyRec(full, base);
        if (!d) return;
        let anchor = null, startPos = [k, kb + 1];
        for (let bi = tPos; bi >= k; bi--) {
            const blk = blocks[bi], lo = bi === k ? kb + 1 : 0, hi = bi === tPos ? bit : BLOCK_BEATS - 1;
            for (let j = hi; j >= lo; j--) {
                const rr = blk.map.get(j);
                if (rr && !rr.kf && !(rr.flags & 128)) { anchor = [bi, j, blk.index * BLOCK_BEATS + j, rr]; break; }
            }
            if (anchor) break;
        }
        if (anchor) {
            const [, , ab, arec] = anchor;
            for (const [b, rec] of p.dictEvents) {
                if (b > ab) break;
                if (b <= base) continue;
                if (rec.glyphs) { p.glyphs = ['', ...ASCII, ...rec.glyphs.entries]; p.glyphIdx = new Map(p.glyphs.map((g, i) => [g, i])); }
                for (const [id, txt] of rec.glyphAdds) { p.glyphs[id] = txt; p.glyphIdx.set(txt, id); }
            }
            if (arec.differential?.diffKf?.length && p.spH > 0) change(p.grid, arec.differential.diffKf, false);
            startPos = [anchor[0], anchor[1] + 1];
        }
        for (let bi = startPos[0]; bi <= tPos; bi++) {
            const blk = blocks[bi], lo = bi === startPos[0] ? startPos[1] : 0, hi = bi === tPos ? bit : BLOCK_BEATS - 1;
            for (let j = lo; j <= hi; j++) {
                const rr = blk.map.get(j);
                if (!rr) continue;
                if (rr.glyphs) {
                    const old = p.glyphs;
                    p.glyphs = ['', ...ASCII, ...rr.glyphs.entries];
                    p.glyphIdx = new Map(p.glyphs.map((g, i) => [g, i]));
                    if (rr.flags & 128) remap(p.grid, old, p.glyphIdx);
                } else for (const [id, txt] of rr.glyphAdds) { p.glyphs[id] = txt; p.glyphIdx.set(txt, id); }
                for (const o of rr.ops) {
                    if (o.op === 0x11) applySpatialXor(p.grid, o.payload);
                    else if (o.op === 0xf4) { rotateRows(p.grid, o.top, o.bot, o.k); applySpatialXor(p.grid, o.payload); }
                    else if (o.op === 0x10) { p.spH = o.newH; p.spFl = o.flags; p.grid = { rows: o.newH, cols: o.newW, data: new Uint32Array(o.newH * o.newW * 6) }; applySpatialXor(p.grid, o.kf); }
                }
            }
        }
        p.cursor = r.cursor; p.mouseMode = r.mouseMode ?? 0;
        p.logicalHead = d.lh; p.tailBytes = d.tb; p.spH = d.spH; p.spFl = d.spFl;
    }
    root.thPinotStep = {step, direct, wrapped, remap, pointerTimeline, remember, rewind, decodeReflow, applyReflow, replaySeek};
    if (typeof module !== 'undefined') module.exports = root.thPinotStep;
})(typeof globalThis !== 'undefined' ? globalThis : window);
