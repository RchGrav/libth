// Runs in an isolated worker. Indexes Pinot logical lines and spatial rows
// with active visibility spans [startAt, endAt] so frame search jumps directly
// to matching frames and playback/scrubbing skip non-matching gaps in 0 ms.
function thFold(text, offsets) {
    let s = '', i = 0;
    for (const c of text) {
        const v = /[\p{P}]/u.test(c) ? '' : /\s/u.test(c) ? (s.endsWith(' ') ? '' : ' ') : c.toLowerCase();
        if (offsets) for (let j = 0; j < v.length; j++) offsets.push(i);
        i += c.length;
        s += v;
    }
    if (offsets) offsets.push(i);
    return s;
}
globalThis.thFold = thFold;

function thSearchWorker() {
    const beat = 62500000, decode = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
    const channel = new MessageChannel();
    let pinot, liveSnap, scope, scan, done, bounds, generation = 0, sessionGen = 0, query = '', edge = 0;
    let stages = [[]], matches = [], target, height = 20;
    let floor = 0, scanned = 0, scans = 0, issue = '', requestedLine, currentActiveBeats = [];

    function visible(r) {
        return r.depth === query.length;
    }
    function refine(r, common) {
        r.depth = common;
        const folded = common < query.length ? thFold(r.text) : '';
        for (let i = common; i < query.length;) {
            i += query.codePointAt(i) > 0xffff ? 2 : 1;
            if (!folded.includes(query.slice(0, i))) break;
            r.depth = i;
        }
    }
    function retained() { return stages.reduce((n, b) => n + b.length, 0); }
    function reclaim() {
        let remaining = retained();
        const count = stages[query.length].length;
        for (let i = 0, key = 0; i < query.length; key++) {
            if (remaining === count || (key >= 3 && (2 * count > scanned || 100 * remaining < 85 * scanned))) break;
            const end = i + (query.codePointAt(i) > 0xffff ? 2 : 1);
            if (stages[i].length) {
                remaining -= stages[i].length;
                stages[i] = [];
                floor = end;
            }
            i = end;
        }
    }
    function restart() {
        bounds = null;
        floor = scanned = 0;
        currentActiveBeats = [];
        stages = Array.from({ length: query.length + 1 }, () => []);
        matches = [];
        scan = discover();
        scans++;
        done = false;
        batch();
    }
    const compare = (a, b) => a.at - b.at || a.op - b.op || a.line - b.line;
    function selected() {
        if (edge) return edge < 0 ? 0 : matches.length - 1;
        let lo = 0, hi = matches.length;
        const anchor = target || { at: scope.center, op: 0, line: 0 };
        while (lo < hi) {
            const mid = (lo + hi) >>> 1;
            if (compare(matches[mid], anchor) < 0) lo = mid + 1;
            else hi = mid;
        }
        if (!target && lo && lo < matches.length && anchor.at - matches[lo - 1].at < matches[lo].at - anchor.at) lo--;
        return Math.min(lo, matches.length - 1);
    }

    // Merge matching [startAt, endAt] spans by buffer domain and intersect with
    // active recording beats so playback and scrubbing skip non-matching gaps.
    function buildFrames(list) {
        if (!query.length || !list.length) return { frames: [], onsets: [] };
        const ivs = list.map(r => [
            r.startAt ?? r.at,
            Math.max(r.startAt ?? r.at, r.endAt ?? r.at),
            r.op,
            r.line,
            Boolean(r.alt),
        ]);
        ivs.sort((a, b) => (a[4] - b[4]) || (a[0] - b[0]) || (a[1] - b[1]));
        const merged = [];
        for (const iv of ivs) {
            const last = merged[merged.length - 1];
            if (last && last[4] === iv[4] && iv[0] <= last[1] + beat) {
                if (iv[1] > last[1]) last[1] = iv[1];
            } else {
                merged.push([iv[0], iv[1], iv[2], iv[3], iv[4]]);
            }
        }
        const raw = [];
        const beats = currentActiveBeats;
        const upper = (ns) => {
            let lo = 0, hi = beats.length;
            while (lo < hi) {
                const m = (lo + hi) >>> 1;
                if (beats[m].ns < ns) lo = m + 1;
                else hi = m;
            }
            return lo;
        };
        for (const [sNs, eNs, op, line, alt] of merged) {
            let added = 0;
            if (beats.length) {
                let bi = upper(sNs);
                while (bi < beats.length && beats[bi].ns <= eNs) {
                    const b = beats[bi++];
                    if (b.alt === null || b.alt === alt) {
                        raw.push({ at: b.ns, op, line });
                        added++;
                    }
                }
            }
            if (!added) raw.push({ at: sNs, op, line });
        }
        raw.sort((a, b) => a.at - b.at || a.op - b.op || a.line - b.line);
        const frames = [];
        for (const f of raw) {
            if (!frames.length || f.at > frames[frames.length - 1].at) frames.push(f);
        }
        const onsets = [];
        for (let i = 0; i < frames.length; i++) {
            if (i === 0 || frames[i].at - frames[i - 1].at > beat) onsets.push(i);
        }
        return { frames, onsets };
    }

    function publish() {
        if (done && requestedLine !== undefined) {
            const item = matches.find(r => r.line === requestedLine);
            if (item) { edge = 0; target = item; }
            else issue = 'Match unavailable';
            requestedLine = undefined;
        }
        const index = selected();
        if (done && matches[index]) target = matches[index];
        const first = Math.max(0, Math.min(index - Math.floor(height / 2), matches.length - height));
        const { frames, onsets } = buildFrames(matches);
        postMessage({
            generation, sessionGen, done, issue, bounds, first,
            rows: matches.slice(first, first + height), index: index - first,
            count: matches.length,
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
        else spans.push(f6 ? { offset: off, byteLen: len, fg, bg, attrs, ul, f6: 1 } : { offset: off, byteLen: len, fg, bg, attrs, ul });
    }
    function clipSpans(spans, maxBytes) {
        while (spans.length && spans[spans.length - 1].offset >= maxBytes) spans.pop();
        const last = spans[spans.length - 1];
        if (last && last.offset + last.byteLen > maxBytes) last.byteLen = maxBytes - last.offset;
        return spans.length ? spans : undefined;
    }

    function* pinotScreens() {
        if (!pinot) return;
        const blocks = pinot.arch.blocks, firstBeatBySlot = new Map(), prevLhBySlot = new Map(), offSlot0 = [], patches0 = new Map();
        const getFirstBeat = s => { let a = firstBeatBySlot.get(s); if (!a) { a = []; firstBeatBySlot.set(s, a); } return a; };
        let curSlot = 0, lastBeatNs = 0, clearedSlot0 = 0, termRows = Math.max(1, pinot.arch.rows || 24);
        for (const blk of blocks) {
            const base = blk.index * 240;
            for (let bit = 0; bit < 240; bit++) {
                if (!(blk.activeBm[bit >> 3] & (1 << (bit & 7)))) continue;
                const r = blk.map.get(bit);
                if (!r) continue;
                const absBeat = base + bit, ns = absBeat * beat;
                if (r.kf) {
                    if (r.kf.at !== undefined) curSlot = r.kf.at;
                    if (r.kf.termRows > 0) termRows = r.kf.termRows;
                }
                for (const o of r.ops) {
                    if (o.op === 9) curSlot ^= o.delta;
                    else if (o.op === 0x10 && o.newRows > 0) termRows = o.newRows;
                    else if ((o.op === 0x03 || o.op === 0x07) && curSlot === 0) {
                        let arr = patches0.get(o.lineId);
                        if (!arr) { arr = []; patches0.set(o.lineId, arr); }
                        arr.push(ns);
                    } else if (o.op === 0x04 && curSlot === 0) {
                        for (let id = o.newCount; id < o.oldCount; id++) {
                            if (offSlot0[id] === undefined) offSlot0[id] = ns;
                        }
                    }
                }
                const spFl = r.kf ? r.kf.spFl : (r.differential ? r.differential.spFl : 0);
                const spH = r.kf ? r.kf.spH : (r.differential ? r.differential.spH : 0);
                currentActiveBeats.push({ ns, alt: Boolean((spFl & 1) || curSlot !== 0) });
                lastBeatNs = ns;
                const lh = r.kf ? r.kf.lh : r.differential ? r.differential.lh : 0;
                const prevLh = prevLhBySlot.get(curSlot) || 0;
                if (lh > prevLh) {
                    const fb = getFirstBeat(curSlot);
                    for (let id = prevLh; id < lh; id++) fb[id] = ns;
                    prevLhBySlot.set(curSlot, lh);
                }
                if (curSlot === 0 && !(spFl & 1)) {
                    const seen0 = prevLhBySlot.get(0) || 0;
                    const hLog = Math.max(0, termRows - spH);
                    const minVis = Math.min(seen0, Math.max(0, lh - hLog));
                    while (clearedSlot0 < minVis) {
                        if (offSlot0[clearedSlot0] === undefined) offSlot0[clearedSlot0] = ns;
                        clearedSlot0++;
                    }
                    for (let id = lh; id < seen0; id++) {
                        if (offSlot0[id] === undefined) offSlot0[id] = ns;
                    }
                }
            }
        }
        const seenLine = new Set();
        const dedup = globalThis.thSpinnerDedup;
        const logCo = dedup?.createCoalescer(3), spCo = dedup?.createSpatialCoalescer(3), inCo = dedup?.createCoalescer(3);
        const emitLine = (slot, id, l, fallbackAt) => {
            if (!l || l.truncated) return null;
            const full = globalThis.thPinotStep?.canonicalText ? globalThis.thPinotStep.canonicalText(l) : l.text;
            if (!full) return null;
            const key = `${slot}:${id}\0${full}`;
            if (seenLine.has(key)) return null;
            seenLine.add(key);
            const fb = firstBeatBySlot.get(slot);
            const t = fallbackAt > 0 ? fallbackAt : (fb?.[id] ?? 0);
            let offT = undefined;
            if (slot === 0) {
                const sOff = offSlot0[id] > t ? offSlot0[id] : undefined;
                const pOff = patches0.get(id)?.find(pt => pt > t);
                offT = sOff !== undefined && pOff !== undefined ? Math.min(sOff, pOff) : (sOff ?? pOff);
            }
            const endAt = slot === 0
                ? (offT !== undefined ? Math.max(t, offT - beat) : Math.max(t, lastBeatNs))
                : t;
            return { text: full, spans: l.spans?.length ? l.spans : undefined, startAt: t, at: t, endAt, alt: slot !== 0, op: id, line: id, time: t };
        };
        function* pubLog(h) { if (h) { if (logCo) yield* logCo.push(h); else yield h; } }
        function* pubInline(h) { if (h) { if (inCo) yield* inCo.push(h); else yield h; } }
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
                const g = pinot.grid, { rows, cols, data: d } = g, alt = (pinot.spFl & 1) !== 0;
                if (!rows || !cols || !d) {
                    activeRowHit = [];
                    if (!alt) {
                        for (const prev of inlineLatest) yield* pubInline(prev);
                        inlineLatest.length = 0;
                    }
                    continue;
                }
                if (rows !== lastRows || cols !== lastCols) {
                    before = [];
                    activeRowHit = [];
                    if (!alt && inlineLatest.length > rows) {
                        for (let y = rows; y < inlineLatest.length; y++) yield* pubInline(inlineLatest[y]);
                        inlineLatest.length = rows;
                    }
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
                        const hit = text ? { text, spans: clipSpans(spans, bytePos - (s.length - text.length)), startAt: at, at, endAt: at, alt, op: Number.MAX_SAFE_INTEGER - 1, line: y, time: at } : null;
                        activeRowHit[y] = hit;
                        if (alt) { if (spCo) yield* spCo.push(hit, y); else if (hit) yield hit; }
                        else { const prev = inlineLatest[y]; inlineLatest[y] = hit; yield* pubInline(prev); }
                    } else if (activeRowHit[y]) {
                        activeRowHit[y].endAt = at;
                    }
                }
                if (++activeSeen % 64 === 0) yield null;
            }
        }
        if (logCo) yield* logCo.flush();
        if (spCo) yield* spCo.flush();
        for (const hit of inlineLatest) yield* pubInline(hit);
        if (inCo) yield* inCo.flush();
    }

    function* liveSnapshotScreens() {
        if (!liveSnap) return;
        currentActiveBeats = Array.isArray(liveSnap.activeBeats)
            ? liveSnap.activeBeats.map(b => ({ ns: b * beat, alt: null }))
            : [];
        const endNs = liveSnap.endNs || 0;
        const lCo = globalThis.thSpinnerDedup?.createCoalescer();
        for (const l of liveSnap.lines || []) if (l?.text) {
            const at = l.at || 0;
            const h = { text: l.text, spans: l.spans?.length ? l.spans : undefined, startAt: at, at, endAt: Math.max(at, endNs), alt: Boolean(l.thalt), op: l.id ?? 0, line: l.id ?? 0, time: at };
            if (lCo) yield* lCo.push(h); else yield h;
        }
        if (lCo) yield* lCo.flush();
        for (const s of liveSnap.spatial || []) if (s?.text) {
            const st = s.startAt ?? s.at ?? 0, en = s.endAt ?? s.at ?? st;
            yield { text: s.text, spans: s.spans?.length ? s.spans : undefined, startAt: st, at: s.at || st, endAt: Math.max(st, en), alt: true, op: Number.MAX_SAFE_INTEGER - 1, line: s.line ?? 0, time: s.at || st };
        }
    }

    function* discover() {
        if (liveSnap) yield* liveSnapshotScreens();
        else if (pinot) yield* pinotScreens();
    }

    let scheduled = false;
    function batch() {
        if (done) return;
        const fresh = [];
        const batchSize = Math.min(16384, 512 + (matches.length >>> 5));
        for (let i = 0; i < batchSize; i++) {
            const next = scan.next();
            if (next.done) { done = true; break; }
            const r = next.value;
            if (!r?.text) continue;
            scanned++;
            refine(r, 0);
            stages[r.depth].push(r);
            if (visible(r)) fresh.push(r);
        }
        if (fresh.length) {
            fresh.sort(compare);
            if (!matches.length || compare(matches.at(-1), fresh[0]) <= 0) matches.push(...fresh);
            else if (compare(matches[0], fresh.at(-1)) >= 0) matches.unshift(...fresh);
            else matches = matches.concat(fresh).sort(compare);
        }
        if (done) reclaim();
        publish();
        if (!done && !scheduled) {
            scheduled = true;
            channel.port2.postMessage(0);
        }
    }
    channel.port1.onmessage = () => { scheduled = false; batch(); };
    self.onmessage = ({ data: d }) => {
        generation = d.generation;
        if (d.sessionGen !== undefined) sessionGen = d.sessionGen;
        height = d.height;
        if (d.key || d.scope || d.query !== query) {
            issue = '';
            requestedLine = undefined;
        }
        if (d.source) {
            const { pinot: pinotB64, liveSnapshot } = d.source;
            if (liveSnapshot) {
                liveSnap = liveSnapshot;
                pinot = null;
            } else if (pinotB64 && typeof thPinotRecording === 'function') {
                pinot = new (thPinotRecording(fzstd.decompress))(decode(pinotB64));
                liveSnap = null;
            }
        }
        if (d.scope) {
            scope = d.scope;
            if (d.source && !scope.region && scope.center === scope.end) edge = 1;
            query = d.query;
            restart();
            return;
        }
        const i = selected(), key = d.key;
        let filter = false;
        if (key === 'Home' || key === 'End') edge = key === 'Home' ? -1 : 1;
        else if (typeof d.step === 'number') { edge = 0; target = matches[Math.max(0, Math.min(matches.length - 1, i + d.step))]; }
        else if (typeof d.seekRatio === 'number') { edge = 0; target = matches[Math.max(0, Math.min(matches.length - 1, Math.round(d.seekRatio * Math.max(0, matches.length - 1))))]; }
        else if (['ArrowDown', 'ArrowUp', 'PageUp', 'PageDown'].includes(key)) {
            edge = 0;
            const step = (key.endsWith('Up') ? -1 : 1) * (key.startsWith('Page') ? height : 1);
            target = matches[Math.max(0, Math.min(matches.length - 1, i + step))];
        } else if (key === 'goto') requestedLine = d.line;
        if (d.query !== query) {
            let common = 0;
            while (common < query.length && query.codePointAt(common) === d.query.codePointAt(common))
                common += query.codePointAt(common) > 0xffff ? 2 : 1;
            query = d.query;
            if (common < floor) {
                restart();
                return;
            }
            const buckets = stages.splice(common);
            while (stages.length <= query.length) stages.push([]);
            for (const bucket of buckets) for (const r of bucket) {
                refine(r, common);
                stages[r.depth].push(r);
            }
            if (done) reclaim();
            filter = true;
        }
        if (filter) matches = stages[query.length].filter(visible).sort(compare);
        publish();
    };
}
