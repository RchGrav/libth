// Runs in an isolated worker. A batch yields through a message, so a full
// page cannot end discovery and edits can arrive between batches.
// Preserve offsets in the original string for highlighting.
function thFold(text, offsets) {
    let s='', i=0;
    for (const c of text) {
        const v=/[\p{P}]/u.test(c) ? '' : /\s/u.test(c) ? (s.endsWith(' ')?'':' ') : c.toLowerCase();
        if (offsets) for (let j=0;j<v.length;j++) offsets.push(i);
        i+=c.length;
        s+=v;
    }
    if (offsets) offsets.push(i);
    return s;
}
function thSearchWorker() {
    const beat = 62500000, decode = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
    const channel = new MessageChannel();
    let rec, pinot, liveSnap, scope, scan, done, bounds, generation = 0, sessionGen = 0, query = '', edge = 0;
    let stages = [[]], matches = [], target, examples = [], nextExId = 0, height = 20;
    let floor=0, scanned=0, scans=0, issue='', requestedLine;
    function profile(text) {
        const terms = new Set();
        for (const [word] of text.matchAll(/[a-zA-Z0-9]{2,}/g)) {
            let h = 2166136261;
            for (const c of word.toLowerCase()) h = Math.imul(h ^ c.charCodeAt(0), 16777619);
            terms.add(h);
            if (terms.size === 64) break;
        }
        return terms;
    }
    function visible(r) {
        if (r.depth !== query.length) return false;
        if (!examples.length) return true;
        const terms = profile(r.text);
        return !examples.some(e => {
            let n = 0;
            for (const h of e.terms) if (terms.has(h)) n++;
            return 40 * n >= 9 * (e.terms.size + terms.size);
        });
    }
    function refine(r, common) {
        r.depth=common;
        const folded=common<query.length?thFold(r.text):"";
        for (let i=common;i<query.length;) {
            i+=query.codePointAt(i)>0xffff?2:1;
            if (!folded.includes(query.slice(0,i))) break;
            r.depth=i;
        }
    }
    // Use the same thresholds and Unicode boundaries as the native worker.
    function retained() {
        return stages.reduce((n,bucket)=>n+bucket.length,0);
    }
    function reclaim() {
        let remaining=retained();
        const count=stages[query.length].length;
        for (let i=0,key=0;i<query.length;key++) {
            if (remaining===count || (key>=3 && (2*count>scanned || 100*remaining<85*scanned))) break;
            const end=i+(query.codePointAt(i)>0xffff?2:1);
            if (stages[i].length) {
                remaining-=stages[i].length;
                stages[i]=[];
                floor=end;
            }
            i=end;
        }
    }
    function restart() {
        bounds=null;
        floor=scanned=0;
        stages=Array.from({length:query.length+1},()=>[]);
        matches=[];
        scan=discover();
        scans++;
        done=false;
        batch();
    }
    const compare = (a,b) => a.at - b.at || a.op - b.op || a.line - b.line;
    function selected() {
        if (edge) return edge < 0 ? 0 : matches.length - 1;
        let lo = 0, hi = matches.length;
        const anchor = target || {at: scope.center, op: 0, line: 0};
        while (lo < hi) {
            const mid = (lo + hi) >>> 1;
            if (compare(matches[mid], anchor) < 0) lo = mid + 1;
            else hi = mid;
        }
        if (!target && lo && lo < matches.length && anchor.at - matches[lo - 1].at < matches[lo].at - anchor.at) lo--;
        return Math.min(lo, matches.length - 1);
    }
    function publish() {
        if (done && requestedLine!==undefined) {
            const item=matches.find(r=>r.line===requestedLine);
            if (item) {edge=0;target=item;}
            else issue='Match unavailable';
            requestedLine=undefined;
        }
        const index = selected();
        if (done && matches[index]) target = matches[index];
        const first = Math.max(0, Math.min(index - Math.floor(height / 2), matches.length - height));
        postMessage({generation, sessionGen, done, issue, bounds, first, rows: matches.slice(first, first + height), index: index - first,
            count: matches.length, examples: examples.length,
            excluded: examples.map(e => ({id: e.id, text: e.text})),
            center: scope.center, retained: retained(), scans, prefixChars: Array.from(query.slice(0,floor)).length});
    }
    function utf8Len(ch) { const cp = ch.codePointAt(0); return cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4; }
    function utf8LenSum(s) { let n = 0; for (const ch of s) n += utf8Len(ch); return n; }
    function pushSpan(spans, off, len, fg, bg, attrs, ul, f6) {
        if (!fg && !bg && !attrs && !ul) return;
        const last = spans[spans.length - 1];
        if (last && last.offset + last.byteLen === off && last.fg === fg && last.bg === bg &&
            last.attrs === attrs && last.ul === ul && !!last.f6 === !!f6) last.byteLen += len;
        else spans.push(f6 ? {offset: off, byteLen: len, fg, bg, attrs, ul, f6: 1} : {offset: off, byteLen: len, fg, bg, attrs, ul});
    }
    function clipSpans(spans, maxBytes) {
        while (spans.length && spans[spans.length - 1].offset >= maxBytes) spans.pop();
        const last = spans[spans.length - 1];
        if (last && last.offset + last.byteLen > maxBytes) last.byteLen = maxBytes - last.offset;
        return spans.length ? spans : undefined;
    }
    function f6Attrs(a) { return (a & 7) | (((a >> 8) & 7) ? 8 : 0) | ((a & 16) ? 32 : 0) | ((a & 192) << 1); }
    function physicalSpans(y, end = Infinity) {
        const f = rec.f, cells = f.s[f.active], spans = [];
        let text = '', wide = false, bytePos = 0;
        if (y >= f.rows) return {text: '', spans};
        for (let x = 0; x < end && x < f.cols; x++) {
            const i = y * f.cols + x, rawAttr = cells[3][i], glyph = rec.glyphs[cells[0][i]];
            const ch = (rawAttr & 32 ? '' : glyph) || (wide ? '' : ' '), bLen = ch ? utf8Len(ch) : 0;
            if (bLen) { pushSpan(spans, bytePos, bLen, cells[1][i], cells[2][i], f6Attrs(rawAttr), cells[4][i], true); bytePos += bLen; }
            text += ch; wide = !!glyph && (rawAttr >> 12 & 3) === 2;
        }
        return {text, spans};
    }
    function rowSpans(y) {
        if (thWraps(rec.f, y - 1)) return {text: '', spans: undefined};
        let text = '', spans = [], base = 0;
        do {
            const p = physicalSpans(y);
            for (const sp of p.spans) spans.push({...sp, offset: sp.offset + base});
            text += p.text; base += utf8LenSum(p.text);
        } while (thWraps(rec.f, y++) && y < rec.f.rows);
        const trimmed = text.replace(/ +$/, '');
        return {text: trimmed, spans: clipSpans(spans, base - (text.length - trimmed.length))};
    }
    function* outward(n, pivot) {
        for (let d = 0; d < Math.max(n - pivot, pivot); d++) {
            if (pivot > d) yield pivot - d - 1;
            if (pivot + d < n) yield pivot + d;
        }
    }
    function move(e) {
        const b = e.offset / beat, slice = Math.floor(b / 3840);
        if (rec.index !== e.index || rec.slice !== slice || (rec.inside && e.move < 0x80000000) ||
            (e.move >= 0x80000000 && rec.rd.i > e.move - 0x80000000)) rec.enter(e.index, slice);
        rec.to(b % 3840, 0, e.move);
    }
    function* region() {
        rec.show(scope.place, scope.smooth);
        const history = thHistory(rec);
        history.select(scope.mouse);
        const r = history.hit(scope.region.y, scope.region.x);
        if (!r) return;
        bounds = [r.top,r.left,r.bottom,r.right];
        const count=r.rows.length+rec.f.rows;
        let start=0, text='', spans=[], base=0;
        for (let i=0;i<count;i++) {
            const entry=r.rows[i];
            let wrap, part;
            if (entry) {
                move(entry.e);
                part=physicalSpans(entry.n,entry.end);
                wrap=entry.wrap;
            } else {
                if (i===r.rows.length) rec.show(scope.place,scope.smooth);
                const y=i-r.rows.length;
                part=physicalSpans(y);
                wrap=thWraps(rec.f,y);
            }
            for (const sp of part.spans) spans.push({...sp, offset: sp.offset + base});
            text+=part.text;
            base+=utf8LenSum(part.text);
            if (wrap && i+1<count) continue;
            const e=r.rows[start]?.e;
            const cut=e ? {at:Math.max(scope.start,e.at),op:e.move,index:e.index,offset:e.offset}
                        : {at:scope.center,op:Number.MAX_SAFE_INTEGER,live:true};
            const trimmed=text.replace(/ +$/, '');
            yield {...cut,line:start+1,text:trimmed,spans:clipSpans(spans,base-(text.length-trimmed.length))};
            text=''; spans=[]; base=0;
            start=i+1;
        }
    }
    function peekNextBeat(r) {
        const rd = r.rd, top = r.marks.at(-1);
        if (!rd || !top || rd.i >= rd.end) return null;
        const op = rd.b[rd.i];
        if (op === 243) return null;
        if (op === 224) return top.beat + 1;
        if (op === 225) {
            let pos = rd.i + 1, delta = 0, shift = 0;
            while (pos < rd.end && shift <= 28) {
                const byte = rd.b[pos++];
                delta |= (byte & 0x7f) << shift;
                if ((byte & 0x80) === 0) return top.beat + delta;
                shift += 7;
            }
            return top.beat + 1;
        }
        return top.beat;
    }
    function* pinotScreens() {
        if (!pinot) return;
        const blocks = pinot.arch.blocks, firstBeatBySlot = new Map(), prevLhBySlot = new Map();
        const getFirstBeat = s => { let a = firstBeatBySlot.get(s); if (!a) { a = []; firstBeatBySlot.set(s, a); } return a; };
        let curSlot = 0;
        for (const blk of blocks) {
            const base = blk.index * 240;
            for (let bit = 0; bit < 240; bit++) {
                if (!(blk.activeBm[bit >> 3] & (1 << (bit & 7)))) continue;
                const r = blk.map.get(bit);
                if (!r) continue;
                for (const o of r.ops) if (o.op === 9) curSlot ^= o.delta;
                const lh = r.kf ? r.kf.lh : r.differential ? r.differential.lh : 0;
                const prevLh = prevLhBySlot.get(curSlot) || 0;
                if (lh > prevLh) {
                    const t = (base + bit) * beat, fb = getFirstBeat(curSlot);
                    for (let id = prevLh; id < lh; id++) fb[id] = t;
                    prevLhBySlot.set(curSlot, lh);
                }
            }
        }
        const seenLine = new Set();
        const dedup = globalThis.thSpinnerDedup;
        const logCo = dedup?.createCoalescer(3), spCo = dedup?.createSpatialCoalescer(3);
        const emitLine = (slot, id, l, fallbackAt) => {
            if (!l || l.truncated) return null;
            const full = globalThis.thPinotStep?.canonicalText ? globalThis.thPinotStep.canonicalText(l) : l.text;
            if (!full) return null;
            const key = `${slot}:${id}\0${full}`;
            if (seenLine.has(key)) return null;
            seenLine.add(key);
            const t = firstBeatBySlot.get(slot)?.[id] ?? fallbackAt;
            return {text: full, spans: l.spans?.length ? l.spans : undefined, at: t, op: id, line: id, time: t};
        };
        function* pubLog(h) { if (h) { if (logCo) yield* logCo.push(h); else yield h; } }
        for (let i = 0; i < pinot.arch.logical.lines.length; i++) yield* pubLog(emitLine(0, i, pinot.arch.logical.lines[i], 0));
        const alts = pinot.arch.alts || [];
        for (let k = 0; k < alts.length; k++) {
            const lines = alts[k]?.lines || [];
            for (let i = 0; i < lines.length; i++) yield* pubLog(emitLine(k + 1, i, lines[i], 0));
        }
        for (const [i, l] of pinot.lineOv) yield* pubLog(emitLine(pinot.activeThalt || 0, i, l, 0));
        let before = [], inlineLatest = [], activeSeen = 0, lastRows = 0, lastCols = 0;
        for (const blk of blocks) {
            const base = blk.index * 240;
            for (let bit = 0; bit < 240; bit++) {
                if (!(blk.activeBm[bit >> 3] & (1 << (bit & 7)))) continue;
                const r = blk.map.get(bit);
                if (!r) continue;
                const absBeat = base + bit, at = absBeat * beat;
                pinot.applyRec(r, absBeat);
                if (r.ops.some(o => o.op === 3 || o.op === 7 || o.op === 8 || o.op === 9))
                    for (const [id, l] of pinot.lineOv) yield* pubLog(emitLine(pinot.activeThalt || 0, id, l, at));
                const g = pinot.grid, {rows, cols, data: d} = g, alt = (pinot.spFl & 1) !== 0;
                if (!rows || !cols || !d) { if (!alt) inlineLatest.length = 0; continue; }
                if (rows !== lastRows || cols !== lastCols) { before = []; if (!alt && inlineLatest.length > rows) inlineLatest.length = rows; lastRows = rows; lastCols = cols; }
                for (let y = 0; y < rows; y++) {
                    const rowOff = y * cols, spans = [];
                    let s = '', bytePos = 0;
                    for (let x = 0; x < cols; x++) {
                        const b6 = (rowOff + x) * 6, attrs = d[b6 + 3];
                        if (attrs & 0x1000) continue;
                        const ch = d[b6] ? (pinot.glyphs[d[b6]] || ' ') : ' ', bLen = utf8Len(ch);
                        pushSpan(spans, bytePos, bLen, d[b6 + 1], d[b6 + 2], attrs & 0x7ff, d[b6 + 4], false);
                        bytePos += bLen; s += ch;
                    }
                    const text = s.replace(/ +$/, '');
                    if (text !== before[y]) {
                        before[y] = text;
                        const hit = text ? {text, spans: clipSpans(spans, bytePos - (s.length - text.length)), at, op: Number.MAX_SAFE_INTEGER - 1, line: y, time: at} : null;
                        if (alt) { if (spCo) yield* spCo.push(hit, y); else if (hit) yield hit; }
                        else inlineLatest[y] = hit;
                    }
                }
                if (++activeSeen % 64 === 0) yield null;
            }
        }
        if (logCo) yield* logCo.flush();
        if (spCo) yield* spCo.flush();
        const inCo = dedup?.createCoalescer(3);
        for (const hit of inlineLatest) if (hit) { if (inCo) yield* inCo.push(hit); else yield hit; }
        if (inCo) yield* inCo.flush();
    }
    function* screens() {
        if (!rec) return;
        const windows = [];
        for (let i=0; i<rec.starts.length; i++) {
            const start=rec.starts[i], c=rec.chunk(start);
            const end=Math.min(scope.end+1,rec.starts[i+1] ?? Infinity,start+c.offsets.length*3840*beat);
            if (end>scope.start) windows.push({start,t:Math.max(start,scope.start),end});
        }
        let pivot=0;
        while (pivot<windows.length && windows[pivot].t<=scope.center) pivot++;
        for (const i of outward(windows.length,pivot)) {
            const {start,t:windowStart,end}=windows[i], c=rec.chunk(start);
            const t=windowStart+Math.floor(Math.max(0,scope.start-windowStart)/beat)*beat;
            if (t>=end || t>=start+c.offsets.length*3840*beat) continue;
            let before=[];
            if (t>scope.start && t>rec.starts[0]) {
                rec.show((t-1)/1e9,false);
                before=Array.from({length:rec.f.rows},(_,y)=>row(y));
            }
            rec.show(t/1e9,false);
            c.events ??= c.scrolls.map(ref=>({...ref,index:start,at:start+ref.offset}));
            let j=0;
            while (j<c.events.length && c.events[j].at<t) j++;
            for (let time=t;time<end;) {
                const at=Math.max(scope.start,time), last=Math.min(scope.end,time+beat-1);
                let moved=false, hadStops=false;
                if (!(c.events[j]?.at<=time)) {
                    rec.show(time/1e9,false);
                    const mark=rec.marks.at(-1), stops=[];
                    if (rec.index+(rec.slice*3840+mark.beat)*beat===time) {
                        let written=false;
                        rec.count(mark.pos,(op,n,horizontal)=>{
                            if (horizontal) return;
                            if ([226,227,241,244,238].includes(op)) {
                                if (written) stops.push(n);
                                written=false;
                            }
                            written ||= op<224 || [244,234,236].includes(op);
                        });
                    }
                    const finalFrame={active:rec.f.active,extra:rec.f.extra};
                    if (stops.length) hadStops=true;
                    for (const op of stops) {
                        const e={index:start,offset:time-start,move:op};
                        move(e);
                        const line=rec.f.row;
                        if(thWraps(finalFrame,line-1) || thWraps(finalFrame,line)) continue;
                        const rs=rowSpans(line);
                        if (before[line]!==rs.text) {
                            before[line]=rs.text;
                            yield {text:rs.text,spans:rs.spans,at,op,line,index:start,offset:e.offset};
                        }
                    }
                }
                while (j<c.events.length && c.events[j].at<=time) {
                    const e=c.events[j++];
                    if (!e.k) continue;
                    moved=true;
                    move(e);
                    const first=e.k>0?e.top:e.bottom+1+e.k;
                    for (let y=first;y<first+Math.abs(e.k);y++) {
                        const rs=rowSpans(y);
                        if (before[y]!==rs.text) yield {text:rs.text,spans:rs.spans,at,op:e.move,line:y,index:start,offset:e.offset};
                    }
                    const old=before.slice();
                    for (let y=e.top;y<=e.bottom;y++)
                        before[y]=y+e.k>=e.top && y+e.k<=e.bottom ? old[y+e.k] : '';
                }
                if (hadStops || moved) rec.show(time/1e9,false);
                const full=rec.all || before.length!==rec.f.rows;
                before.length=rec.f.rows;
                for (let line=0;line<rec.f.rows;line++) {
                    if (!full && !rec.rows[line]) continue;
                    rec.rows[line]=0;
                    const rs=rowSpans(line);
                    if (rs.text!==before[line]) {
                        before[line]=rs.text;
                        yield {text:rs.text,spans:rs.spans,at:last,op:Number.MAX_SAFE_INTEGER-1,line,time};
                    }
                }
                rec.all=false;
                yield null;
                const nextEv=c.events[j]?.at ?? end;
                const nb=peekNextBeat(rec);
                const nextRec=nb===null ? end : rec.index+(rec.slice*3840+nb)*beat;
                time=Math.max(time+beat, Math.min(end, nextEv, nextRec));
            }
        }
    }
    function* liveSnapshotScreens() {
        if (!liveSnap) return;
        const lCo = globalThis.thSpinnerDedup?.createCoalescer();
        for (const l of liveSnap.lines || []) if (l?.text) {
            const h = {text: l.text, spans: l.spans?.length ? l.spans : undefined, at: l.at || 0, op: l.id ?? 0, line: l.id ?? 0, time: l.at || 0};
            if (lCo) yield* lCo.push(h); else yield h;
        }
        if (lCo) yield* lCo.flush();
        for (const s of liveSnap.spatial || []) if (s?.text)
            yield {text: s.text, spans: s.spans?.length ? s.spans : undefined, at: s.at || 0, op: Number.MAX_SAFE_INTEGER - 1, line: s.line ?? 0, time: s.at || 0};
    }
    function* discover() {
        if (liveSnap) yield* liveSnapshotScreens();
        else if (pinot) yield* pinotScreens();
        else if (scope.region) yield* region();
        else yield* screens();
    }
    let scheduled=false;
    function batch() {
        if (done) return;
        const fresh=[];
        const batchSize=Math.min(16384,512+(matches.length>>>5));
        for (let i=0;i<batchSize;i++) {
            const next=scan.next();
            if (next.done) {done=true;break;}
            const r=next.value;
            if (!r?.text) continue;
            scanned++;
            refine(r,0);
            stages[r.depth].push(r);
            if (visible(r)) fresh.push(r);
        }
        if (fresh.length) {
            fresh.sort(compare);
            if (!matches.length || compare(matches.at(-1),fresh[0])<=0) matches.push(...fresh);
            else if (compare(matches[0],fresh.at(-1))>=0) matches.unshift(...fresh);
            else matches=matches.concat(fresh).sort(compare);
        }
        if (done) reclaim();
        publish();
        if (!done && !scheduled) {
            scheduled=true;
            channel.port2.postMessage(0);
        }
    }
    channel.port1.onmessage=()=>{scheduled=false;batch();};
    self.onmessage=({data:d})=>{
        generation=d.generation;
        if (d.sessionGen!==undefined) sessionGen=d.sessionGen;
        height=d.height;
        if (d.key || d.scope || d.query!==query) {
            issue='';
            requestedLine=undefined;
        }
        if (d.source) {
            const {chunks, pinot: pinotB64, liveSnapshot} = d.source;
            if (liveSnapshot) {
                liveSnap = liveSnapshot;
                pinot = null;
                rec = null;
            } else if (pinotB64 && typeof thPinotRecording === 'function') {
                pinot = new (thPinotRecording(fzstd.decompress))(decode(pinotB64));
                liveSnap = null;
                rec = null;
            } else if (chunks && chunks.length) {
                const map=new Map(chunks);
                rec=new (thRecording(fzstd.decompress))([...map.keys()].sort((a,b)=>a-b),k=>decode(map.get(k)));
                liveSnap = null;
                pinot = null;
            }
        }
        if (d.scope) {
            scope=d.scope;
            if (rec) rec.endNs=scope.end;
            if (d.source && !scope.region && scope.center===scope.end) edge=1;
            query=d.query;
            restart();
            return;
        }
        const i=selected(), key=d.key;
        let filter=false;
        if (d.unexcludeId !== undefined) {
            const before = examples.length;
            examples = examples.filter(e => e.id !== d.unexcludeId);
            if (examples.length !== before) filter = true;
        } else if (key==='Home'||key==='End') edge=key==='Home'?-1:1;
        else if (typeof d.step==='number') {edge=0;target=matches[Math.max(0,Math.min(matches.length-1,i+d.step))];}
        else if (typeof d.seekRatio==='number') {edge=0;target=matches[Math.max(0,Math.min(matches.length-1,Math.round(d.seekRatio*Math.max(0,matches.length-1))))];}
        else if (['ArrowDown','ArrowUp','PageUp','PageDown'].includes(key)) {
            edge=0;
            const step=(key.endsWith('Up')?-1:1)*(key.startsWith('Page')?height:1);
            target=matches[Math.max(0,Math.min(matches.length-1,i+step))];
        } else if (key==='Insert') {
            const item=d.hit||matches[i];
            if (item) {
                const terms=profile(item.text);
                if (!terms.size) issue='No words to exclude';
                else if (examples.length>=32) issue='Limit 32  Ctrl-Z undo';
                else {examples.push({id:++nextExId,text:item.text,terms});filter=true;target=item;edge=0;}
            } else issue='Match unavailable';
        } else if (key==='Ctrl-z') {
            if (!examples.length) issue='Nothing to undo';
            else {examples.pop();filter=true;}
        }
        else if (key==='unexclude-all') {examples=[];filter=true;}
        else if (key==='Ctrl-r') {examples=[];filter=true;}
        else if (key==='goto') requestedLine=d.line;
        if (d.query!==query) {
            let common=0;
            while (common<query.length && query.codePointAt(common)===d.query.codePointAt(common))
                common+=query.codePointAt(common)>0xffff?2:1;
            query=d.query;
            if (common<floor) {
                restart();
                return;
            }
            const buckets=stages.splice(common);
            while (stages.length<=query.length) stages.push([]);
            for (const bucket of buckets) for (const r of bucket) {
                refine(r,common);
                stages[r.depth].push(r);
            }
            if (done) reclaim();
            filter=true;
        }
        if (filter) matches=stages[query.length].filter(visible).sort(compare);
        publish();
    };
}
