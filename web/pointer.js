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
    icon.style.cssText='position:absolute;left:-12px;top:-12px;width:100%;height:100%;pointer-events:none;z-index:2;transform-origin:12px 12px';
    icon.innerHTML='<svg style="filter:drop-shadow(0 1px 2px #0009)" width="32" height="32" viewBox="-12 -12 32 32"><circle fill="none" stroke="#80ffd4" stroke-width="1.6"/><path stroke="#10161c" stroke-width="1.3" stroke-linejoin="round" d="M0 0V16L4.5 12L8 19L11 17L7 10L13 9Z"/></svg>';
    icon.hidden=true;
    frame.append(icon);
    const [ring,arrow]=icon.firstChild.children;
    let sample=null;
    return {
        sample:()=>sample,
        set(on){input.checked=on;refresh();},
        read(rec,t,end=Infinity) {
            if (rec.pointerAt) return rec.pointerAt(Math.min(t,end));
            return rec.mouseSlice?.atTime(t,rec.index+rec.slice*15e9,end);
        },
        paint(m,f,pad,crt,lcd,offset=0) {
            if (!m?.valid || (f?.pinot && (((f.mouseMode || 0) & 7) === 0 || (f.scrollUp || 0) > 0))) {
                sample = null; icon.hidden = true; return;
            }
            const row = typeof thPinotPointer === 'object' && thPinotPointer?.projectY
                ? thPinotPointer.projectY(m, f, offset) : m.y - offset;
            sample = { ...m, projRow: row };
            if(label.hidden){
                label.hidden=false;
                root.querySelector('[data-settings]').hidden=false;
            }
            icon.hidden=!input.checked||m.x>=f.cols||row<0||row>=f.rows||lcd?.info().power===0
                ||(crt?.on&&!crt.getParams().power);
            if(icon.hidden) return;
            const [x,y,w,h]=pad, u=x+w*m.x/f.cols,v=y+h*row/f.rows;
            let a=u,b=v;
            if (lcd) [a,b]=lcd.project(u,v);
            else if (crt?.on) {
                for(let i=0;i<5;i++) {
                    const [p,q]=crt.screenUv(a,b);
                    a+=u-p;b+=v-q;
                }
            }
            // Translate in frame units. Keep fractional pixels through the
            // compositor even when the jog wheel advances a fraction of a cell.
            icon.style.transform='translate3d('+100*a+'%,'+100*b+'%,0)'+(lcd?' rotate('+lcd.info().content+'deg)':'');
            const t=Math.min(1,m.sinceDiscreteSec/.24);
            ring.setAttribute('r',3+8*t);
            ring.style.opacity=1-t;
            arrow.setAttribute('fill',m.held?'#80ffd4':'white');
        }
    };
}
