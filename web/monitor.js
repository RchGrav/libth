// One side drawing per case. Project the whole front (including both canvases)
// and the visible side about their shared seam. Dimensions use a 1000-unit face.
const cases = new Map();
function thMonitor(root, stage, frame, lens, resize) {
    const $ = (s) => root.querySelector(s);
    const body = document.createElement('div');
    const glass = document.createElement('div');
    body.dataset.case = glass.dataset.glass = '';
    stage.prepend(body);
    let model,
        yaw = 0,
        tilt = 0,
        flat = 0,
        front,
        side,
        skin,
        base,
        floor,
        pose,
        shellKey,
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
    // The fixed socket catches the pointer even as the cap recedes.
    const key = (x, y, w, h, r = 4, mark = '') =>
        rect(x - 1, y - 1, w + 2, h + 2, r + 1, 'socket', '#504e4855') +
        '<g>' + rect(x, y, w, h, r, 'key', '#443f3866') + mark + '</g>';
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
        shellKey = null;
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
        body.hidden = !model;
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
            gradient('socket', p[2].split(' ').reverse().join(' ')) +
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
        body.insertAdjacentHTML('beforeend',svg(1000,h,''));
        floor=body.lastChild;
        floor.style.overflow='visible';
        base=null;
        if(d && model.base){
            body.insertAdjacentHTML('beforeend',svg(1000,h,model.base(tools)));
            base=body.lastChild;
            base.dataset.base='';
            base.style.transformOrigin='center';
        }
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
        const zScale = lens?.baseScale || 1;
        const f = Math.max(0, Math.min(1, flat));
        const sw = stage.clientWidth, sh = stage.clientHeight;
        const signature = [sw, sh, yaw, tilt, zScale.toFixed(4), f.toFixed(4)].join();
        if (pose?.signature === signature) return pose;
        const { height: h, depth: d, x, y, w, h: gh, r } = model;
        // The Classic shell pivots on its cradle. The viewer orbits the
        // entire assembly after the stop, or immediately on rigid cases.
        const mount=base?Math.max(-4,Math.min(8,tilt)):0;
        const excess=tilt-mount;
        // Ease toward desk height. The eye must stay above the floor.
        const pitch=excess>0?2*excess/(2+excess):excess*(model.gain||1);
        const rad=Math.PI/180, s=Math.sin(yaw*rad), c=Math.cos(yaw*rad);
        const st=Math.sin(pitch*rad), ct=Math.cos(pitch*rad);
        const sm=Math.sin(mount*rad), cm=Math.cos(mount*rad);
        const pivot=base?255:d/2, hinge=814-h/2, dist=8000;
        // This is also the CSS matrix used for interactive SVG and glass.
        function project(px,py,pz,moving=false){
            py-=h/2;
            pz=pivot-pz;
            if(moving&&mount){
                const dy=py-hinge;
                py=hinge+dy*cm-pz*sm;
                pz=dy*sm+pz*cm;
            }
            const depth=pz*c-px*s, camZ=dist+pivot-py*st-depth*ct, k=dist/camZ;
            const out=[+(500+k*(px*c+pz*s)).toFixed(2),+(h/2+k*(py*ct-depth*st)).toFixed(2)];
            out.z=camZ;
            return out;
        }
        // Subdivide long flat edges so global Painter's sort never misorders wide quads.
        const EDGE_SUB = 5;
        function section([z,top,bottom,R,hw=500],off,moving){
            const raw=[], pts=[];
            for(let i=0;i<20;i++){
                const b=(i-Math.floor(i/5))*Math.PI/8;
                const cx=i<5||i>14?hw-R:R-hw;
                const cy=i<10?bottom-R:top+R;
                raw.push([off+cx+R*Math.cos(b),cy+R*Math.sin(b)]);
            }
            for(let i=0;i<20;i++){
                const a=raw[i], b=raw[(i+1)%20], isFlat=(i%5===4);
                const segN=isFlat?EDGE_SUB:1;
                const nx=b[1]-a[1], ny=-(b[0]-a[0]);
                const band=Math.round(1.5+Math.sin(Math.atan2(ny,nx))*1.49);
                for(let sub=0;sub<segN;sub++){
                    const t=sub/segN;
                    const ux=a[0]+(b[0]-a[0])*t, uy=a[1]+(b[1]-a[1])*t;
                    const pt=project(ux,uy,z,moving);
                    pt.b=band;
                    pt.isBot=(i===4);
                    pts.push(pt);
                }
            }
            return pts;
        }
        function polyPath(verts){ return 'M'+verts.join('L')+'Z'; }
        function faceArea(verts){
            let sum=0;
            for(let i=0,n=verts.length;i<n;i++){
                const a=verts[i], b=verts[(i+1)%n];
                sum+=(b[0]-a[0])*(b[1]+a[1]);
            }
            return sum;
        }
        // Collect all front-facing quads and caps across every slice, then sort globally back-to-front.
        let quads, contact='';
        function solid(rows,off=0,moving=false){
            const sections=rows.map(row=>section(row,off,moving));
            if(!sections.length) return;
            const n=sections[0].length;
            for(let k=0;k<sections.length-1;k++){
                if(rows[k+1][2]===model.ground){
                    const prev=sections[k], next=sections[k+1];
                    for(let i=0;i<n;i++){
                        if(!prev[i].isBot) continue;
                        const j=(i+1)%n;
                        contact+='M'+[prev[i],prev[j],next[j],next[i]].join('L')+'Z';
                    }
                }
            }
            const cap0=sections[0];
            if(faceArea(cap0)<0){
                let z0=0; for(const p of cap0) z0+=p.z;
                quads.push({band:2,z:z0/n,d:polyPath(cap0)});
            }
            const capN=sections[sections.length-1];
            if(faceArea(capN)>0){
                let zN=0; for(const p of capN) zN+=p.z;
                quads.push({band:2,z:zN/n,d:polyPath(capN.slice().reverse())});
            }
            for(let k=0;k<sections.length-1;k++){
                const prev=sections[k], next=sections[k+1];
                for(let i=0;i<n;i++){
                    const j=(i+1)%n, A=prev[i], B=prev[j], C=next[j], D=next[i];
                    if((B[0]-A[0])*(D[1]-A[1])>(B[1]-A[1])*(D[0]-A[0])) continue;
                    quads.push({band:A.b,z:(A.z+B.z+C.z+D.z)*0.25,d:'M'+[A,B,C,D].join('L')+'Z'});
                }
            }
        }
        function shell(solids,moving,isSupports=false){
            quads=[];
            const ordered=solids.length<=1?solids:solids.slice().sort((itemA,itemB)=>{
                const [rA,xA=0]=itemA, [rB,xB=0]=itemB;
                if(isSupports){
                    const topA=Math.min(rA[0][1],rA[rA.length-1][1]), botA=Math.max(rA[0][2],rA[rA.length-1][2]);
                    const topB=Math.min(rB[0][1],rB[rB.length-1][1]), botB=Math.max(rB[0][2],rB[rB.length-1][2]);
                    if(botA<=topB+2 || botB<=topA+2){
                        const seamY=botA<=topB+2?topB:topA;
                        const viewFromAbove=project(0,seamY,0,moving)[1]<project(0,seamY,Math.max(1,d*0.5),moving)[1];
                        return viewFromAbove?topB-topA:topA-topB;
                    }
                }
                const zA=project(xA,(rA[0][1]+rA[0][2]+rA[rA.length-1][1]+rA[rA.length-1][2])/4,(rA[0][0]+rA[rA.length-1][0])/2,moving).z;
                const zB=project(xB,(rB[0][1]+rB[0][2]+rB[rB.length-1][1]+rB[rB.length-1][2])/4,(rB[0][0]+rB[rB.length-1][0])/2,moving).z;
                return zB-zA;
            });
            const colors=model.palette[1].split(' ');
            colors[0]=model.palette[0].split(' ')[1];
            let svgOut='';
            for(const [rows,ox] of ordered){
                quads=[];
                solid(rows,ox,moving);
                quads.sort((a,b)=>b.z-a.z);
                const runs=[];
                for(const q of quads){
                    const last=runs[runs.length-1];
                    if(last&&last.band===q.band) last.d+=q.d;
                    else runs.push({band:q.band,d:q.d});
                }
                svgOut+=runs.map(rn=>path(rn.d,'#'+colors[rn.band],'#'+colors[rn.band],.85)).join('');
            }
            return svgOut;
        }
        const curShellKey=[yaw.toFixed(2),tilt.toFixed(2)].join();
        if(d && shellKey!==curShellKey){
            shellKey=curShellKey;
            const supports=shell(model.supports,false,true);
            floor.innerHTML='<g data-shadow>'+path(contact,'#000a','#000a',26)+path(contact,'#000','#000',6)+'</g>'+supports;
            skin.innerHTML=shell(model.solids,true,false);
        }
        // Keep the lens and orbit center fixed while scaling homogeneously by baseScale
        // so browsers never downsample a 3D perspective RenderSurface when zooming in.
        const fitScale=.92*Math.min(sw/1100,sh/(h+45));
        const caseScale=fitScale*zScale;
        const bw=caseScale*1000+(sw*zScale-caseScale*1000)*f;
        const bh=caseScale*h+(sh*zScale-caseScale*h)*f;
        Object.assign(body.style,{
            width:bw+'px',height:bh+'px',transform:'translate(-50%,-50%)',
        });
        Object.assign(glass.style,{
            left:(x/10)*(1-f)+'%',
            top:(100*y/h)*(1-f)+'%',
            width:(w/10+(100-w/10)*f)+'%',
            height:(100*gh/h+(100-100*gh/h)*f)+'%',
            borderRadius:f>0.99?'0':`${(100*r/w)*(1-f)}% / ${(100*r/gh)*(1-f)}%`,
        });
        const op=Math.max(0,1-f*1.15);
        front.firstChild.style.opacity=side.style.opacity=floor.style.opacity=skin.style.opacity=op;
        if(base) base.style.opacity=op;
        if(yaw===0 && pitch===0 && mount===0){
            front.style.transform='';
            if(base) base.style.transform='';
            side.style.visibility='hidden';
        } else {
            const view=`perspective(${dist*caseScale}px) translateZ(${-pivot*caseScale}px) rotateX(${pitch}deg) rotateY(${yaw}deg)`;
            const depth=` translateZ(${pivot*caseScale}px)`;
            if(base) base.style.transform=view+depth;
            const face=view+(mount?` translateY(${hinge*caseScale}px) rotateX(${mount}deg) translateY(${-hinge*caseScale}px)`:'')+depth;
            front.style.transform=face;
            Object.assign(side.style,{
                width:d/10+'%', left:'50%',
                transform:face+` translateX(${(s>0?-500:500)*caseScale}px) rotateY(90deg)`,
                visibility:d&&Math.abs(s)*(dist+pivot)*ct>500?'visible':'hidden',
            });
        }
        // Zoom changes magnification, never the line wrapping of the recording.
        return (pose = {
            signature,
            width: bw * ((w / 1000) + (1 - w / 1000) * f),
            height: bh * ((gh / h) + (1 - gh / h) * f),
            fitW: w * fitScale,
            fitH: gh * fitScale,
            zScale,
            perspective: (w * 0.5 * s) / dist,
        });
    }
    let anim, morphAnim;
    function morph(fromFlat = 1, toFlat = 0, duration = 1.05) {
        cancelAnimationFrame(morphAnim);
        morphAnim = 0;
        const reduced = typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
        if (!(duration > 0) || !Number.isFinite(duration) || reduced) {
            flat = toFlat;
            resize();
            return;
        }
        const start = performance.now();
        flat = fromFlat;
        const step = (now) => {
            const t = Math.min(1, Math.max(0, (now - start) / (1000 * duration)));
            const u = t * t * (3 - 2 * t);
            flat = fromFlat + (toFlat - fromFlat) * u;
            if (t === 1) { morphAnim = 0; flat = toFlat; resize(); return; }
            place();
            morphAnim = requestAnimationFrame(step);
        };
        place();
        morphAnim = requestAnimationFrame(step);
    }
    function camera(a, duration = 0, pitch) {
        cancelAnimationFrame(anim);
        anim = 0;
        if (duration > 0 && Number.isFinite(duration) && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
            const start = performance.now(),
                a0 = yaw, t0=tilt;
            const dt=Number.isFinite(pitch)?Math.max(-12,Math.min(12,pitch))-t0:0;
            const da = Number.isFinite(a) ? Math.min(42, Math.max(-42, a)) - a0 : 0;
            const step = (now) => {
                const t = Math.min(1, Math.max(0, (now - start) / 1000 / duration)),
                    u = t * t * (3 - 2 * t);
                yaw = a0 + u * da;
                tilt = t0 + u * dt;
                if (t === 1) return camera(yaw);
                // Reuse the current raster during motion. Allocate once at rest.
                place();
                anim = requestAnimationFrame(step);
            };
            anim = requestAnimationFrame(step);
            return;
        }
        if (Number.isFinite(pitch)) tilt=Math.max(-12,Math.min(12,pitch));
        if (Number.isFinite(a)) yaw = Math.max(-42, Math.min(42, a));
        $('[data-angle]').value = yaw;
        resize();
    }
    let drag;
    stage.addEventListener('pointerdown', (e) => {
        if (!model || e.button || root.hasAttribute('data-search') || !body.contains(e.target))
            return;
        if (e.target.closest('[data-hw]')) return;
        // Let plain left-drags inside [data-frame] select terminal text; bezel drags orbit/tilt.
        if (e.target.closest('[data-frame]') && !e.altKey) return;
        e._thClaimed = true;
        drag = [e.clientX, yaw, e.clientY, tilt, body.offsetWidth*(lens.scale/(lens.baseScale||1)), body.offsetHeight*(lens.scale/(lens.baseScale||1))];
    });
    stage.addEventListener('pointermove', (e) => {
        if (!drag || !(e.buttons & 1)) return;
        if (!stage.hasPointerCapture(e.pointerId)) {
            if (Math.hypot(e.clientX-drag[0],e.clientY-drag[2]) < 3) return;
            stage.setPointerCapture(e.pointerId);
        }
        tilt=Math.max(-12,Math.min(12,drag[3]-60*(e.clientY-drag[2])/drag[5]));
        camera(drag[1] + 140*(e.clientX-drag[0])/drag[4]);
    });
    stage.onpointerup =
        stage.onpointercancel =
        stage.onlostpointercapture =
            () => {
                drag = null;
            };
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
        camera,morph,layout,syncDials,
        get tilt(){return tilt;},
        names,
        select(name) {
            if (cases.has(name)) selected = name;
        },
        invalidate() {
            lastKey = null;
            shellKey = null;
        },
        get view() {
            return selected;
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
        case 'fit': if (api.cycleZoom) api.cycleZoom(); else api.setScene({zoom:s.zoom?0:1,duration:.35}); break;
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
        if(el.getAttribute("role")==='button')return thButtonKey(e,press);
        if(!e.key.startsWith('Arrow'))return;
        adjust(el,+el.getAttribute('aria-valuenow')+(['ArrowUp','ArrowRight'].includes(e.key)?.05:-.05));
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
