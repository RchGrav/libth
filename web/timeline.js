// Keep decoder time local to each recording. Seek, scrub and jog use the shared clock.
function thTimeline(root,head,go) {
    const heads=Array.from(root.querySelectorAll('[data-th-head]'),el=>JSON.parse(el.textContent));
    const list=heads.length>1?heads:head.segments||heads;
    let total=0, index=-1, standalone=false;
    const chapters=list.map(({from,to,name},i)=>{
        const start=total;
        total+=Math.max(0,to-from);
        return {name:name||'Chapter '+(i+1),start,end:total};
    });
    const menu=document.createElement('select');
    if (chapters.length>1 && !root.querySelector('[data-playback]').hidden) {
        menu.dataset.chapters='';
        menu.setAttribute('aria-label','Chapter');
        for (const [i,c] of chapters.entries()) menu.add(new Option(c.name,i));
        menu.onchange=()=>go(+menu.value);
        root.querySelector('[data-find]').before(menu);
    }
    return {
        total, chapters, list,
        get index(){return index;},
        get offset(){return standalone?0:chapters[index]?.start||0;},
        get single(){return standalone;},
        locate(t) {return Math.max(0,chapters.findLastIndex(c=>t>=c.start));},
        enter(i,single) {
            index=i;
            standalone=single;
            menu.value=i;
            menu.title=chapters[i].name;
        },
        notify() {
            root.dispatchEvent(new CustomEvent('th:chapter',{bubbles:true,detail:{index,...chapters[index]}}));
        }
    };
}

function thSegments(root,bytes) {
    const Recording=thRecording(fzstd.decompress), cache=new Map();
    return idx=>{
        if (!cache.has(idx)) {
            const blocks = new Map();
            const sel = idx === 0 && !root.querySelector('[data-th-seg]')
                ? '[data-th-chunk]' : `[data-th-chunk][data-th-seg="${idx}"]`;
            for (const b of root.querySelectorAll(sel)) blocks.set(Number(b.dataset.thChunk), b);
            const rec = blocks.size
                ? new Recording([...blocks.keys()].sort((a, b) => a - b), (s) => bytes(blocks.get(s).textContent))
                : null;
            const lineSel = idx === 0 && !root.querySelector('[data-th-seg]')
                ? '[data-th-lines]' : `[data-th-lines][data-th-seg="${idx}"]`;
            const lb = root.querySelector(lineSel);
            const ln = lb ? new (thLines())(lb.dataset.thLines === 'zstd' ? fzstd.decompress(bytes(lb.textContent)) : bytes(lb.textContent)) : null;
            cache.set(idx,{rec,ln});
            if (cache.size>2) cache.delete(cache.keys().next().value);
        }
        return cache.get(idx);
    };
}

    const thFonts = '"Iosevka Term", "DejaVu Sans Mono", "Cascadia Mono", Consolas, Menlo, ' +
        '"Liberation Mono", "Noto Sans Mono", "Symbols Nerd Font Mono", "Noto Sans Symbols 2", ' +
        '"Noto Color Emoji", "Apple Color Emoji", "Segoe UI Emoji", monospace';
function thColors(palette,cssColor){
    const colors = new Map();
    return function color(value, def) {
        if (value === 0) return def;
        if (value <= 256) return palette()[value - 1];
        let css = colors.get(value);
        if (!css) {
            if (colors.size > 4096) colors.clear();
            colors.set(value, css = cssColor(value - 257));
        }
        return css;
    }

}
// Four zero-size markers sample the actual CSS perspective transform. Invert
// the two linear equations of its homography for drags, wheel and searches.
function thPlane(frame,x,y) {
    frame._corners??=[[0,0],[1,0],[1,1],[0,1]].map(([u,v])=>{
        const i=document.createElement('i');
        i.style.cssText='position:absolute;pointer-events:none;width:0;height:0;left:'+100*u+'%;top:'+100*v+'%';
        frame.append(i);
        return i;
    });
    const [a,b,c,d]=frame._corners.map(i=>i.getBoundingClientRect());
    const X=b.x-c.x,Y=b.y-c.y,U=d.x-c.x,V=d.y-c.y;
    const k=a.x-b.x+c.x-d.x,l=a.y-b.y+c.y-d.y,det=X*V-Y*U;
    const p=(k*V-l*U)/det,q=(X*l-Y*k)/det;
    const m=b.x-a.x+p*(b.x-x),n=d.x-a.x+q*(d.x-x);
    const r=b.y-a.y+p*(b.y-y),s=d.y-a.y+q*(d.y-y);
    return [((x-a.x)*s-(y-a.y)*n)/(m*s-n*r),((y-a.y)*m-(x-a.x)*r)/(m*s-n*r)];
}
