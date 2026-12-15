// The worker reuses the page's decoders. Only compressed input and the
// current page of results cross the worker boundary.
function thSearch(root, stage, frame, state, redraw, jump, fail) {
    const script = document.currentScript.textContent.split('/* end worker */')[0];
    const button = root.querySelector('[data-find]');
    button.hidden = root.querySelector('[data-playback]').hidden;
    button.onclick = () => open ? close() : begin();
    const segments = new Intl.Segmenter(undefined,{granularity:'grapheme'});
    const meta=JSON.parse(root.querySelector('[data-th-head]').textContent);
    meta.segments??=Array.from(root.querySelectorAll('[data-th-head]'),n=>JSON.parse(n.textContent));
    let quote=false;
    let worker, region, open=false, query='', generation=0, page, exact, height, segment=0, pending;
    let numbers=false, stamp=0, zone=0, wrap=false, source=false, going=null;
    let mapping=[], box;
    function reset(idx) {
        worker?.terminate();
        worker=region=page=exact=pending=going=box=null;
        open=quote=false;
        button.lastChild.data='Find';
        query='';
        segment=idx;
        delete root.dataset.search;
        delete root.dataset.searchIssue;
    }
    function scope() {
        const {at,start,end,place,smooth}=state();
        return {center:Math.round(at*1e9),start:Math.round(start*1e9),end:Math.round(end*1e9),
            region,place:place.at,lines:place.lines,smooth,mouse:root.dataset.mouseReporting==='on'};
    }
    function send(data) {
        worker.postMessage({...data,height,generation:++generation,query:thFold(query)});
    }
    function begin(cell) {
        if (!worker || cell) {
            reset(segment);
            region=cell;
            const url=URL.createObjectURL(new Blob([script,'\nthSearchWorker();})({});'],{type:'text/javascript'}));
            worker=new Worker(url);
            URL.revokeObjectURL(url);
            worker.onerror=e=>fail(Error(e.message));
            worker.onmessage=({data})=>{
                if (data.generation!==generation) return;
                page=data;
                if (pending && page.done) {
                    const next=pending;pending=null;
                    if (!page.issue) next();
                }
                redraw();
            };
            const selector=root.querySelector('[data-th-seg]')?'[data-th-seg="'+segment+'"]':'';
            const chunks=Array.from(root.querySelectorAll('[data-th-chunk]'+selector),b=>[Number(b.dataset.thChunk),b.textContent]);
            const lb=root.querySelector('[data-th-lines]'+selector);
            height=Math.max(1,state().f.rows-1);
            send({scope:scope(),source:{chunks,block:lb?.textContent,compressed:lb?.dataset.thLines==='zstd'}});
        }
        open=true;
        button.lastChild.data='Close search';
        root.focus({preventScroll:true});
        redraw();
    }
    function close() {
        open=quote=false;
        button.lastChild.data='Find';
        pending=null;
        going=null;
        delete root.dataset.search;
        delete root.dataset.searchIssue;
        redraw();
    }
    function key(key,hit) {
        if (!open) {
            if (key!=='f') return false;
            begin();
            return true;
        }
        pending=null;
        if (key==='Ctrl-f' && region) {region=null;send({scope:scope()});return true;}
        if (key==='Ctrl-v') {quote=true;return true;}
        if (quote && key===' ') {query+=' ';key='literal';}
        quote=false;
        if (going!==null) {
            if (key==='Enter') {send({key:'goto',line:Number(going)});going=null;}
            else if (key==='Escape') going=null;
            else if (key==='Backspace') going=going.slice(0,-1);
            else if (/^[0-9]$/.test(key)) going+=key;
        } else if (key==='Enter') {
            if (page?.generation!==generation || (!page.done && !page.rows[page.index])) pending=keyEnter;
            else keyEnter();
        } else if (key==='Escape'||key==='Ctrl-c') close();
        else if (key==='Ctrl-g') going='';
        else if (key==='Ctrl-w') wrap=!wrap;
        else if (key==='Ctrl-l') numbers=!numbers;
        else if (key==='Ctrl-y') source=!source;
        else if (key==='Ctrl-t') stamp=(stamp+1)%3;
        else if (key==='Ctrl-u') zone=(zone+1)%3;
        else {
            if (key==='Delete'||(key==='Backspace'&&!query)) key='Ctrl-z';
            else if (key==='Backspace') query=Array.from(query).slice(0,-1).join('');
            else if (key==='Ctrl-r') query='';
            else if (Array.from(key).length===1) query+=key;
            else if (!['literal','Insert','ArrowUp','ArrowDown','PageUp','PageDown','Home','End','Ctrl-z'].includes(key)) return false;
            send({key,hit});
        }
        redraw();
        return true;
    }
    function keyEnter() {
        const r=page?.rows[page.index];
        if (!r) return;
        exact=r;
        open=false;
        button.lastChild.data='Find';
        delete root.dataset.search;
        delete root.dataset.searchIssue;
        jump(playTime(r));
    }
    function playTime(r) {
        const {lines,rec}=state(), length=62500000;
        let beat, fraction;
        if (r.logical) {
            beat=lines.beat(r.at);
            const start=lines.count(beat/1e9,true), end=lines.count(beat/1e9,false);
            fraction=(r.op-start)/Math.max(1,end-start);
        } else if (r.index!==undefined) {
            const b=r.offset/length;
            beat=r.index+r.offset;
            rec.enter(r.index,Math.floor(b/240));
            rec.to(b%240,0,r.op);
            fraction=rec.done/Math.max(1,rec.count(rec.marks.at(-1).pos));
        } else return r.at/1e9;
        const span=lines?.spans.findLast(s=>s[0]<=r.at);
        const a=Math.max(beat,span?.[0]??0),b=Math.min(beat+length,span?.[1]??Infinity);
        return (a<b?Math.min(b-1,a+Math.ceil((b-a)*fraction)):r.at)/1e9;
    }
    function action(c) {
        if (c.action==='search-open') begin(c.row===undefined?null:{y:c.row,x:c.col||0});
        else if (c.action==='search-close') close();
        else if (c.action==='search-type') {for (const ch of c.text||'') key(ch);}
        else if (c.action==='search-select') {pending=null;send({key:'goto',line:c.line});}
        else key(c.key===' '?'Insert':c.key);
    }
    function cell(e) {
        const f=state().f;
        if (typeof root._thCellAt==='function') {
            const p=root._thCellAt(e.clientX,e.clientY,f);
            return p?{x:p.col,y:p.row}:{x:-1,y:-1};
        }
        const b=frame.getBoundingClientRect();
        return {x:Math.floor((e.clientX-b.left)*f.cols/b.width),y:Math.floor((e.clientY-b.top)*f.rows/b.height)};
    }
    frame.addEventListener('contextmenu',e=>{
        const pos=cell(e);
        e.preventDefault();
        if(pos.x>=0&&pos.y>=0&&!root.dataset.live) begin(pos);
    });
    for (const type of ['click','wheel']) stage.addEventListener(type,e=>{
        if (!open || !box || e.ctrlKey) return;
        const {x,y}=cell(e), [top,left,bottom,right]=box;
        if (x<left||x>right||y<top||y>bottom) return;
        e.stopImmediatePropagation();
        e.preventDefault();
        if (type==='wheel') key(e.deltaY<0?'ArrowUp':'ArrowDown');
        else if (mapping[y] && page?.generation===generation) key('Insert',mapping[y]);
        root.focus({preventScroll:true});
    },{capture:true,passive:false});
    frame.addEventListener('click',()=>root.focus({preventScroll:true}));
    root.addEventListener('keydown',e=>{
        if (e.metaKey||e.altKey||e.target!==root) return;
        if (e.ctrlKey && e.key.toLowerCase()==='c' && window.getSelection()?.toString()) return;
        if (key(e.ctrlKey?'Ctrl-'+e.key.toLowerCase():e.key)) {
            e.preventDefault();e.stopImmediatePropagation();
        }
    },true);
    function show(src,lines,rec,at,smooth) {
        if (!exact) {src.show(at,smooth);return src;}
        if (exact.logical) {
            const anchor=lines.anchor;
            lines.anchor=null;
            lines.f=lines.layout(exact.op);
            lines.anchor=anchor;
            lines.shown=-1;lines.all=true;
            return lines;
        }
        if (exact.index!==undefined) {
            const b=exact.offset/62500000;
            rec.enter(exact.index,Math.floor(b/240));
            rec.to(b%240,0,exact.op);
        } else if (exact.live) rec.show(at,smooth);
        else rec.show(exact.time/1e9,false);
        return rec;
    }
    function paint(src) {
        if (!open) return src;
        const now=scope();
        if (region && !exact && page?.done && page.generation===generation && page.center!==now.center)
            send({scope:now});
        const absent=region && !now.lines && !page?.bounds;
        const f={...src.f,s:src.f.s.slice(),flags:0}, glyphs=src.glyphs.slice();
        const cells=f.s[f.active]=f.s[f.active].map(a=>a.slice());
        const [top,left,bottom,right]=box=page?.bounds||[absent?f.rows-1:0,0,f.rows-1,f.cols-1];
        if (bottom>=f.rows || right>=f.cols) return src;
        if (!absent && height!==Math.max(1,bottom-top)) {
            height=Math.max(1,bottom-top);
            send({});
        }
        mapping=[];
        function fill(y,selected) {
            const first=y*f.cols+left,end=y*f.cols+right+1;
            cells.forEach(a=>a.fill(0,first,end));
            cells[1].fill(selected?232:253,first,end);
            cells[2].fill(selected?25:235,first,end);
        }
        function write(y,text,item,selected) {
            let x=left;
            const offsets=[], needle=thFold(query);
            const start=needle&&item?thFold(item.text,offsets).indexOf(needle):-1;
            const base=item?text.length-item.text.length:0;
            const first=base+offsets[start], last=base+offsets[start+needle.length];
            for (const {segment:g,index} of segments.segment(text)) {
                const wide=/[\p{Extended_Pictographic}\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7a3\uf900-\ufaff\uff01-\uff60]/u.test(g);
                const w=wide?2:1;
                if (x+w>right+1) {
                    if (!wrap || y+1>=bottom || !item) break;
                    x=left;fill(++y,selected);mapping[y]=item;
                }
                const i=y*f.cols+x;
                cells[0][i]=glyphs.push(g)-1;
                cells[3][i]=w<<12;
                if (start>=0 && index>=first && index<last) cells[1][i]=223;
                x+=w;
            }
            return y;
        }
        for (let y=top;y<=bottom;y++) fill(y,false);
        let y=top;
        for (let i=wrap?page?.index:0;i<page?.rows.length && y<bottom;i++) {
            const r=page.rows[i],selected=i===page.index;
            let label=numbers?r.line+' ':'';
            if (stamp) {
                const t=(r.at-now.start)/1e9;
                const d=new Date(((meta.segments?.[segment]||meta).originMs||0)+r.at/1e6);
                if (!zone) d.setMinutes(d.getMinutes()-d.getTimezoneOffset());
                label+=(zone===2?t.toFixed(3)+'s':d.toISOString().slice(stamp===1?11:0,19).replace('T',' '))+' ';
            }
            if (source) label+=r.logical?'Line ':'Screen ';
            mapping[y]=r;
            fill(y,selected);
            y=write(y,label+r.text,r,selected)+1;
        }
        const status=pending?'Seeking':!page?.done||page.generation!==generation?'Searching':
            absent?'No region':page.count?'Ready':'No matches';
        const title=going!==null?'Line '+going:(region?'History ':'Find ')+query;
        let bar=absent?' '+status:' '+title+'  '+status;
        const issue=page?.generation===generation && page.done && !absent && page.issue;
        if (issue) bar=' '+issue;
        if (issue) root.dataset.searchIssue=issue;
        else delete root.dataset.searchIssue;
        const hints=absent?['Ctrl-F whole recording','Ctrl-C close']:
            ['Exclusions '+(page?.examples||0),'Ins hide','Del undo','Ctrl-C close','Enter seek'];
        for (const hint of hints) if (bar.length+2+hint.length<=right-left+1) bar+='  '+hint;
        write(bottom,bar);
        root.dataset.search=status;
        root.dataset.matches=String(page?.count||0);
        root.dataset.query=query;
        root.dataset.exclusions=String(page?.examples||0);
        root.dataset.retained=String(page?.retained||0);
        root.dataset.scans=String(page?.scans||0);
        root.dataset.prefixChars=String(page?.prefixChars||0);
        return {f,glyphs,logical:src===state().lines,all:true,rows:new Uint8Array(f.rows)};
    }
    return {reset,show,paint,action,exact:()=>exact,resume:()=>{exact=null;}};
}
