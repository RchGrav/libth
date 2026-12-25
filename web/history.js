function thFrameFlags(f) {
    const b=f.extra;
    return b?.length>=6 && !b[0] && b[1]===66 && b[2]===77 && b[3]===54 && b[4]===84 ? b[5] : null;
}
function thIsTerminal(f, ownsMouse) {
    const mode=thFrameFlags(f);
    return !f.active && (!!(mode&64) || (!ownsMouse && (mode===null || (!(mode&2) && !!(mode&32)))));
}
function thWraps(f,y) {
    const b=f.extra;
    if(y<0 || !thIsTerminal(f,false) || !(thFrameFlags(f)&128) || b.length<8) return false;
    const size=b[6]+256*b[7];
    return 8+size<=b.length && (y>>3)<size && !!(b[8+(y>>3)]&(1<<(y&7)));
}

// One terminal history. The anchor is a cut in the recording, so playback
// can proceed while the reader holds the bottom portion of an older frame.
function thHistory(rec) {
    const events = [], reader = new rec.constructor(rec.starts,rec.fetch,rec.endNs);
    let loaded=0, revision, terminal=false, rows=[], resized=false, anchor;
    let up=0, count=0, cache;
    function select(ownsMouse) {
        const f=rec.f;
        terminal=thIsTerminal(f,ownsMouse);
        if (!terminal) {revision=null; rows=[]; up=count=0; cache=null; return;}
        while (loaded<rec.starts.length && rec.starts[loaded]<=rec.index) {
            const index=rec.starts[loaded++];
            for(const ref of rec.chunk(index).scrolls) events.push({...ref,index,at:index+ref.offset});
        }
        const beat=rec.index+(rec.slice*3840+rec.marks.at(-1).beat)*62500000;
        let lo=0, hi=events.length;
        while(lo<hi) {
            const mid=Math.floor((lo+hi)/2), e=events[mid];
            const applied=e.move>=0x80000000 ? e.move-0x80000000<rec.rd.i : e.move<rec.ordinal;
            if(e.at<beat || (e.at===beat && applied)) lo=mid+1;
            else hi=mid;
        }
        if(revision===lo) return;
        revision=lo; cache=null;
        let start=lo, skip=0;
        while(start) {
            const e=events[start-1];
            if(!e.screen && !e.k && e.bottom===65535) {skip=e.top;break;}
            start--;
        }
        rows=[];resized=false;
        let prefix;
        for(let i=start;i<lo;i++) {
            const e=events[i];
            if(!e.screen && !e.k && e.bottom===65534) {
                resized=true;
                prefix ??= rows.length;
                resize(e,prefix);
            }
            if(e.screen || e.top || e.k<=0) continue;
            if(e.k>e.bottom+1) throw Error('Invalid terminal displacement');
            for(let n=0;n<e.k;n++) {
                if(skip>0) {skip--;continue;}
                rows.push({e,n,wrap:n<64 && !!(e.wraps & (1n<<BigInt(n)))});
            }
        }
        count=rows.length;
        up=0;
    }

    function mark() {
        const m=rec.marks.at(-1);
        return {index:rec.index,slice:rec.slice,beat:m.beat,ordinal:rec.ordinal,done:rec.done,
            part:rec.partial?(rec.done+0.5)/m.total:null};
    }
    function held(cols,height) {
        if(!anchor || anchor.cols!==cols || anchor.height!==height || anchor.length>rows.length) return false;
        const last=rows[anchor.length-1];
        if(last?.e!==anchor.last?.e || last?.n!==anchor.last?.n) return false;
        const now=mark();
        for(const key of ['index','slice','beat','ordinal','done']) {
            if(now[key]!==anchor[key]) return now[key]>anchor[key];
        }
        return true;
    }

    function wheel(y,x,delta) {
        if(!terminal) return false;
        const next=Math.max(0,Math.min(count,up+delta));
        if(next===up) return false;
        const {cols=rec.f.cols,height=rec.f.rows}=cache || {};
        if(!next) anchor=null;
        else if(!held(cols,height) || next<rows.length-anchor.length)
            anchor={...mark(),cols,height,length:rows.length,last:rows.at(-1),up:next};
        else anchor.up+=next-up;
        up=next;
        if(cache) cache.result=null;
        return true;
    }

    function project(history,length,tail,cols,reflow) {
        const live=tail.f;
        let previous=-1;
        function source(i) {
            if(i>=length) return [tail,i-length,thWraps(live,i-length)];
            const {e,n,wrap}=history[i], beat=e.offset/62500000, slice=Math.floor(beat/3840);
            if(previous<0 || i<previous || reader.index!==e.index || reader.slice!==slice ||
                (reader.inside && e.move<0x80000000) ||
                (e.move>=0x80000000 && reader.rd.i>e.move-0x80000000)) reader.enter(e.index,slice);
            reader.to(beat%3840,0,e.move);
            previous=i;
            return [reader,n,wrap];
        }
        let row=length+live.row,col=live.col,end=length+live.rows;
        const parts=[];
        if(reflow) {
            let y=0,x=0;
            end=0;
            for(let i=0;i<length+live.rows;i++) {
                const [s,from,wrap]=source(i), src=s.f.s[0], b=from*s.f.cols;
                const wide=j=>src[0][b+j] && (src[3][b+j]>>12&3)===2;
                let len=history[i]?.end ?? s.f.cols;
                if(!wrap) while(len && !src[0][b+len-1] && !src[2][b+len-1] && !(len>=2 && wide(len-2))) len--;
                const cursor=i===length+live.row;
                if(cursor && (live.flags&1)) len=Math.min(s.f.cols,Math.max(len,live.col+1));
                let start=0;
                do {
                    if(x===cols || (cols>1 && x+1===cols && start<len && wide(start))) {y++;x=0;}
                    let take=Math.min(len-start,cols-x);
                    if(take>1 && start+take<len && wide(start+take-1)) take--;
                    if(cursor && start<=live.col) {row=y;col=Math.min(cols-1,x+live.col-start);}
                    parts.push({i,start,take,y,x,wrap});
                    x+=take;start+=take;
                } while(start<len);
                if(i<length || len || cursor) end=y+1;
                if(!wrap) {y++;x=0;}
            }
        }
        return {source,row,col,parts,end};
    }

    // Include only the prefix hidden by this resize. Rows restored when
    // the pane grows are part of the new live frame and must appear once.
    function resize(e,prefix) {
        const prior=new rec.constructor(rec.starts,rec.fetch,rec.endNs);
        prior.enter(e.index,0);
        prior.to(e.offset/62500000,0,e.move);
        if(!thIsTerminal(prior.f,false)) return;
        const cols=Number(e.wraps);
        if(!e.top || !cols) throw Error('Empty viewport');
        const history=rows.slice(prefix);
        const {parts,end,row}=project(history,history.length,prior,cols,true);
        const hidden=Math.min(end-e.top,row);
        rows.length=prefix;
        for(let i=0;i<parts.length && parts[i].y<hidden;) {
            const first=parts[i++];
            let last=first;
            while(i<parts.length && parts[i].y<hidden && parts[i].i===first.i) last=parts[i++];
            const r={...(history[first.i] || {e,n:first.i-history.length,wrap:last.wrap})};
            if(parts[i]?.i===last.i) {
                r.wrap=true;
                r.end=last.start+last.take;
            }
            rows.push(r);
        }
    }

    function view(limit=Infinity,cols=rec.f.cols) {
        if(!terminal) return rec;
        const height=Number.isFinite(limit)?Math.max(1,limit):rec.f.rows;
        const cut=[rec.index,rec.slice,rec.rd.i,rec.done].join('/');
        if(cache?.cut===cut && cache.frame===rec.f && cache.result &&
           cache.cols===cols && cache.height===height) return cache.result;
        const pinned=held(cols,height);
        const length=pinned?anchor.length:rows.length;
        let tail=rec;
        if(pinned) {
            tail=new rec.constructor(rec.starts,rec.fetch,rec.endNs);
            tail.enter(anchor.index,anchor.slice);
            if(anchor.part===null) tail.to(anchor.beat,0,anchor.ordinal);
            else tail.to(anchor.beat,anchor.part);
        }
        const live=tail.f, reflow=cols!==live.cols || resized;
        const h=reflow?height:Math.min(height,live.rows);
        const {source,row,col,parts,end}=project(rows,length,tail,cols,reflow);
        let bottom=end;
        if(!reflow) {
            const src=live.s[0];
            while(bottom>length+h && bottom>row+1) {
                const y=bottom-length-1,b=y*cols,e=b+cols;
                if(thWraps(live,y) || src[0].subarray(b,e).some(Boolean) ||
                    src[2].subarray(b,e).some(Boolean)) break;
                bottom--;
            }
        }
        const max=Math.max(reflow?0:length,Math.min(row,bottom-h));
        const back=pinned?Math.min(anchor.up,max):0,top=max-back;
        count=max+rows.length-length;
        up=back+rows.length-length;
        cache={cut,frame:rec.f,cols,height};
        if(!reflow && !up && h===live.rows) return rec;
        const f={...live,cols,rows:h,row:Math.max(0,row-top),col,s:live.s.slice()};
        if(up || row<top || row>=top+h) f.flags=0;
        const dst=f.s[0]=live.s[0].map(a=>new a.constructor(cols*h));
        const glyphs=tail.glyphs.slice();
        function draw({i,start,take,y,x}) {
            const [src,from]=source(i), b=from*src.f.cols+start, d=(y-top)*cols+x;
            for(let l=0;l<dst.length;l++) dst[l].set(src.f.s[0][l].subarray(b,b+take),d);
            if(src!==tail) for(let j=d;j<d+take;j++)
                if(dst[0][j]>=96) dst[0][j]=glyphs.push(src.glyphs[dst[0][j]])-1;
        }
        if(reflow) {
            for(const p of parts) if(p.y>=top && p.y<top+h) draw(p);
        } else {
            for(let y=top;y<top+h;y++) draw({i:y,start:0,take:cols,y,x:0});
        }
        return cache.result={f,glyphs,all:true,rows:new Uint8Array(h),rowOffset:top-length};
    }
    return {select,view,wheel,terminal:()=>terminal,bar:()=>terminal?{count,up}:null,
        hit:()=>({top:0,left:0,right:rec.f.cols-1,bottom:rec.f.rows-1,rows})};
}

function thScrollBar(root) {
    const track = root.querySelector('[data-history-track]');
    if (track) track.hidden = true;
}

// The page defaults apply to files without per-frame metadata.
function thTerminalModes(root, meta, originalAgent, originalMouse, f) {
    const flags = meta && meta.length >= 6 && meta[0] === 0 && meta[1] === 66 &&
    meta[2] === 77 && meta[3] === 54 && meta[4] === 84 ? meta[5] : null;
    root.dataset.agentHarness = flags === null ? originalAgent : flags & 1 ? 'yes' : 'no';
    root.dataset.mouseReporting = flags === null
        ? (f?.pinot ? (((f.mouseMode || 0) & 7) ? 'on' : 'off') : originalMouse)
        : flags & 2 ? 'on' : 'off';
}

// The visible grid is the single source of coordinates for the viewer,
// script controls and the optional return channel.
function thSurface(stage, root, lens, current, render, fail) {
    function scrollAt(col,row,rows) {
        const [src,history]=current(), f=src?.f;
        if(!f||!history||![col,row,rows].every(Number.isInteger)||col<0||col>=f.cols||row<0||row>=f.rows) return false;
        if(!history.wheel(row,col,rows)) return false;
        render();
        return true;
    }
    const port=stage.parentElement;
    port.addEventListener('wheel',e=>{
        if(!e.deltaY||e.ctrlKey||e.defaultPrevented||root.dataset.live||root.hasAttribute('data-search')) return;
        e.preventDefault();
        try {
            const h=current()[1];
            if(h?.bar()?.count) return scrollAt(0,0,-Math.sign(e.deltaY)*3);
        }catch(error){fail(error);}
    },{passive:false});
    return {
        cellAt:(x,y)=>root._thCellAt(x,y),scrollAt,
        getViewport() {
            const [src,h]=current();
            return {rows:src?.f.rows,cols:src?.f.cols,count:0,up:0,...h?.bar()};
        },
        getRowText(row){
            const [src]=current(), f=src?.f;
            if(!f||!Number.isInteger(row)||row<0||row>=f.rows) return null;
            const cells=f.s[f.active];
            let text='',wide=false;
            for(let i=row*f.cols;i<(row+1)*f.cols;i++){
                text+=src.glyphs[cells[0][i]]||(wide?'':' ');
                wide=f.pinot ? !!(cells[3][i]&2048) : (cells[3][i]>>12&3)===2;
            }
            return text.trimEnd();
        }
    };
}
if (typeof module !== 'undefined') module.exports = thHistory;

// Pinot already indexes unwrapped lines. Use the same reader for wheel,
// script controls, and paint so viewport changes retain its line anchor.
function thPinotHistory(rec) {
    const terminal = () => !(rec.spFl & 1);
    const bar = () => {
        if (!terminal()) return null;
        const pinned = (rec.spFl & 2) !== 0;
        const total = (rec.f.rWrapped || 0) + (pinned ? 0 : rec.spH);
        const avail = pinned ? Math.max(0, rec.f.rows - rec.spH) : rec.f.rows;
        const count = Math.max(0, total - avail);
        return {count, up: Math.min(count, rec.scrollUp)};
    };
    return {
        terminal, bar, select() {},
        view(rows, cols) {
            if (terminal() && !rec.spH && rows && cols && (rec.wPlay !== cols || rec.hPlay !== rows))
                rec.resizeViewport(cols, rows);
            const pos = bar();
            if (pos && pos.up !== rec.scrollUp) {
                rec.scrollUp = pos.up;
                rec.compose();
            }
            return rec;
        },
        wheel(row, col, delta) {
            const pos = bar();
            if (!pos?.count) return false;
            const next = Math.max(0, Math.min(pos.count, pos.up + delta));
            if (next === pos.up) return false;
            rec.scrollUp = next;
            rec.compose();
            return true;
        },
    };
}
