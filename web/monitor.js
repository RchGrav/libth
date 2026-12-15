// One side drawing per case. Project the whole front (including both canvases)
// and the visible side about their shared seam. Dimensions use a 1000-unit face.
const cases = new Map();
function thMonitor(root, stage, frame, resize) {
    const $ = (s) => root.querySelector(s);
    const body = document.createElement('div');
    const shadow = document.createElement('div');
    const glass = document.createElement('div');
    body.dataset.case = shadow.dataset.shadow = glass.dataset.glass = '';
    stage.prepend(shadow, body);
    let model,
        yaw = 0,
        tilt = 0,
        zoom = 0,
        front,
        side,
        skin,
        pose,
        lastKey;
    const names = [...cases.keys()];
    let selected = names[0];
    const id = 'th' + Math.random().toString(36).slice(2);
    const gradient = (name, colors, horizontal = false) =>
        `<linearGradient id="${id + name}" x2="${+horizontal}" y2="${+!horizontal}">` +
        colors
            .split(' ')
            .map((v, i, a) => `<stop offset="${i / (a.length - 1)}" stop-color="#${v}"/>`)
            .join('') +
        '</linearGradient>';
    const paint = (c) => (c.startsWith('#') ? c : `url(#${id + c})`);
    const path = (d, c, stroke = 'none', w = 1) =>
        `<path d="${d}" fill="${c ? paint(c) : 'none'}" stroke="${stroke}" stroke-width="${w}"/>`;
    const rect = (x, y, w, h, r, c, s = 'none', n = 1) =>
        `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="${paint(c)}" stroke="${s}" stroke-width="${n}"/>`;
    const repeat = (n, fn) => Array.from({ length: n }, (_, i) => fn(i)).join('');
    const light = (x, y) =>
        `<circle data-led cx="${x}" cy="${y}" r="4" fill="#cffa72" stroke="#51613b" style="filter:drop-shadow(0 0 5px #c6ff56)"/>`;
    const control = (id, content, dial=false) =>
        `<g data-hw="${id}" role="${dial?'slider':'button'}" aria-label="${id}" tabindex="0">${content}</g>`;
    const key = (x, y, w, h, r = 4) =>
        rect(x - 1, y - 1, w + 2, h + 3, r + 1, '#302d2a', '#fff7') + rect(x, y, w, h, r, 'key');
    const vents = (x, y, n, h, step = 10) =>
        repeat(n, (i) => rect(x + i * step, y, step * 0.48, h, 2, '#151619', '#fff3', 1.3));
    const svg = (w, h, s) => `<svg aria-hidden="true" viewBox="0 0 ${w} ${h}" width="100%" height="100%">${s}</svg>`;
    const tools = { path, rect, repeat, light, key, vents, control };
    function show(name, profile, power) {
        const powered = power > 0.01,
            key = [name, profile].join();
        body.toggleAttribute('data-off',!powered);
        if (key === lastKey) return;
        lastKey = key;
        pose = null;
        model = cases.get(name);
        const spec = model && thMonitorSvg.lookup(profile);
        if (spec) {
            const [vx, vy, width, height] = spec.viewBox,
                [x, y, w, h] = spec.screen,
                k = 1000 / width;
            model = {
                ...model,
                x: (x - vx) * k,
                y: (y - vy) * k,
                w: w * k,
                h: h * k,
                height: height * k,
                r: 0,
                depth: 0,
            };
        }
        root.toggleAttribute('data-housing', !!model);
        shadow.hidden = body.hidden = !model;
        if (!model) {
            stage.prepend(frame);
            body.replaceChildren();
            return;
        }
        const { height: h, depth: d, x, y, w, h: gh, r, palette: p } = model;
        const defs =
            gradient('shell', p[0]) +
            gradient('wall', p[1], true) +
            gradient('key', p[2]) +
            gradient('rim', model.rim || '393833 726e65 b4b0a5 fbf7ee') +
            gradient('lip', '0c0c0c 212123 353638') +
            gradient('dial', '85847e fbfaf7 99988f 50504c', true);
        // A shallow bow across the long edges of the molded aperture.
        function outline(pad) {
            const l = x - pad,
                t = y - pad,
                b = y + gh + pad,
                a = x + w + pad,
                k = r + pad,
                bend = model.bow;
            return `M${l + k} ${t} Q500 ${t - bend} ${a - k} ${t} Q${a} ${t} ${a} ${t + k}
                Q${a + bend * 0.45} ${t + gh / 2} ${a} ${b - k} Q${a} ${b} ${a - k} ${b}
                Q500 ${b + bend} ${l + k} ${b} Q${l} ${b} ${l} ${b - k}
                Q${l - bend * 0.45} ${t + gh / 2} ${l} ${t + k} Q${l} ${t} ${l + k} ${t}Z`;
        }
        const face = spec
            ? '<svg width="1000" height="' +
              h +
              '" viewBox="' +
              spec.viewBox.join(' ') +
              '">' +
              (spec.render ? spec.render({ profile, powered, prefix: id }) : spec.svg) +
              '</svg>'
            : model.front(tools, profile) +
              path(outline(model.bevel + 2), 'rim', '#fff5', 2) +
              path(outline(model.bevel), 'rim', '#24231f88', 2) +
              path(outline(5), 'lip', '#090a0b', 2) +
              path(outline(1), '#080a0c');
        body.innerHTML =
            '<div>' + svg(1000, h, '<defs>' + defs + '</defs>' + face) + '</div>' + svg(d, h, model.side(tools));
        body.toggleAttribute('data-off', !powered);
        front = body.firstChild;
        side = body.lastChild;
        body.insertAdjacentHTML('beforeend', svg(1000, h, ''));
        skin = body.lastChild;
        skin.style.overflow = 'visible';
        front.firstChild.removeAttribute('aria-hidden');
        syncDials();
        front.append(glass);
        glass.append(frame);
        Object.assign(glass.style, {
            left: x / 10 + '%',
            top: (100 * y) / h + '%',
            width: w / 10 + '%',
            height: (100 * gh) / h + '%',
            borderRadius: `${(100 * r) / w}% / ${(100 * r) / gh}%`,
        });
        place();
    }
    function place() {
        if (!model) return;
        const signature = [stage.clientWidth, stage.clientHeight, zoom, yaw, tilt].join();
        if (pose?.signature === signature) return pose;
        const { height: h, depth: d, w, h: gh, y } = model;
        // Project cross-sections with the same matrix as the live face.
        // Each section gives depth, top, bottom, radius and optional half-width.
        const a=yaw*Math.PI/180, t=tilt*Math.PI/180, s=Math.sin(a), c=Math.cos(a);
        const dist=8000, st=Math.sin(t), ct=Math.cos(t);
        let l=Infinity,r=-l,u=l,v=-l;
        function project(x,y,z){
            y-=h/2;
            const depth=y*st-z*ct, k=dist/(dist+x*s-depth*c);
            x=k*(x*c+depth*s);
            y=k*(y*ct+z*st);
            l=Math.min(l,x);r=Math.max(r,x);u=Math.min(u,y);v=Math.max(v,y);
            return [+(500+x).toFixed(2),+(h/2+y).toFixed(2)];
        }
        const parts=['','','',''];
        let caps='';
        function section([z,top,bottom,R,w=500],off){
            const points=[];
            for(let i=0;i<20;i++){
                const b=(i-Math.floor(i/5))*Math.PI/8;
                const x=i<5||i>14?w-R:R-w;
                const y=i<10?bottom-R:top+R;
                points.push(project(off+x+R*Math.cos(b),y+R*Math.sin(b),z));
            }
            return points;
        }
        // Closed strips share the exact vertices at every bevel and join.
        function solid(rows,off=0){
            let prev;
            for(const row of rows){
                const next=section(row,off);
                if(!prev) caps+='M'+next.join('L')+'Z';
                if(prev) for(let i=0;i<20;i++){
                    const j=(i+1)%20,A=prev[i],B=prev[j],C=next[j],D=next[i];
                    if((B[0]-A[0])*(D[1]-A[1])>(B[1]-A[1])*(D[0]-A[0])) continue;
                    const band=Math.round(1.5+Math.sin((i+.5)*Math.PI/10)*1.49);
                    parts[band]+='M'+[A,B,C,D].join('L')+'Z';
                }
                prev=next;
            }
        }
        if(d){
            for(const [sections,x] of model.solids) solid(sections,x);
            const colors=model.palette[1].split(' ');
            colors[0]=model.palette[0].split(' ')[1];
            skin.innerHTML=path(caps,'#'+colors[2])+parts.map((d,i)=>d?path(d,'#'+colors[i],'#'+colors[i],.85):'').join('');
        }
        for(const x of [-500,500]) for(const y of [0,h])project(x,y,0);
        const fit=.935*Math.min(stage.clientWidth/(r-l),stage.clientHeight/(v-u));
        const close=.98*Math.min(stage.clientWidth/(w*c),stage.clientHeight/gh);
        const scale=fit+(close-fit)*zoom;
        const dx=-(l+r)*.5*(1-zoom), dy=-(u+v)*.5*(1-zoom)+(h/2-y-gh/2)*zoom;
        Object.assign(body.style,{
            width:scale*1000+'px',height:scale*h+'px',
            transform:`translate(-50%,-50%) translate(${dx*scale}px,${dy*scale}px)`,
        });
        const face=`perspective(${dist*scale}px) rotateY(${yaw}deg) rotateX(${tilt}deg)`;
        front.style.transform=face;
        Object.assign(side.style,{
            width:d/10+'%', left:'50%',
            transform:face+` translateX(${(s>0?-500:500)*scale}px) rotateY(90deg)`,
            visibility:d&&Math.abs(s)*dist>500?'visible':'hidden',
        });
        Object.assign(shadow.style,{
            width:(r-l)*scale+'px',left:`calc(50% + ${(dx+l)*scale}px)`,
            top:`calc(50% + ${scale*(v+dy-7)}px)`,
        });
        // Zoom changes magnification, never the line wrapping of the recording.
        return (pose = {
            signature,
            width: w * scale,
            height: gh * scale,
            fitW: w * fit,
            fitH: gh * fit,
            perspective: (w * 0.5 * s) / dist,
        });
    }
    let anim;
    function camera(z, a, duration = 0) {
        cancelAnimationFrame(anim);
        anim = 0;
        if (duration > 0 && Number.isFinite(duration) && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
            const start = performance.now(),
                z0 = zoom,
                a0 = yaw;
            const dz = Number.isFinite(z) ? Math.min(1, Math.max(0, z)) - z0 : 0;
            const da = Number.isFinite(a) ? Math.min(42, Math.max(-42, a)) - a0 : 0;
            const step = (now) => {
                const t = Math.min(1, Math.max(0, (now - start) / 1000 / duration)),
                    u = t * t * (3 - 2 * t);
                zoom = z0 + u * dz;
                yaw = a0 + u * da;
                if (t === 1) return camera(zoom, yaw);
                // Reuse the current raster during motion. Allocate once at rest.
                place();
                anim = requestAnimationFrame(step);
            };
            anim = requestAnimationFrame(step);
            return;
        }
        if (Number.isFinite(z)) zoom = Math.max(0, Math.min(1, z));
        if (Number.isFinite(a)) yaw = Math.max(-42, Math.min(42, a));
        $('[data-angle]').value = yaw;
        $('[data-zoom]').value = zoom;
        resize();
    }
    let drag;
    stage.addEventListener('pointerdown', (e) => {
        if (root.dataset.live || !model || e.button || root.hasAttribute('data-search') || !body.contains(e.target))
            return;
        if (e.target.closest('[data-hw]')) return;
        drag = [e.clientX, yaw, e.clientY, tilt, body.offsetWidth, body.offsetHeight];
    });
    stage.addEventListener('pointermove', (e) => {
        if (!drag || !(e.buttons & 1)) return;
        if (!stage.hasPointerCapture(e.pointerId)) {
            if (Math.hypot(e.clientX-drag[0],e.clientY-drag[2]) < 3) return;
            stage.setPointerCapture(e.pointerId);
        }
        tilt=Math.max(-12,Math.min(12,drag[3]-60*(e.clientY-drag[2])/drag[5]));
        camera(zoom, drag[1] + 140*(e.clientX-drag[0])/drag[4]);
    });
    stage.onpointerup =
        stage.onpointercancel =
        stage.onlostpointercapture =
            () => {
                drag = null;
            };
    $('[data-angle]').oninput = (e) => camera(zoom, +e.target.value);
    $('[data-zoom]').oninput = (e) => camera(+e.target.value, yaw);
    $('[data-home]').onclick = () => camera(0, 0, 0.36);
    $('[data-fit]').onclick = () => camera(1, 0, 0.36);
    const syncDials=thHardware(root,body);
    function layout(sw, sh, aspect, on, housing, profile, power = 1) {
        const useBody = on && housing && aspect !== 'fit-browser';
        show(useBody ? selected : null, profile, power);
        if (useBody) {
            const b = place();
            if (anim && b && frame.style.width)
                return { ...b, width: parseFloat(frame.style.width), height: parseFloat(frame.style.height) };
            return b;
        }
        const ratio = aspect === '16:9' ? 16 / 9 : 4 / 3,
            fixed = on && aspect !== 'fit-browser';
        const width = fixed ? Math.min(sw, sh * ratio) : sw,
            height = fixed ? width / ratio : sh;
        return { width, height, fitW: width, fitH: height };
    }
    return {
        camera,layout,syncDials,
        get tilt(){return tilt;},
        set tilt(v){tilt=Math.max(-12,Math.min(12,v));},
        names,
        select(name) {
            if (cases.has(name)) selected = name;
        },
        invalidate() {
            lastKey = null;
        },
        get view() {
            return selected;
        },
        get zoom() {
            return zoom;
        },
        get yaw() {
            return yaw;
        },
    };
}

// Keep the case and the original 2D canvas when WebGL is unavailable.
function thGlass(frame) {
    let params = thCrtProfiles.resolveProfile('classic'),
        on = false;
    return {
        get on() {
            return on;
        },
        getParams: () => ({ ...params }),
        setParams: (p) => {
            params = { ...params, ...p };
        },
        set(v) {
            on = v;
            frame.toggleAttribute('data-fallback', v);
        },
        screenUv: (x, y) => [x, y],
        setExternalHousing() {},
        draw() {},
        needsContinuousRender: () => false,
    };
}

// Events bubble from the player section so an embedded presentation can remap any control.
function thHardware(root,body) {
    const hw=e=>e.target.closest('[data-hw]');
    const emit=detail=>root.dispatchEvent(new CustomEvent('th:control',{detail,bubbles:true,cancelable:true}));
    const max=id=>id==='vsyncDrift'?1:2;
    function turn(el,value){
        const limit=max(el.dataset.hw);
        el.setAttribute('aria-valuemax',limit);
        el.setAttribute('aria-valuenow',value.toFixed(2));
        el.style.transform='rotate('+((value/limit-.5)*260)+'deg)';
    }
    function adjust(el,v) {
        const id=el.dataset.hw;
        const value=Math.max(0,Math.min(max(id),v));
        turn(el,value);
        if(emit({id,value})) root.thPlayer.setParams({[id]:value});
    }
    function press(el){
        const id=el.dataset.hw,api=root.thPlayer,s=api.getState();
        if(!emit({id})) return;
        switch(id){
        case 'power': api.setParams({power:s.crtParams.power>.5?0:1},.36); break;
        case 'brighter': case 'dimmer':
            api.setParams({brightness:Math.max(0,Math.min(2,s.crtParams.brightness+(id==='dimmer'?-.1:.1)))}); break;
        case 'play': s.playing?api.pause():api.play();break;
        case 'fit':api.setScene({zoom:s.zoom>=.99?0:1,duration:.35});break;
        case 'reset':api.setProfile(s.profile);break;
        case 'previous':case 'next':{
            const d=id==='next'?1:-1;
            if(api.getChapters().length>1) api.goToChapter(s.chapter+d);
            else {api.seek(s.elapsed+5*d);if(s.playing)api.play();}
        }}
    }
    let drag;
    body.addEventListener('pointerdown',e=>{
        const el=hw(e);
        if(!el||e.button||el.getAttribute("role")!=='slider')return;
        e.preventDefault();
        drag={el,x:e.clientX,y:e.clientY,v:+el.getAttribute('aria-valuenow')};
        el.setPointerCapture(e.pointerId);
    });
    body.addEventListener('pointermove',e=>{
        if(!drag)return;
        const {el,x,y,v}=drag;
        adjust(el,v+(e.clientX-x+y-e.clientY)*max(el.dataset.hw)/160);
    });
    body.addEventListener('lostpointercapture',()=>drag=null);
    body.onclick=e=>{const el=hw(e);if(el&&el.getAttribute("role")!=='slider')press(el);};
    body.onkeydown=e=>{
        const el=hw(e);
        if(!el)return;
        const id=el.dataset.hw;
        if(el.getAttribute("role")==='slider'&&e.key.startsWith('Arrow'))
            adjust(el,+el.getAttribute('aria-valuenow')+(['ArrowUp','ArrowRight'].includes(e.key)?.05:-.05));
        else if(e.key==='Enter'||e.key===' ')press(el);
        else return;
        e.preventDefault();e.stopPropagation();
    };
    let params={};
    return (p=params)=>{
        params=p;
        for(const el of body.querySelectorAll('[data-hw][role=slider]')){
            const value=p[el.dataset.hw];
            if(Number.isFinite(value)&&drag?.el!==el) turn(el,value);
        }
    };
}
