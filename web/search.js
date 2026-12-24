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
    let worker, region, open=false, query='', generation=0, sessionGen=0, page, exact, height=18, segment=0, pending;
    let numbers=false, stamp=0, zone=0, wrap=false, source=false, going=null;
    let mapping=[], box, resizeObs, lastListW=0;
    const rowRenderer=typeof thSearchRowRenderer==='function'?thSearchRowRenderer(state):null;

    // Browser-fitted Search overlay mounted on figure so LCD/CRT/zoom transforms never clip it.
    const host=stage.parentElement;
    const ui=document.createElement('div');
    ui.dataset.searchUi='';
    ui.hidden=true;
    ui.innerHTML=
        '<div data-search-info>'+
          '<span data-search-status></span>'+
          '<span data-search-hint></span>'+
          '<button type="button" data-search-whole hidden>Whole recording</button>'+
          '<button type="button" data-search-exbtn>Excluded (0)</button>'+
          '<button type="button" data-search-close>Close (Esc)</button>'+
        '</div>'+
        '<div data-search-bar>'+
          '<label for="th-q">Search:</label>'+
          '<input id="th-q" type="text" data-search-input placeholder="Type to search entire recording…" autocomplete="off" spellcheck="false">'+
          '<button type="button" data-search-top title="Jump to top (Home)">Top</button>'+
          '<button type="button" data-search-end title="Jump to bottom (End)">End</button>'+
          '<button type="button" data-search-clear>Clear</button>'+
          '<button type="button" data-search-go>Jump (Enter)</button>'+
        '</div>'+
        '<div data-search-body>'+
          '<div data-search-list tabindex="0" role="listbox" aria-label="Search results"></div>'+
          '<div data-search-scroll aria-hidden="true"><div data-search-thumb></div></div>'+
        '</div>'+
        '<div data-search-pop hidden role="dialog" aria-label="Excluded lines"></div>';
    host.append(ui);
    const $u=s=>ui.querySelector(s);
    const statusEl=$u('[data-search-status]'), hintEl=$u('[data-search-hint]');
    const wholeBtn=$u('[data-search-whole]'), exBtn=$u('[data-search-exbtn]'), closeBtn=$u('[data-search-close]');
    const inputEl=$u('[data-search-input]'), topBtn=$u('[data-search-top]'), endBtn=$u('[data-search-end]');
    const clearBtn=$u('[data-search-clear]'), goBtn=$u('[data-search-go]');
    const listEl=$u('[data-search-list]'), scrollEl=$u('[data-search-scroll]'), thumbEl=$u('[data-search-thumb]'), popEl=$u('[data-search-pop]');

    function measureHeight() {
        const h=listEl.clientHeight || Math.max(160,(host.clientHeight||480)-96);
        return Math.max(4,Math.floor(h/(rowRenderer?rowRenderer.rowHeight:18)));
    }
    if (typeof ResizeObserver==='function') {
        resizeObs=new ResizeObserver(()=>{
            if (!open || !worker) return;
            const next=measureHeight(), nextW=listEl.clientWidth||0;
            if (next!==height) {height=next;lastListW=nextW;send({});}
            else if (nextW!==lastListW) {lastListW=nextW;renderUi();}
        });
        resizeObs.observe(listEl);
    }

    function fmtTime(ns) {
        const now=scope(), s=Math.max(0,(ns-now.start)/1e9);
        const m=Math.floor(s/60), r=(s%60).toFixed(1).padStart(4,'0');
        return m+':'+r;
    }

    function reset(idx) {
        worker?.terminate();
        worker=region=page=exact=pending=going=box=null;
        open=quote=false;
        ui.hidden=true;
        popEl.hidden=true;
        button.lastChild.data='Find';
        query='';
        inputEl.value='';
        segment=idx;
        delete root.dataset.search;
        delete root.dataset.searchIssue;
    }
    function scope() {
        const {at,start,end,smooth}=state();
        return {center:Math.round(at*1e9),start:Math.round(start*1e9),end:Math.round(end*1e9),
            region,place:at,smooth,mouse:root.dataset.mouseReporting==='on'};
    }
    function send(data) {
        if (!worker) return;
        worker.postMessage({...data,height,sessionGen,generation:++generation,query:thFold(query)});
    }
    function begin(cell) {
        const snap=typeof state().liveSnapshot==='function'?state().liveSnapshot():null;
        const staleLive=snap && snap.sessionGen!==sessionGen;
        if (!worker || cell || staleLive) {
            reset(segment);
            region=cell;
            if (snap) sessionGen=snap.sessionGen;
            const url=URL.createObjectURL(new Blob([script,'\nthSearchWorker();})({});'],{type:'text/javascript'}));
            worker=new Worker(url);
            URL.revokeObjectURL(url);
            worker.onerror=e=>fail(Error(e.message));
            worker.onmessage=({data})=>{
                if (data.generation!==generation) return;
                if (data.sessionGen!==undefined && data.sessionGen!==sessionGen) return;
                page=data;
                if (pending && page.done) {
                    const next=pending;pending=null;
                    if (!page.issue) next();
                }
                renderUi();
                redraw();
            };
            const selector=root.querySelector('[data-th-seg]')?'[data-th-seg="'+segment+'"]':'';
            const chunks=Array.from(root.querySelectorAll('[data-th-chunk]'+selector),b=>[Number(b.dataset.thChunk),b.textContent]);
            const pinotEl=root.querySelector('[data-pinot-archive]');
            height=measureHeight();
            send({scope:scope(),source:snap?{liveSnapshot:snap}:{chunks,pinot:pinotEl?pinotEl.textContent:null}});
        }
        open=true;
        ui.hidden=false;
        popEl.hidden=true;
        button.lastChild.data='Close search';
        inputEl.value=query;
        inputEl.focus({preventScroll:true});
        try {inputEl.setSelectionRange(query.length,query.length);} catch {}
        renderUi();
        redraw();
    }
    function close() {
        open=quote=false;
        ui.hidden=true;
        popEl.hidden=true;
        button.lastChild.data='Find';
        pending=null;
        going=null;
        delete root.dataset.search;
        delete root.dataset.searchIssue;
        root.focus({preventScroll:true});
        redraw();
    }
    function togglePop(force) {
        popEl.hidden=force!==undefined?!force:!popEl.hidden;
        renderPop();
    }
    function renderPop() {
        if (popEl.hidden) return;
        const list=page?.excluded||[];
        popEl.replaceChildren();
        const hdr=document.createElement('header');
        const title=document.createElement('strong');
        title.textContent='Excluded lines ('+list.length+')';
        const xBtn=document.createElement('button');
        xBtn.type='button';xBtn.textContent='Close';xBtn.onclick=()=>togglePop(false);
        hdr.append(title,xBtn);
        popEl.append(hdr);
        if (!list.length) {
            const p=document.createElement('div');
            p.style.cssText='color:#9ea9b0;padding:8px 2px;font-size:12px';
            p.textContent='No excluded lines. Press Space or click a result row to exclude similar lines.';
            popEl.append(p);
            return;
        }
        for (let i=list.length-1;i>=0;i--) {
            const ex=list[i];
            const row=document.createElement('div');
            row.dataset.searchPopItem='';
            const sp=document.createElement('span');
            sp.textContent=ex.text;sp.title=ex.text;
            const rb=document.createElement('button');
            rb.type='button';rb.textContent='Restore ×';
            rb.onclick=()=>send({unexcludeId:ex.id});
            row.append(sp,rb);
            popEl.append(row);
        }
        const ftr=document.createElement('footer');
        const undoB=document.createElement('button');
        undoB.type='button';undoB.textContent='Undo last (Bksp)';
        undoB.onclick=()=>key('Ctrl-z');
        const allB=document.createElement('button');
        allB.type='button';allB.textContent='Restore all';
        allB.onclick=()=>{send({key:'unexclude-all'});togglePop(false);};
        ftr.append(undoB,allB);
        popEl.append(ftr);
    }
    function appendHighlighted(el, text, needle) {
        const offsets=[], folded=needle?thFold(text,offsets):'';
        const start=needle?folded.indexOf(needle):-1;
        if (start<0) {el.textContent=text;return;}
        const first=offsets[start], last=offsets[start+needle.length] ?? text.length;
        if (first>0) el.append(text.slice(0,first));
        const mark=document.createElement('mark');
        mark.textContent=text.slice(first,last);
        el.append(mark);
        if (last<text.length) el.append(text.slice(last));
    }
    function renderUi() {
        if (!open) return;
        const absent=region && page?.done && !page?.bounds;
        const curPos=page?.count ? ((page.first||0)+(page.index||0)+1)+' / '+page.count+' matches' : 'No matches';
        const status=pending?'Seeking':!page?.done||page.generation!==generation?'Searching…':
            absent?'No region':curPos;
        const issue=page?.generation===generation && page.done && !absent && page.issue;
        statusEl.textContent=(region?'Region · ':'Whole recording · ')+status+(issue?' · '+issue:'');
        const inList=document.activeElement===listEl;
        hintEl.textContent=inList
            ?'↑↓/PgUp/PgDn/Home/End move · Space exclude · Bksp undo · Enter/DblClick jump · Esc terminal'
            :'PgUp/PgDn/↑↓ browse · Tab results · Enter jump · Esc terminal';
        wholeBtn.hidden=!region;
        exBtn.textContent='Excluded ('+(page?.examples||0)+')';
        const total=page?.count||0;
        if (total<=height) {thumbEl.style.top='0%';thumbEl.style.height='100%';}
        else {
            const pctH=Math.max(6,Math.min(100,100*height/total));
            const pctT=(100-pctH)*Math.min(1,Math.max(0,(page.first||0)/Math.max(1,total-height)));
            thumbEl.style.height=pctH+'%';thumbEl.style.top=pctT+'%';
        }
        listEl.replaceChildren();
        const rows=page?.rows||[];
        if (!rows.length) {
            const empty=document.createElement('div');
            empty.dataset.searchEmpty='';
            empty.textContent=!page?.done?'Scanning entire recording…':'No matching lines.';
            listEl.append(empty);
        } else {
            const needle=thFold(query);
            const availW=Math.max(120,(listEl.clientWidth||(host.clientWidth||720))-152);
            for (let i=0;i<rows.length;i++) {
                const r=rows[i], sel=i===page.index;
                const el=document.createElement('div');
                el.dataset.searchRow='';
                el.setAttribute('role','option');
                el.setAttribute('aria-selected',String(sel));
                if (sel) el.dataset.selected='';
                if (wrap) el.dataset.wrap='';
                const ts=document.createElement('button');
                ts.type='button';ts.dataset.jump='';
                ts.textContent=fmtTime(r.at);
                ts.title='Jump to '+ts.textContent;
                ts.onclick=e=>{e.stopPropagation();exact=r;close();jump(playTime(r));};
                const txt=document.createElement('span');
                txt.dataset.searchText='';
                if (rowRenderer) rowRenderer.render(txt,r,needle,wrap,availW);
                else appendHighlighted(txt,r.text,needle);
                txt.title=r.text;
                txt.setAttribute('aria-label',r.text);
                const ex=document.createElement('span');
                ex.style.cssText='font-size:11px;color:#8fa0aa;align-self:center;padding:0 4px';
                ex.textContent=sel?'Hide':'';
                ex.title='Exclude similar lines (Space)';
                ex.onclick=e=>{e.stopPropagation();listEl.focus({preventScroll:true});key('Insert',r);};
                el.append(ts,txt,ex);
                el.onclick=()=>{listEl.focus({preventScroll:true});if(i!==page.index) send({step:i-page.index});};
                el.ondblclick=()=>{exact=r;close();jump(playTime(r));};
                listEl.append(el);
            }
        }
        renderPop();
    }

    function key(k,hit) {
        if (!open) {
            if (k!=='f') return false;
            begin();
            return true;
        }
        pending=null;
        if (k==='Ctrl-f' && region) {region=null;send({scope:scope()});renderUi();return true;}
        if (k==='Ctrl-v') {quote=true;return true;}
        if (quote && k===' ') {query+=' ';inputEl.value=query;k='literal';}
        quote=false;
        if (going!==null) {
            if (k==='Enter') {send({key:'goto',line:Number(going)});going=null;}
            else if (k==='Escape') going=null;
            else if (k==='Backspace') going=going.slice(0,-1);
            else if (/^[0-9]$/.test(k)) going+=k;
        } else if (k==='Enter') {
            if (page?.generation!==generation || (!page.done && !page.rows[page.index])) pending=keyEnter;
            else keyEnter();
        } else if (k==='Escape'||k==='Ctrl-c') {
            if (!popEl.hidden && k==='Escape') togglePop(false);
            else close();
        } else if (k==='Ctrl-g') going='';
        else if (k==='Ctrl-w') {wrap=!wrap;renderUi();}
        else if (k==='Ctrl-l') numbers=!numbers;
        else if (k==='Ctrl-y') source=!source;
        else if (k==='Ctrl-t') stamp=(stamp+1)%3;
        else if (k==='Ctrl-u') zone=(zone+1)%3;
        else {
            if (k==='Delete'||(k==='Backspace'&&!query)) k='Ctrl-z';
            else if (k==='Backspace') {query=Array.from(query).slice(0,-1).join('');inputEl.value=query;}
            else if (k==='Ctrl-r') {query='';inputEl.value='';}
            else if (Array.from(k).length===1) {query+=k;inputEl.value=query;}
            else if (!['literal','Insert','ArrowUp','ArrowDown','PageUp','PageDown','Home','End','Ctrl-z'].includes(k)) return false;
            send({key:k,hit});
        }
        redraw();
        return true;
    }
    function keyEnter() {
        const r=page?.rows[page.index];
        if (!r) return;
        exact=r;
        open=false;
        ui.hidden=true;
        popEl.hidden=true;
        button.lastChild.data='Find';
        delete root.dataset.search;
        delete root.dataset.searchIssue;
        root.focus({preventScroll:true});
        jump(playTime(r));
    }
    function playTime(r) {
        if (r.index===undefined) return r.at/1e9;
        const {rec}=state(), length=62500000;
        if (typeof rec?.enter!=='function') return r.at/1e9;
        const b=r.offset/length, beat=r.index+r.offset;
        rec.enter(r.index,Math.floor(b/3840));
        rec.to(b%3840,0,r.op);
        const fraction=rec.done/Math.max(1,rec.count(rec.marks.at(-1).pos));
        return (beat+Math.min(length-1,Math.ceil(length*fraction)))/1e9;
    }
    function action(c) {
        if (c.action==='search-open') begin(c.row===undefined?null:{y:c.row,x:c.col||0});
        else if (c.action==='search-close') close();
        else if (c.action==='search-type') {for (const ch of c.text||'') key(ch);}
        else if (c.action==='search-select') {pending=null;send({key:'goto',line:c.line});}
        else key(c.key===' '?'Insert':c.key);
    }
    wholeBtn.onclick=()=>{region=null;send({scope:scope()});inputEl.focus({preventScroll:true});};
    topBtn.onclick=()=>{listEl.focus({preventScroll:true});key('Home');};
    endBtn.onclick=()=>{listEl.focus({preventScroll:true});key('End');};
    exBtn.onclick=()=>togglePop();
    closeBtn.onclick=()=>close();
    clearBtn.onclick=()=>{query='';inputEl.value='';send({key:'literal'});inputEl.focus({preventScroll:true});};
    goBtn.onclick=()=>key('Enter');
    const scrubTo=e=>{const b=scrollEl.getBoundingClientRect();if(b.height>0) send({seekRatio:Math.max(0,Math.min(1,(e.clientY-b.top)/b.height))});};
    scrollEl.addEventListener('pointerdown',e=>{e.preventDefault();scrollEl.dataset.dragging='1';scrollEl.setPointerCapture(e.pointerId);listEl.focus({preventScroll:true});scrubTo(e);});
    scrollEl.addEventListener('pointermove',e=>{if(scrollEl.dataset.dragging) scrubTo(e);});
    scrollEl.onpointerup=scrollEl.onpointercancel=scrollEl.onlostpointercapture=()=>{delete scrollEl.dataset.dragging;};

    inputEl.addEventListener('input',()=>{
        query=inputEl.value;
        pending=null;
        send({key:'literal'});
        renderUi();
    });
    inputEl.addEventListener('focus',renderUi);
    inputEl.addEventListener('keydown',e=>{
        if (e.metaKey||e.altKey) return;
        const k=e.ctrlKey?'Ctrl-'+e.key.toLowerCase():e.key;
        if (k==='Tab') {e.preventDefault();listEl.focus({preventScroll:true});renderUi();return;}
        if ((k==='Home'||k==='End') && inputEl.value && !e.ctrlKey) return;
        if (k==='Ctrl-home') {e.preventDefault();e.stopPropagation();key('Home');return;}
        if (k==='Ctrl-end') {e.preventDefault();e.stopPropagation();key('End');return;}
        if (k==='Escape'||k==='Ctrl-c'||k==='Enter'||k==='Insert'||k==='Delete'||
            k==='ArrowUp'||k==='ArrowDown'||k==='PageUp'||k==='PageDown'||k==='Home'||k==='End'||
            k==='Ctrl-z'||k==='Ctrl-r'||k==='Ctrl-f'||k==='Ctrl-g'||k==='Ctrl-w'||(k==='Backspace'&&!inputEl.value)) {
            e.preventDefault();e.stopPropagation();
            key(k);
        }
    });
    listEl.addEventListener('focus',renderUi);
    ui.addEventListener('wheel',e=>{
        if (!open || popEl.contains(e.target)) return;
        e.preventDefault();e.stopPropagation();
        const step=(e.deltaY<0?-1:1)*Math.max(3,Math.round(Math.abs(e.deltaY)/24));
        send({step});
    },{passive:false});
    ui.addEventListener('keydown',e=>{
        if (!open || e.target===inputEl || e.target===listEl || e.metaKey || e.altKey) return;
        const k=e.ctrlKey?'Ctrl-'+e.key.toLowerCase():e.key;
        if (['Escape','Ctrl-c','PageUp','PageDown','Home','End','ArrowUp','ArrowDown'].includes(k)) {
            e.preventDefault();e.stopPropagation();key(k);
        }
    });
    listEl.addEventListener('keydown',e=>{
        if (e.metaKey||e.altKey) return;
        const k=e.ctrlKey?'Ctrl-'+e.key.toLowerCase():e.key;
        if (k==='Tab'||k==='/') {e.preventDefault();inputEl.focus({preventScroll:true});renderUi();return;}
        if (k===' '||k==='Insert') {e.preventDefault();e.stopPropagation();key('Insert');return;}
        if (k==='Backspace'||k==='Delete'||k==='Ctrl-z') {e.preventDefault();e.stopPropagation();key('Ctrl-z');return;}
        if (k==='j') {e.preventDefault();key('ArrowDown');return;}
        if (k==='k') {e.preventDefault();key('ArrowUp');return;}
        if (k==='e'||k==='Ctrl-e') {e.preventDefault();togglePop();return;}
        if (k==='Escape'||k==='Ctrl-c'||k==='Enter'||
            ['ArrowUp','ArrowDown','PageUp','PageDown','Home','End','Ctrl-f','Ctrl-w'].includes(k)) {
            e.preventDefault();e.stopPropagation();key(k);
        }
    });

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
        if(pos.x>=0&&pos.y>=0&&(!root.dataset.live||state().liveSnapshot?.())) begin(pos);
    });
    frame.addEventListener('click',()=>{if(!open) (root.querySelector?.('[data-pinot-ime]')||root).focus({preventScroll:true});});
    root.addEventListener('keydown',e=>{
        if (e.metaKey||e.altKey||e.target!==root) return;
        if (e.ctrlKey && e.key.toLowerCase()==='c' && window.getSelection()?.toString()) return;
        if (key(e.ctrlKey?'Ctrl-'+e.key.toLowerCase():e.key)) {
            e.preventDefault();e.stopImmediatePropagation();
        }
    },true);

    function show(rec,at,smooth) {
        if (!exact) {rec.show(at,smooth);return rec;}
        if (exact.index!==undefined && typeof rec?.enter==='function') {
            const b=exact.offset/62500000;
            rec.enter(exact.index,Math.floor(b/3840));
            rec.to(b%3840,0,exact.op);
            const scroll=rec.chunk(exact.index).scrolls.find(e=>e.offset===exact.offset &&
                e.move===exact.op && !e.screen && !e.top && e.k>0);
            if(scroll) {
                const up=Math.min(Math.floor(rec.f.rows/2),rec.f.rows-scroll.k);
                const context=thHistory(rec);
                context.select(false);
                if(up>0 && context.wheel(0,0,up)) return context.view();
            }
        } else if (exact.live) rec.show(at,smooth);
        else rec.show(exact.time/1e9,false);
        if (rec?.f?.pinot && typeof thPinotFocusHit==='function') thPinotFocusHit(rec,exact);
        return rec;
    }
    function paint(src) {
        if (!open) return src;
        const now=scope();
        if (region && !exact && page?.done && page.generation===generation && page.center!==now.center)
            send({scope:now});
        const absent=region && !page?.bounds;
        const f={...src.f,s:src.f.s.slice(),flags:0}, glyphs=src.glyphs.slice();
        const cells=f.s[f.active]=f.s[f.active].map(a=>a.slice());
        const [top,left,bottom,right]=box=page?.bounds||[absent?f.rows-1:0,0,f.rows-1,f.cols-1];
        const status=pending?'Seeking':!page?.done||page.generation!==generation?'Searching':
            absent?'No region':page.count?'Ready':'No matches';
        const issue=page?.generation===generation && page.done && !absent && page.issue;
        if (issue) root.dataset.searchIssue=issue;
        else delete root.dataset.searchIssue;
        root.dataset.search=status;
        root.dataset.matches=String(page?.count||0);
        root.dataset.query=query;
        root.dataset.exclusions=String(page?.examples||0);
        root.dataset.retained=String(page?.retained||0);
        root.dataset.scans=String(page?.scans||0);
        root.dataset.prefixChars=String(page?.prefixChars||0);
        if (bottom>=f.rows || right>=f.cols) return src;
        mapping=[];
        function write(y,text) {
            let x=left;
            for (const {segment:g} of segments.segment(text)) {
                const w=/[\p{Extended_Pictographic}\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7a3\uf900-\ufaff\uff01-\uff60]/u.test(g)?2:1;
                if (x+w>right+1) break;
                const i=y*f.cols+x;
                cells[0][i]=glyphs.push(g)-1;
                cells[3][i]=w<<12;
                x+=w;
            }
        }
        let y=top;
        for (let i=0;i<page?.rows.length && y<bottom;i++) {
            const r=page.rows[i];
            mapping[y]=r;
            write(y++,r.text);
        }
        return {f,glyphs,all:true,rows:new Uint8Array(f.rows)};
    }
    function onLiveHistory() {
        if (!open || !worker || typeof state().liveSnapshot!=='function') return;
        const snap=state().liveSnapshot();
        if (!snap) return;
        sessionGen=snap.sessionGen;
        send({scope:scope(),source:{liveSnapshot:snap}});
    }
    return {reset,show,paint,action,onLiveHistory,exact:()=>exact,resume:()=>{exact=null;}};
}
