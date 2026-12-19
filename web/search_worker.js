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
    let rec, scope, scan, done, bounds, generation = 0, query = '', edge = 0;
    let stages = [[]], matches = [], target, examples = [], height = 20;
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
            for (const h of e) if (terms.has(h)) n++;
            return 40 * n >= 9 * (e.size + terms.size);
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
        postMessage({generation, done, issue, bounds, rows: matches.slice(first, first + height), index: index - first,
            count: matches.length, examples: examples.length, center: scope.center,
            retained: retained(), scans, prefixChars: Array.from(query.slice(0,floor)).length});
    }
    function physical(y, end = Infinity) {
        const f = rec.f, cells = f.s[f.active];
        let text = '', wide = false;
        if (y >= f.rows) return '';
        for (let x = 0; x < end && x < f.cols; x++) {
            const i = y*f.cols + x;
            const glyph = rec.glyphs[cells[0][i]];
            text += (cells[3][i]&32 ? '' : glyph) || (wide ? '' : ' ');
            wide = !!glyph && (cells[3][i] >> 12 & 3) === 2;
        }
        return text;
    }
    function row(y) {
        if (thWraps(rec.f,y-1)) return '';
        let text = '';
        do text += physical(y);
        while (thWraps(rec.f,y++) && y < rec.f.rows);
        return text.replace(/ +$/, '');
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
        let start=0, text='';
        for (let i=0;i<count;i++) {
            const entry=r.rows[i];
            let wrap;
            if (entry) {
                move(entry.e);
                text+=physical(entry.n,entry.end);
                wrap=entry.wrap;
            } else {
                if (i===r.rows.length) rec.show(scope.place,scope.smooth);
                const y=i-r.rows.length;
                text+=physical(y);
                wrap=thWraps(rec.f,y);
            }
            if (wrap && i+1<count) continue;
            const e=r.rows[start]?.e;
            const cut=e ? {at:Math.max(scope.start,e.at),op:e.move,index:e.index,offset:e.offset}
                        : {at:scope.center,op:Number.MAX_SAFE_INTEGER,live:true};
            yield {...cut,line:start+1,text:text.replace(/ +$/, '')};
            text='';
            start=i+1;
        }
    }
    function* screens() {
        if (!rec) return;
        const windows = [];
        for (let i=0; i<rec.starts.length; i++) {
            const start=rec.starts[i], end=Math.min(scope.end+1,rec.starts[i+1] ?? Infinity,start+3840*beat);
            for (let t=start; t<end; t+=32*beat)
                if (t+32*beat>scope.start) windows.push({start,t,end:Math.min(end,t+32*beat)});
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
            for (let time=t;time<end;time+=beat) {
                const at=Math.max(scope.start,time), last=Math.min(scope.end,time+beat-1);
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
                    for (const op of stops) {
                        const e={index:start,offset:time-start,move:op};
                        move(e);
                        const line=rec.f.row;
                        if(thWraps(finalFrame,line-1) || thWraps(finalFrame,line)) continue;
                        const text=row(line);
                        if (before[line]!==text) {
                            before[line]=text;
                            yield {text,at,op,line,index:start,offset:e.offset};
                        }
                    }
                }
                while (j<c.events.length && c.events[j].at<=time) {
                    const e=c.events[j++];
                    if (!e.k) continue;
                    move(e);
                    const first=e.k>0?e.top:e.bottom+1+e.k;
                    for (let y=first;y<first+Math.abs(e.k);y++) {
                        const text=row(y);
                        if (before[y]!==text) yield {text,at,op:e.move,line:y,index:start,offset:e.offset};
                    }
                    const old=before.slice();
                    for (let y=e.top;y<=e.bottom;y++)
                        before[y]=y+e.k>=e.top && y+e.k<=e.bottom ? old[y+e.k] : '';
                }
                rec.show(time/1e9,false);
                before.length=rec.f.rows;
                for (let line=0;line<rec.f.rows;line++) {
                    const text=row(line);
                    if (text!==before[line]) {
                        before[line]=text;
                        yield {text,at:last,op:Number.MAX_SAFE_INTEGER-1,line,time};
                    }
                }
                yield null;
            }
        }
    }
    function* discover() {
        if (scope.region) yield* region();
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
        height=d.height;
        if (d.key || d.scope || d.query!==query) {
            issue='';
            requestedLine=undefined;
        }
        if (d.source) {
            const {chunks}=d.source;
            if (chunks.length) {
                const map=new Map(chunks);
                rec=new (thRecording(fzstd.decompress))([...map.keys()].sort((a,b)=>a-b),k=>decode(map.get(k)));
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
        if (key==='Home'||key==='End') edge=key==='Home'?-1:1;
        else if (['ArrowDown','ArrowUp','PageUp','PageDown'].includes(key)) {
            edge=0;
            const step=(key.endsWith('Up')?-1:1)*(key.startsWith('Page')?height:1);
            target=matches[Math.max(0,Math.min(matches.length-1,i+step))];
        } else if (key==='Insert') {
            const item=d.hit||matches[i];
            if (item) {
                const terms=profile(item.text);
                if (!terms.size) issue='No words to exclude';
                else if (examples.length>=8) issue='Limit 8  Ctrl-Z undo';
                else {examples.push(terms);filter=true;target=item;edge=0;}
            } else issue='Match unavailable';
        } else if (key==='Ctrl-z') {
            if (!examples.length) issue='Nothing to undo';
            else {examples.pop();filter=true;}
        }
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
