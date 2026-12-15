// The pulse uses recording time, including while paused or playing backwards.
function thPointer(root,frame,refresh) {
    const label=document.createElement('label');
    label.innerHTML='<input type="checkbox" checked data-mouse> Recorded pointer';
    label.hidden=true;
    root.querySelector('[data-options]').prepend(label);
    const input=label.firstChild;
    input.onchange=refresh;
    const icon=document.createElement('span');
    icon.dataset.pointer='';
    icon.style.cssText='position:absolute;pointer-events:none;z-index:2;filter:drop-shadow(0 1px 2px #0009)';
    icon.innerHTML='<svg width="32" height="32" viewBox="-12 -12 32 32"><circle fill="none" stroke="#80ffd4" stroke-width="1.6"/><path stroke="#10161c" stroke-width="1.3" stroke-linejoin="round" d="M0 0V16L4.5 12L8 19L11 17L7 10L13 9Z"/></svg>';
    icon.hidden=true;
    frame.append(icon);
    const [ring,arrow]=icon.firstChild.children;
    let sample=null;
    return {
        sample:()=>sample,
        set(on){input.checked=on;refresh();},
        paint(m,f,pad,crt,lcd) {
            sample=m;
            icon.hidden=true;
            if (!m?.valid) return;
            label.hidden=false;
            root.querySelector('[data-settings]').hidden=false;
            if (lcd?.info().power===0||!input.checked||m.x>=f.cols||m.y>=f.rows) return;
            const [x,y,w,h]=pad, u=x+w*m.x/f.cols,v=y+h*m.y/f.rows;
            let a=u,b=v;
            if (lcd) [a,b]=lcd.project(u,v);
            else if (crt?.on) {
                if (!crt.getParams().power) return;
                for(let i=0;i<5;i++) {
                    const [p,q]=crt.screenUv(a,b);
                    a+=u-p;b+=v-q;
                }
            }
            icon.hidden=false;
            icon.style.transformOrigin='12px 12px';
            icon.style.transform=lcd?'rotate('+lcd.info().content+'deg)':'';
            icon.style.left='calc('+100*a+'% - 12px)';
            icon.style.top='calc('+100*b+'% - 12px)';
            const t=Math.min(1,m.sinceDiscreteSec/.24);
            ring.setAttribute('r',3+8*t);
            ring.style.opacity=1-t;
            arrow.setAttribute('fill',m.held?'#80ffd4':'white');
        }
    };
}
