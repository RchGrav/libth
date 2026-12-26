// Physical sizes are inches, distances are millimetres and angles are degrees.
// Only supported 16:9 pedestals pivot. The content has its own rotation.
function thLcd(root,stage,frame,source,lens,refresh) {
    const panels={
        ark:[55,16,9,1000,true], desktop:[27,16,9,0,true], gaming:[32,16,9,1500,true],
        panorama:[49,32,9,1000], oled:[49,32,9,1800], cinema:[57,32,9,1000],
        wide34:[34,21,9,1800], wide45:[45,21,9,800], dual:[28,16,18,0], standard:[21,4,3,0]
    };
    const names=Object.keys(panels),rad=Math.PI/180, clamp=(n,l,h)=>Math.max(l,Math.min(h,n));
    const $=s=>root.querySelector(s);
    const rig=document.createElement('div'),panel=document.createElement('div');
    rig.dataset.stand=panel.dataset.lcd='';
    const uid='post'+Math.random().toString(36).slice(2);
    // The foot and socket have fixed dimensions. The rail slides behind them.
    rig.innerHTML=`<i></i><svg viewBox="0 0 300 130">
        <defs><linearGradient id="${uid}" x2="0" y2="1"><stop stop-color="#111418"/><stop offset="1" stop-color="#383d41"/></linearGradient></defs>
        <path fill="#0a0c0d" d="M5 118h290v6q0 3-5 3H10q-5 0-5-3Z"/>
        <path fill="url(#${uid})" stroke="#4a5054" d="M34 86h232l29 32H5Z"/>
        <path fill="#101316" d="M104 88h92l6 9q-52 6-104 0Z"/>
        <path fill="#282d32" d="M110 1h80v94h-80Z"/>
        <path fill="#14171a" d="M110 1h7v94h-7Zm73 0h7v94h-7Z"/>
        <path stroke="#51575c" d="M117 2h66m-66 1v91M7 118h286"/>
    </svg>`;
    const key=(id,label,d)=>`<g data-hw="${id}" role="button" tabindex="0" aria-label="${label}"><rect x="-15" y="-10" width="30" height="20" rx="7" fill="url(#${uid})" stroke="#52595e"/><rect x="-18" y="-13" width="36" height="30" fill="transparent"/><g><rect x="-14" y="-9" width="28" height="18" rx="6" fill="url(#${uid}lip)"/><path d="${d}" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></g></g>`;
    panel.innerHTML=`<svg preserveAspectRatio="none"><path fill="#343a40" stroke="#535b62" stroke-width="1.5"/><path fill="#25292e" stroke="#505860" stroke-width="1.4" stroke-linejoin="round"/><path stroke-width="14" stroke="#101114" stroke-linejoin="round" fill="#16181a"/><path fill="none" stroke-width="1.4" stroke="#646a70"/>
        <defs><linearGradient id="${uid}lip" x2="0" y2="1"><stop stop-color="#3a4146"/><stop offset=".32" stop-color="#292e32"/><stop offset="1" stop-color="#101215"/></linearGradient></defs>
        <path fill="url(#${uid}lip)" stroke="#080a0c" stroke-width="2"/>
        ${key('pivot','Rotate display','M5 0a5 5 0 1 1-1-3M4-6v4H0')}
        ${key('power','Power','M-3-4a5 5 0 1 0 6 0M0-6v6')}
    </svg>`;
    stage.prepend(rig,panel);
    const svg=panel.firstChild,[pivot,power]=svg.querySelectorAll('[data-hw]');
    const screen=document.createElement('canvas'), tex=document.createElement('canvas');
    const ctx=screen.getContext('2d'), ink=tex.getContext('2d');
    screen.dataset.surface='';
    frame.append(screen);
    const config=document.createElement('div');
    config.dataset.geometry='';
    config.innerHTML='<label>Panel <select aria-label="LCD preset"></select></label><label>Mode <select><option>Transition</option><option>Auto</option><option>Manual</option></select></label>';
    const [preset,mode]=config.querySelectorAll('select');
    for(const [name,[d,x,y,r]] of Object.entries(panels)) preset.add(new Option(d+'″ '+x+':'+y+' · '+(r?r+'R':'flat'),name));
    $('[data-options]').prepend(config);
    let active=false, id='ark', aspect=1, state={pivot:0,content:0,tilt:0,height:80,angle:0,flat:0,radius:1000,power:1},
        rest=0,tween,transitionKey='',arc=0,eye,columns,top,span,cache='',turn=0,dim,drag;
    const inputs={};
    const ranges={radius:[0,3800,50],height:[25,400,1],tilt:[-20,20,1],pivot:[-90,90,1],content:[-90,90,90]};
    for(const [name,[min,max,step]] of Object.entries(ranges)){
        const label=document.createElement('label');
        label.innerHTML=name[0].toUpperCase()+name.slice(1)+' <input aria-label="'+name+'" type="range" min="'+min+'" max="'+max+'" step="'+step+'"><output></output>';
        config.append(label);
        const field=inputs[name]=label.querySelector('input');
        field.oninput=()=>manual({[name]:+field.value});
    }
    function sync(){
        const can=!!panels[id][4];
        rig.hidden=panel.hidden=config.hidden=!active;
        if(!active) return;
        config.hidden=!(Number(root.dataset.controls??127)&64);
        preset.value=id;
        inputs.pivot.parentElement.hidden=mode.options[0].hidden=!can;
        pivot.setAttribute('aria-label',can?'Rotate display':'Rotate content');
        for(const [k,field] of Object.entries(inputs)){
            field.value=state[k];
            field.nextSibling.value=k==='radius'?state[k]?Math.round(state[k])+'R':'Flat':Math.round(state[k])+(k==='height'?' mm':'°');
        }
        $('[data-angle]').value=state.angle;
        power.setAttribute('aria-pressed',String(!!state.power));
    }
    function manual(c){mode.value='Manual'; set(c);}
    function set(c={}){
        if(c.preset && !Object.hasOwn(panels,c.preset)) return false;
        cancelAnimationFrame(tween);
        if(c.preset){
            id=c.preset;
            rest=panels[id][4]&&Math.abs(c.pivot||0)>45?90:0;
            state.radius=panels[id][3];
            state.pivot=state.content=0;
        }
        if(c.mode){mode.value=namesMode(c.mode);transitionKey="";}
        if(!panels[id][4]&&mode.value==='Transition') mode.value='Manual';
        const a={...state},b={...a,flat:0};
        for(const [k,[lo,hi]] of Object.entries({...ranges,angle:[-42,42],flat:[0,1],power:[0,1]}))
            if(Number.isFinite(c[k])) b[k]=clamp(c[k],lo,hi);
        if(!panels[id][4]) b.pivot=0;
        if(b.radius) b.radius=Math.max(800,b.radius);
        const seconds=matchMedia('(prefers-reduced-motion: reduce)').matches?0:Number(c.duration)||0;
        const start=performance.now(), spinning=a.pivot!==b.pivot;
        function step(now){
            const t=seconds>0?clamp((now-start)/(seconds*1000),0,1):1;
            const ease=u=>u*u*(3-2*u);
            for(const k in b) state[k]=a[k]+(b[k]-a[k])*ease(t);
            if(spinning){
                if(c.rotate){
                    const lift=b.pivot?t/.24:(t-.76)/.24;
                    state.height=a.height+(b.height-a.height)*ease(clamp(lift,0,1));
                }
                if(c.rotate) state.pivot=a.pivot+(b.pivot-a.pivot)*ease(clamp((t-(b.pivot ? .24 : 0))/.76,0,1));
                // The driver switches orientation before the physical panel moves.
                if(c.rotate) state.content=b.content;
            }
            if(t===1) state=b;
            else tween=requestAnimationFrame(step);
            sync();refresh();
        }
        step(start);
        return true;
    }
    const namesMode=name=>['Transition','Auto','Manual'].find(s=>s.toLowerCase()===String(name).toLowerCase())||'Manual';
    function fit(next){
        aspect=next;
        if(!active||mode.value==='Manual') return;
        const key=[next,mode.value,id].join();
        if(key===transitionKey) return;
        transitionKey=key;
        if(mode.value==='Auto'){
            const candidates=['desktop','wide34','panorama','dual','standard'];
            const score=k=>Math.abs(Math.log(next*panels[k][2]/panels[k][1]));
            const best=next<.68?'ark':candidates.sort((a,b)=>score(a)-score(b))[0];
            const p=next<.68?90:0;
            if(best!==id||p!==state.pivot) set({preset:best,pivot:p,content:-p});
        }else if(panels[id][4]){
            const p=next<1?90:0;
            if(p!==state.pivot) set({pivot:p,content:-p,height:p?170:80,rotate:true,duration:1.45});
        }
    }
    mode.onchange=()=>{transitionKey='';if(mode.value==='Manual')set();else fit(aspect);};
    preset.onchange=()=>manual({preset:preset.value});
    function actuate(el) {
        const id=el.dataset.hw;
        if(!root.dispatchEvent(new CustomEvent('th:control',{cancelable:true,bubbles:true,detail:{id}}))) return;
        if(id==='power') set({power:state.power>.5?0:1,duration:.35});
        else if(panels[preset.value][4]) manual({pivot:state.pivot?0:90,duration:1.25});
        else manual({content:state.content?0:90});
    }
    for(const button of [power,pivot]){
        button.onclick=()=>actuate(button);
        button.onkeydown=e=>thButtonKey(e,actuate);
    }
    function show(v){
        if(v===active) return;
        active=v;
        painted='';
        root.toggleAttribute('data-lcd-on',v);
        if(v) {svg.after(frame);transitionKey='';}
        else {
            cancelAnimationFrame(tween);
            dim=null;
            stage.prepend(frame);
            frame.style.cssText='';
        }
        sync();
    }
    // The CSS plane is the chord between the two edges. Cast rays from
    // the eye in panel coordinates through the cylinder onto that plane.
    function strip(u,back=0){
        const t=(2*u-1)*arc;
        const depth=back+(arc?(Math.cos(t)-Math.cos(arc))/(2*Math.sin(arc)):0);
        const x=arc?Math.sin(t)/(2*Math.sin(arc)):u-.5;
        const k=eye.z/(eye.z+depth);
        return [.5+k*x+(1-k)*eye.x, (1-k)*eye.y, k];
    }
    function project(u,v){
        const a=turn*rad,x=(u-.5)*dim.width,y=(v-.5)*dim.height;
        const [sx,sy,k]=strip(.5+(x*Math.cos(a)-y*Math.sin(a))/dim.w);
        return [sx,sy+.5+k*(x*Math.sin(a)+y*Math.cos(a))/dim.h];
    }
    // Each visible column intersects the concave face once. Cache the
    // inverse for drawing and reuse it for search, wheel and live input.
    function column(x){
        if(!arc||x<0||x>1) return [x,0,1];
        // Positive root of the ray/circle intersection behind the chord.
        const q=x-.5,m=(q-eye.x)/eye.z,b=q*m+.5/Math.tan(arc),a=1+m*m;
        const d=(Math.sqrt(b*b+a*(.25-q*q))-b)/a;
        const u=.5+Math.asin(2*Math.sin(arc)*(q+m*d))/(2*arc);
        const k=eye.z/(eye.z+d);
        return [u,(1-k)*eye.y,k];
    }
    function invert(x,y){
        const [u,sy,k]=column(x);
        const a=turn*rad,dx=(u-.5)*dim.w,dy=(y-.5-sy)*dim.h/k;
        return [.5+(dx*Math.cos(a)+dy*Math.sin(a))/dim.width,.5+(dy*Math.cos(a)-dx*Math.sin(a))/dim.height];
    }
    function housing(w,h){
        const H=1000*h/w;
        svg.setAttribute('viewBox','0 0 1000 '+H);
        top=0;
        let bottom=1,sides='';
        const lip=[],size=clamp(800/w,1,2.2);
        function outline(back){
            const upper=[],lower=[];
            for(let i=0;i<=48;i++){
                const u=i/48,[x,y,k]=strip(u,back*(1+Math.sin(u*Math.PI)));
                const a=.5+y-k/2,b=a+k;
                if(!back){top=Math.min(top,a);bottom=Math.max(bottom,b);}
                const hi=[x*1000,a*H],lo=[x*1000,b*H];
                upper.push(hi);
                lower.push(lo);
                if(!back)lip.push(lo);
                if(back&&(i===0||i===48)){
                    const end=u*1000;
                    sides+='M'+[hi,lo,[end,H],[end,0]].join('L')+'Z';
                }
            }
            return 'M'+upper.concat(lower.reverse()).join('L')+'Z';
        }
        const face=outline(0);
        span=bottom-top;
        const [back,seam,rim,edge,,chin]=svg.children;
        back.setAttribute('d',outline(.034));
        seam.setAttribute('d',sides);
        rim.setAttribute('d',face);
        edge.setAttribute('d',face);
        screen.style.top=top*100+'%';
        screen.style.height=span*100+'%';
        // The lower rail and its switches follow the tangent of the screen.
        const rail=lip.map(([x,y])=>[x,y+28*size]);
        chin.setAttribute('d','M'+lip.concat(rail.reverse()).join('L')+'Z');
        const floor=x=>{const [,y,k]=column(x);return H*(.5+y+k/2);};
        for(const button of [power,pivot]){
            const x=1-size*(button===power ? .041 : .081),y=floor(x)+14*size;
            const slope=(floor(x+.01)-floor(x-.01))/20;
            button.setAttribute('transform',`matrix(${size} ${slope*size} 0 ${size} ${x*1000} ${y})`);
        }
        columns=null;
    }
    function layout(sw,sh){
        const [d,x,y]=panels[id];
        const mm=25.4*d*x/Math.hypot(x,y);
        const {radius:r,pivot:p,flat:z,angle,tilt,height}=state;
        arc=r?mm*(1-z)/(2*r):0;
        // Frame the preset once. Bending its glass changes only the chord.
        const half=panels[id][3]?mm/(2*panels[id][3]):0;
        const chord=a=>a?Math.sin(a)/a:1;
        const ar=x/y*chord(half);
        const a=angle*rad,t=tilt*rad,b=p*rad;
        // Only the automatic sequence reframes the shot during a pivot.
        if(mode.value!=='Manual') rest=p;
        const cos=Math.abs(Math.cos(rest*rad)),sin=Math.abs(Math.sin(rest*rad));
        const reserve=(140+35*sin)/mm+.085;
        const zScale=lens?.baseScale||1, swZ=sw*zScale, shZ=sh*zScale;
        const baseFw=.87*Math.min((ar>2 ? .88 : 1)*sw/(cos+sin/ar),sh/(sin+cos/ar+reserve));
        const fw=baseFw*zScale;
        const spanW=fw*chord(arc)/chord(half);
        const w=spanW+(swZ-spanW)*z,h=fw/ar+(shZ-fw/ar)*z;
        const unit=fw/mm, tall=fw*(sin+cos/ar);
        const floor=Math.min(.45*shZ,.5*(tall+fw*(.08+80/mm)));
        const center=(floor-tall/2-fw*.08-height*unit)*(1-z);
        // Rotate around the rear mounting plate, keeping its center on the post.
        const depth=Math.tan(arc/2)/2+.068, dist=3+depth;
        const X=-dist*Math.sin(a),Y=dist*Math.sin(t)*Math.cos(a);
        const tfm=(angle===0&&tilt===0)
            ? `translate(-50%,-50%) translateY(${center}px)${p?` rotateZ(${p}deg)`:''}`
            : `translate(-50%,-50%) translateY(${center}px) perspective(${w*3}px) translateZ(${-w*depth}px) rotateY(${angle}deg) rotateX(${tilt}deg) translateZ(${w*depth}px) rotateZ(${p}deg)`;
        Object.assign(panel.style,{width:w+'px',height:h+'px',transform:tfm});
        const key=[w,h,arc,angle,tilt,p].join();
        if(key!==cache){
            cache=key;
            eye={x:X*Math.cos(b)+Y*Math.sin(b),y:(Y*Math.cos(b)-X*Math.sin(b))*w/h,z:dist*Math.cos(a)*Math.cos(t)-depth};
            housing(w,h);
        }
        Object.assign(rig.style,{width:fw*.28+'px',height:floor-center+'px',top:`calc(50% + ${center}px)`,opacity:clamp(1-3*z,0,1)});
        turn=state.content;
        const sideways=Math.abs(turn)>45;
        const width=sideways?h:w,heightPx=sideways?w:h;
        return dim={w,h,unit,width,height:heightPx,fitW:sideways?baseFw/ar:baseFw,fitH:sideways?baseFw:baseFw/ar,zScale,lcd:true};
    }
    // The pointer has its own layer. Reprojecting every column for a
    // pointer-only frame can cost more than the entire frame budget.
    let painted='';
    function draw(cursor,visible,dirty){
        const s=source, sideways=Math.abs(turn)>45;
        const key=[cache,turn,s.width,s.height,visible&&cursor].join();
        screen.style.filter='brightness('+state.power+')';
        if(!dirty&&painted===key)return;
        painted=key;
        const w=sideways?s.height:s.width,h=sideways?s.width:s.height;
        if(!w||!h) return;
        if(tex.width!==w||tex.height!==h){tex.width=w;tex.height=h;}
        if(screen.width!==w)screen.width=w;
        if(screen.height!==Math.ceil(h*span))screen.height=Math.ceil(h*span);
        ink.save();ink.fillStyle='#000';ink.fillRect(0,0,w,h);
        ink.translate(w/2,h/2);ink.rotate(turn*rad);ink.translate(-s.width/2,-s.height/2);
        ink.drawImage(s,0,0);
        if(visible){
            ink.globalCompositeOperation='difference';
            ink.fillStyle='white';
            ink.fillRect(cursor[0]*s.width,cursor[1]*s.height,(cursor[2]-cursor[0])*s.width,(cursor[3]-cursor[1])*s.height);
        }
        ink.restore();
        ctx.clearRect(0,0,w,screen.height);
        if(!arc)ctx.drawImage(tex,0,0);
        else{
            if(columns?.length!==w) columns=Array.from({length:w},(_,i)=>column((i+.5)/w));
            const size=screen.height/span;
            for(let x=0;x<w;x++){
                const [u,y,k]=columns[x];
                ctx.drawImage(tex,clamp(u*w-.5,0,w-1),0,1,h,x,(.5+y-k/2-top)*size,1,k*size);
            }
        }
    }
    // Measure the initial gesture in panel coordinates, including portrait
    // pivot and perspective. Keep its axis locked until pointer release.
    function local(e){
        const [x,y]=thPlane(frame,e.clientX,e.clientY),[u,sy,k]=column(x);
        return [u,.5+(y-.5-sy)/k];
    }
    panel.onpointerdown=e=>{
        if(!e.isPrimary||e.button||e.target.closest('[data-hw]')||root.hasAttribute('data-search')) return;
        const [u,v]=local(e),side=Math.min(u,1-u),end=Math.min(v,1-v);
        const edge=Math.min(side,end)<.1;
        // Let plain left-drags inside the LCD screen select terminal text; edges pivot/angle/tilt.
        if(!edge && !e.altKey) return;
        const center=frame.querySelector('[data-hub]')||frame.appendChild(document.createElement('i'));
        center.dataset.hub='';
        center.style.cssText='position:absolute;left:50%;top:50%;pointer-events:none';
        const {x:cx,y:cy}=center.getBoundingClientRect();
        e._thClaimed = true;
        drag={cx,cy,x:e.clientX-cx,y:e.clientY-cy,u,v,side:side<end,edge,start:{...state},id:e.pointerId};
        panel.setPointerCapture(e.pointerId);
    };
    panel.onpointermove=e=>{
        if(!drag||drag.id!==e.pointerId)return;
        const {cx,cy,x,y,side,edge,start}=drag,dx=e.clientX-cx-x,dy=e.clientY-cy-y;
        if(!drag.kind){
            if(Math.hypot(dx,dy)<3)return;
            const [u,v]=local(e);
            const horizontal=Math.abs(u-drag.u)*dim.w>Math.abs(v-drag.v)*dim.h;
            const vertical=side!== (Math.abs(start.pivot)>45);
            drag.kind=!edge?'height':side!==horizontal&&panels[id][4]?'pivot':vertical?'angle':'tilt';
        }
        if(drag.kind==='pivot'){
            const delta=Math.atan2(x*dy-y*dx,x*(x+dx)+y*(y+dy))/rad;
            manual({pivot:start.pivot+delta});
        }else if(drag.kind==='height') manual({height:start.height-dy/(dim.unit*lens.scale)});
        else if(drag.kind==='angle') manual({angle:start.angle+dx*125/(dim.w*lens.scale)});
        else manual({tilt:start.tilt-dy*80/(dim.h*lens.scale)});
    };
    panel.onlostpointercapture=()=>drag=null;
    rig.onpointerdown=e=>{
        if(e.button||!e.isPrimary)return;
        e._thClaimed = true;
        const y=e.clientY,h=state.height;
        rig.setPointerCapture(e.pointerId);
        rig.onpointermove=e=>manual({height:h+(y-e.clientY)/(dim.unit*lens.scale)});
    };
    rig.onlostpointercapture=()=>rig.onpointermove=null;
    let pinch;
    const gap=([a,b])=>Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY);
    panel.addEventListener('touchstart',e=>{
        pinch=null;
        if(e.touches.length===2&&!root.dataset.live&&!root.hasAttribute('data-search')){
            drag=null;
            const [a,b]=e.touches;
            pinch={gap:gap(e.touches),zoom:lens.zoom,clientX:(a.clientX+b.clientX)/2,clientY:(a.clientY+b.clientY)/2};
        }
    });
    panel.addEventListener('touchmove',e=>{
        if(pinch&&e.touches.length===2) lens.set(pinch.zoom+Math.log2(gap(e.touches)/pinch.gap),0,pinch);
    });
    sync();
    return {show,set,layout,draw,project,invert,fit,get active(){return active;},
        info:()=>({...state,zoom:lens.zoom,preset:id,mode:mode.value,presets:names.slice()})};
}
