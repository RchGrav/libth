// Physical sizes are inches, distances are millimetres and angles are degrees.
// Only supported 16:9 pedestals pivot. The content has its own rotation.
function thLcd(root,stage,frame,source,refresh) {
    const panels={
        ark:[55,16,9,1000,true], desktop:[27,16,9,0,true], gaming:[32,16,9,1500,true],
        panorama:[49,32,9,1000], oled:[49,32,9,1800], cinema:[57,32,9,1000],
        wide34:[34,21,9,1800], wide45:[45,21,9,800], dual:[28,16,18,0], standard:[21,4,3,0]
    };
    const names=Object.keys(panels),rad=Math.PI/180, clamp=(n,l,h)=>Math.max(l,Math.min(h,n));
    const $=s=>root.querySelector(s);
    const rig=document.createElement('div'),panel=document.createElement('div');
    rig.dataset.stand=panel.dataset.lcd='';
    rig.innerHTML='<svg viewBox="0 0 300 360" preserveAspectRatio="none"><defs><linearGradient id="post"><stop stop-color="#0e1013"/><stop offset=".14" stop-color="#42474c"/><stop offset=".94" stop-color="#24272b"/><stop offset="1" stop-color="#121416"/></linearGradient></defs><ellipse cx="150" cy="342" rx="149" ry="13" fill="#0007"/><path d="M60 312H240L285 341V348H15V341Z" fill="#111316"/><path d="M60 311H240L285 341H15Z" fill="#34383b" stroke="#575b5e"/><path d="M107 0H193V321L183 326H117L107 321Z" fill="url(#post)"/></svg>';
    const uid='post'+Math.random().toString(36).slice(2);
    rig.innerHTML=rig.innerHTML.replaceAll('post',uid);
    panel.innerHTML='<svg preserveAspectRatio="none"><path stroke="#101114" stroke-linejoin="round" fill="#16181a"/><path fill="none" stroke="#646a70"/></svg><button data-hw="power" aria-label="Power"></button><button data-hw="pivot" aria-label="Rotate display">↻</button><b hidden>ROTATE 90°</b>';
    stage.prepend(rig,panel);
    const [svg,power,pivot,osd]=panel.children;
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
    const option=document.createElement('label');
    option.innerHTML='OSD <input type="checkbox" aria-label="On-screen display" checked>';
    config.append(option);
    const cue=option.lastChild;
    cue.onchange=()=>{if(!cue.checked)osd.hidden=true;};
    let active=false, id='ark', aspect=1, state={pivot:0,content:0,tilt:0,height:80,angle:0,zoom:0,radius:1000,power:1},
        tween,transitionKey='',curve=0,ratio=16/9,cache='',turn=0,dim,drag;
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
        pivot.hidden=inputs.pivot.disabled=mode.options[0].disabled=!can;
        for(const [k,field] of Object.entries(inputs)){
            field.value=state[k];
            field.nextSibling.value=k==='radius'?state[k]?Math.round(state[k])+'R':'Flat':Math.round(state[k])+(k==='height'?' mm':'°');
        }
        $('[data-zoom]').value=state.zoom;
        $('[data-angle]').value=state.angle;
        power.setAttribute('aria-pressed',String(!!state.power));
    }
    function manual(c){mode.value='Manual'; set(c);}
    function set(c={}){
        if(c.preset && !Object.hasOwn(panels,c.preset)) return false;
        if(c.osd!==undefined){
            cue.checked=!!c.osd;
            cue.onchange();
            if(active&&Object.keys(c).every(k=>k==='osd'||k==='view')&&dim) return true;
        }
        cancelAnimationFrame(tween);
        osd.hidden=true;
        if(c.preset){
            id=c.preset;
            state.radius=panels[id][3];
            state.pivot=state.content=0;
        }
        if(c.mode){mode.value=namesMode(c.mode);transitionKey="";}
        if(!panels[id][4]&&mode.value==='Transition') mode.value='Manual';
        const a={...state},b={...a};
        for(const [k,[lo,hi]] of Object.entries({...ranges,angle:[-42,42],zoom:[0,1],power:[0,1]}))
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
                osd.hidden=!cue.checked||t===1||!state.power;
                if(c.rotate){
                    const lift=b.pivot?t/.24:(t-.76)/.24;
                    state.height=a.height+(b.height-a.height)*ease(clamp(lift,0,1));
                }
                state.pivot=a.pivot+(b.pivot-a.pivot)*ease(clamp((t-.24)/.76,0,1));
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
    mode.onchange=()=>{transitionKey='';fit(aspect);};
    preset.onchange=()=>manual({preset:preset.value});
    function actuate(e) {
        const id=e.currentTarget.dataset.hw;
        if(!root.dispatchEvent(new CustomEvent('th:control',{cancelable:true,bubbles:true,detail:{id}}))) return;
        if(id==='power') set({power:state.power>.5?0:1,duration:.35});
        else manual({pivot:state.pivot?0:90,duration:1.25});
    }
    power.onclick=pivot.onclick=actuate;
    function show(v){
        if(v===active) return;
        active=v;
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
    // Project the same cylindrical arc for the housing, content and hit testing.
    function scale(x){return 1-curve*(1-(2*x-1)**2);}
    function project(u,v){
        const a=turn*rad,x=(u-.5)*dim.width,y=(v-.5)*dim.height;
        const px=.5+(x*Math.cos(a)-y*Math.sin(a))/dim.w;
        return [px,.5+scale(px)*(x*Math.sin(a)+y*Math.cos(a))/dim.h];
    }
    function invert(x,y){
        const a=turn*rad,dx=(x-.5)*dim.w,dy=(y-.5)*dim.h/scale(x);
        return [.5+(dx*Math.cos(a)+dy*Math.sin(a))/dim.width,.5+(dy*Math.cos(a)-dx*Math.sin(a))/dim.height];
    }
    function layout(sw,sh){
        const [d,x,y]=panels[id];
        ratio=x/y;
        const mm=25.4*d*x/Math.hypot(x,y);
        const {radius:r,pivot:p,zoom:z,angle,tilt,height}=state;
        const half=r?mm/(2*r):0;
        const depth=r*(1-Math.cos(half));
        curve=depth/(mm*1.65)*(1-z);
        const chord=half?Math.sin(half)/half:1;
        const ar=ratio*(chord+(1-chord)*z);
        const cos=Math.abs(Math.cos(p*rad)),sin=Math.abs(Math.sin(p*rad));
        const lift=height/mm+.05;
        const fw=.89*Math.min(sw/(cos+sin/ar),sh/(sin+cos/ar+lift));
        // At full zoom the active surface meets the viewport on both axes.
        const w=fw+(sw-fw)*z,h=fw/ar+(sh-fw/ar)*z;
        const tall=w*sin+h*cos, base=w*lift*(1-z);
        const center=-base/2;
        const style={width:w+'px',height:h+'px',transform:'translate(-50%,-50%) translateY('+center+'px) perspective('+w*3+'px) rotateY('+angle+'deg) rotateX('+tilt+'deg) rotateZ('+p+'deg)'};
        Object.assign(panel.style,style);
        Object.assign(rig.style,{width:w*.28+'px',height:tall*.5+base+'px',top:'calc(50% + '+center+'px)'});
        const key=[ar,curve].join();
        if(key!==cache){
            cache=key;
            const H=1000/ar,k=H*curve;
            svg.setAttribute('viewBox','0 0 1000 '+H);
            for(const path of svg.children) path.setAttribute('d','M0 0Q500 '+k+' 1000 0V'+H+'Q500 '+(H-k)+' 0 '+H+'Z');
            svg.firstChild.setAttribute('stroke-width',14);
            svg.lastChild.setAttribute('stroke-width',1.4);
        }
        turn=state.content;
        const sideways=Math.abs(turn)>45;
        const width=sideways?h:w,heightPx=sideways?w:h;
        return dim={w,h,width,height:heightPx,fitW:sideways?fw/ar:fw,fitH:sideways?fw:fw/ar,lcd:true};
    }
    function draw(cursor,visible){
        const s=source, sideways=Math.abs(turn)>45;
        const w=sideways?s.height:s.width,h=sideways?s.width:s.height;
        if(!w||!h) return;
        if(screen.width!==w||screen.height!==h){screen.width=tex.width=w;screen.height=tex.height=h;}
        ink.save();ink.fillStyle='#000';ink.fillRect(0,0,w,h);
        ink.translate(w/2,h/2);ink.rotate(turn*rad);ink.translate(-s.width/2,-s.height/2);
        ink.drawImage(s,0,0);
        if(visible){
            ink.globalCompositeOperation='difference';
            ink.fillStyle='white';
            ink.fillRect(cursor[0]*s.width,cursor[1]*s.height,(cursor[2]-cursor[0])*s.width,(cursor[3]-cursor[1])*s.height);
        }
        ink.restore();
        ctx.clearRect(0,0,w,h);
        // One-pixel columns avoid seams at fractional display scales.
        if(curve<.0001) ctx.drawImage(tex,0,0);
        else for(let x=0;x<w;x++){
            const d=h*(1-scale((x+.5)/w))*.5;
            ctx.drawImage(tex,x,0,1,h,x,d,1,h-2*d);
        }
        if(!state.power) frame.querySelector('[data-pointer]')?.setAttribute('hidden','');
        screen.style.filter='brightness('+state.power+')';
        osd.style.transform='translate(-50%,-50%) rotate('+-state.pivot+'deg)';
    }
    panel.onpointerdown=e=>{
        if(e.button||e.target.closest('button')||root.hasAttribute('data-search')||root.dataset.live) return;
        const b=frame.getBoundingClientRect(),x=e.clientX-b.left-b.width/2,y=e.clientY-b.top-b.height/2;
        const a=state.pivot*rad, u=x*Math.cos(a)+y*Math.sin(a);
        drag={cx:e.clientX-x,cy:e.clientY-y,x,y,a,edge:Math.abs(u)>dim.w*.40,start:{...state}};
        panel.setPointerCapture(e.pointerId);
    };
    panel.onpointermove=e=>{
        if(!drag)return;
        const {cx,cy,x,y,a,edge,start}=drag,dx=e.clientX-cx-x,dy=e.clientY-cy-y;
        if(!drag.kind){
            if(Math.hypot(dx,dy)<3)return;
            drag.kind=edge&&Math.abs(dy*Math.cos(a)-dx*Math.sin(a))>Math.abs(dx*Math.cos(a)+dy*Math.sin(a))?'pivot':'tilt';
        }
        if(drag.kind==='pivot'){
            const delta=Math.atan2(x*dy-y*dx,x*(x+dx)+y*(y+dy))/rad;
            manual({pivot:start.pivot+delta});
        }else manual({angle:start.angle+dx*125/dim.w,tilt:start.tilt-dy*80/dim.h});
    };
    panel.onlostpointercapture=()=>drag=null;
    rig.onpointerdown=e=>{
        const y=e.clientY,h=state.height;
        rig.setPointerCapture(e.pointerId);
        rig.onpointermove=e=>manual({height:h+(y-e.clientY)*2});
    };
    rig.onlostpointercapture=()=>rig.onpointermove=null;
    sync();
    return {show,set,layout,draw,project,invert,fit,get active(){return active;},
        info:()=>({...state,osd:cue.checked,preset:id,mode:mode.value,presets:names.slice()})};
}
