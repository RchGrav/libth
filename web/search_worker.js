// Runs in an isolated worker. Indexes Pinot logical lines and spatial rows
// with active visibility spans [startAt, endAt] so type-to-search jumps to
// matching frames and playback can loop exclusively across matching frames.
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
globalThis.thFold = thFold;

function thSearchWorker() {
    const beat = 62500000, decode = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
    const channel = new MessageChannel();
    let pinot, liveSnap, scope, scan, done, bounds, generation = 0, sessionGen = 0, query = '', edge = 0;
    let stages = [[]], matches = [], target, examples = [], nextExId = 0, height = 20;
    let floor=0, scanned=0, scans=0, issue='', requestedLine, currentActiveBeats=[];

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
        const folded=common<query.length?thFold(r.text):'';
        for (let i=common;i<query.length;) {
            i+=query.codePointAt(i)>0xffff?2:1;
            if (!folded.includes(query.slice(0,i))) break;
            r.depth=i;
        }
    }
    function retained() { return stages.reduce((n,b)=>n+b.length,0); }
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
        currentActiveBeats=[];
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

    // Merge matching [startAt, endAt] spans and intersect with active recording beats
    // so playback skips non-matching beats instantaneously and loops through matches.
    function buildFrames(list) {
        if (!query.length || !list.length) return { frames: [], onsets: [] };
        const ivs = list.map(r => [r.startAt ?? r.at, Math.max(r.startAt ?? r.at, r.endAt ?? r.at), r.op, r.line]);
        ivs.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
        const merged = [];
        for (const iv of ivs) {
            const last = merged[merged.length - 1];
            if (last && iv[0] <= last[1] + beat) {
                if (iv[1] > last[1]) last[1] = iv[1];
            } else {
                merged.push([iv[0], iv[1], iv[2], iv[3]]);
            }
        }
        const frames = [];
        const beats = currentActiveBeats;
        const upper = (ns) => {
            let lo = 0, hi = beats.length;
            while (lo < hi) {
                const m = (lo + hi) >>> 1;
                if (beats[m] * beat < ns) lo = m + 1;
                else hi = m;
            }
            return lo;
        };
        let lastAt = -1;
        for (const [sNs, eNs, op, line] of merged) {
            if (beats.length) {
                let bi = upper(sNs), added = 0;
                while (bi < beats.length && beats[bi] * beat <= eNs) {
                    const at = beats[bi++] * beat;
                    if (at > lastAt) { frames.push({ at, op, line }); lastAt = at; added++; }
                }
                if (!added && sNs > lastAt) { frames.push({ at: sNs, op, line }); lastAt = sNs; }
            } else if (sNs > lastAt) {
                frames.push({ at: sNs, op, line });
                lastAt = sNs;
            }
        }
        const onsets = [];
        for (let i = 0; i < frames.length; i++) {
            if (i === 0 || frames[i].at - frames[i - 1].at > beat) onsets.push(i);
        }
        return { frames, onsets };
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
        const { frames, onsets } = buildFrames(matches);
        postMessage({
            generation, sessionGen, done, issue, bounds, first,
            rows: matches.slice(first, first + height), index: index - first,
            count: matches.length, examples: examples.length,
            excluded: examples.map(e => ({id: e.id, text: e.text})),
            frames, onsets,
            center: scope.center, retained: retained(), scans,
            prefixChars: Array.from(query.slice(0, floor)).length,
        });
    }

    function utf8Len(ch) { const cp = ch.codePointAt(0); return cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4; }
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

    function* pinotScreens() {
        if (!pinot) return;
        const blocks = pinot.arch.blocks, firstBeatBySlot = new Map(), prevLhBySlot = new Map();
        const getFirstBeat = s => { let a = firstBeatBySlot.get(s); if (!a) { a = []; firstBeatBySlot.set(s, a); } return a; };
        let curSlot = 0, lastBeatNs = 0;
        for (const blk of blocks) {
            const base = blk.index * 240;
            for (let bit = 0; bit < 240; bit++) {
                if (!(blk.activeBm[bit >> 3] & (1 << (bit & 7)))) continue;
                const r = blk.map.get(bit);
                if (!r) continue;
                const absBeat = base + bit;
                currentActiveBeats.push(absBeat);
                lastBeatNs = absBeat * beat;
                for (const o of r.ops) if (o.op === 9) curSlot ^= o.delta;
                const lh = r.kf ? r.kf.lh : r.differential ? r.differential.lh : 0;
                const prevLh = prevLhBySlot.get(curSlot) || 0;
                if (lh > prevLh) {
                    const t = absBeat * beat, fb = getFirstBeat(curSlot);
                    for (let id = prevLh; id < lh; id++) fb[id] = t;
                    prevLhBySlot.set(curSlot, lh);
                }
            }
        }
        const visRows = Math.max(1, pinot.arch.rows || 24);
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
            const fb = firstBeatBySlot.get(slot);
            const t = fb?.[id] ?? fallbackAt;
            const offT = fb?.[id + visRows];
            const endAt = slot === 0
                ? (offT !== undefined ? Math.max(t, offT - beat) : Math.max(t, lastBeatNs))
                : t;
            return {text: full, spans: l.spans?.length ? l.spans : undefined, startAt: t, at: t, endAt, op: id, line: id, time: t};
        };
        function* pubLog(h) { if (h) { if (logCo) yield* logCo.push(h); else yield h; } }
        for (let i = 0; i < pinot.arch.logical.lines.length; i++) yield* pubLog(emitLine(0, i, pinot.arch.logical.lines[i], 0));
        const alts = pinot.arch.alts || [];
        for (let k = 0; k < alts.length; k++) {
            const lines = alts[k]?.lines || [];
            for (let i = 0; i < lines.length; i++) yield* pubLog(emitLine(k + 1, i, lines[i], 0));
        }
        for (const [i, l] of pinot.lineOv) yield* pubLog(emitLine(pinot.activeThalt || 0, i, l, 0));
        let before = [], activeRowHit = [], inlineLatest = [], activeSeen = 0, lastRows = 0, lastCols = 0;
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
                if (!rows || !cols || !d) {
                    activeRowHit = [];
                    if (!alt) inlineLatest.length = 0;
                    continue;
                }
                if (rows !== lastRows || cols !== lastCols) {
                    before = [];
                    activeRowHit = [];
                    if (!alt && inlineLatest.length > rows) inlineLatest.length = rows;
                    lastRows = rows; lastCols = cols;
                }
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
                        const hit = text ? {text, spans: clipSpans(spans, bytePos - (s.length - text.length)), startAt: at, at, endAt: at, op: Number.MAX_SAFE_INTEGER - 1, line: y, time: at} : null;
                        activeRowHit[y] = hit;
                        if (alt) { if (spCo) yield* spCo.push(hit, y); else if (hit) yield hit; }
                        else inlineLatest[y] = hit;
                    } else if (activeRowHit[y]) {
                        activeRowHit[y].endAt = at;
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

    function* liveSnapshotScreens() {
        if (!liveSnap) return;
        currentActiveBeats = Array.isArray(liveSnap.activeBeats) ? liveSnap.activeBeats : [];
        const endNs = liveSnap.endNs || 0;
        const lCo = globalThis.thSpinnerDedup?.createCoalescer();
        for (const l of liveSnap.lines || []) if (l?.text) {
            const at = l.at || 0;
            const h = {text: l.text, spans: l.spans?.length ? l.spans : undefined, startAt: at, at, endAt: Math.max(at, endNs), op: l.id ?? 0, line: l.id ?? 0, time: at};
            if (lCo) yield* lCo.push(h); else yield h;
        }
        if (lCo) yield* lCo.flush();
        for (const s of liveSnap.spatial || []) if (s?.text) {
            const st = s.startAt ?? s.at ?? 0, en = s.endAt ?? s.at ?? st;
            yield {text: s.text, spans: s.spans?.length ? s.spans : undefined, startAt: st, at: s.at || st, endAt: Math.max(st, en), op: Number.MAX_SAFE_INTEGER - 1, line: s.line ?? 0, time: s.at || st};
        }
    }

    function* discover() {
        if (liveSnap) yield* liveSnapshotScreens();
        else if (pinot) yield* pinotScreens();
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
            const {pinot: pinotB64, liveSnapshot} = d.source;
            if (liveSnapshot) {
                liveSnap = liveSnapshot;
                pinot = null;
            } else if (pinotB64 && typeof thPinotRecording === 'function') {
                pinot = new (thPinotRecording(fzstd.decompress))(decode(pinotB64));
                liveSnap = null;
            }
        }
        if (d.scope) {
            scope=d.scope;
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
        else if (key==='unexclude-all' || key==='Ctrl-r') {examples=[];filter=true;}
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
