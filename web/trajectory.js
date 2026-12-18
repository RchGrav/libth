// Match src/rec/mouse/spline.rs. The mouse clock runs independently
// of the number of character writes in each beat.
(function(mouse) {
    const {BEAT_SEC,IDLE_GAP_SEC,cloneState,isUnused,applyStep,isMotion,decodeBeat}=mouse;
    const emptySample = (held = 0, mods = 0) => ({
        valid: false, x: 0, y: 0, col: 0, row: 0,
        held, mods, lastCtrl: 0, sinceDiscreteSec: Infinity,
    });

    function prepare(knots) {
        const same = (a,b) => a.x === b.x && a.y === b.y;
        const raw = knots.map(k => ({...k}));
        for (let i=1; i+1<raw.length; i++) {
            const a=raw[i-1], b=raw[i], c=raw[i+1];
            if (!isMotion(b.ctrl) || same(a,b) || same(b,c)) continue;
            const w = (b.t-a.t)/(c.t-a.t);
            const smooth = (x,y,z) => y+Math.max(-.45,Math.min(.45,(x+w*(z-x)-y)*.5));
            knots[i].x = smooth(a.x,b.x,c.x);
            knots[i].y = smooth(a.y,b.y,c.y);
        }
        for (let i=1; i+1<knots.length; i++) {
            const a=knots[i-1], b=knots[i], c=knots[i+1];
            if (!isMotion(b.ctrl)) continue;
            const slope = (x,y,z) => {
                const l=(y-x)/(b.t-a.t), r=(z-y)/(c.t-b.t);
                if (l*r<=0) return 0;
                const limit=3*Math.min(Math.abs(l),Math.abs(r));
                return Math.max(-limit,Math.min(limit,(z-x)/(c.t-a.t)));
            };
            b.mx = slope(a.x,b.x,c.x);
            b.my = slope(a.y,b.y,c.y);
        }
    }

    function bezier(u,h,p0,m0,p1,m1) {
        if (p0===p1) return p0;
        const b=p0+h*m0/3, c=p1-h*m1/3, v=1-u;
        return v*v*v*p0 + 3*v*u*(v*b+u*c) + u*u*u*p1;
    }

    function fromBeats(initState, beats, previous) {
        const init = cloneState(initState), state = cloneState(init), knots = [];
        let action = -Infinity, prior;
        function add(t, ctrl) {
            knots.push({t, ctrl, action, x:state.x+.5, y:state.y+.5, mx:0, my:0, held:state.held, mods:state.mods});
        }
        if (init.valid) add(0,0);
        for (const [beat,events] of beats) {
            if (!events.length) continue;
            const t = (beat+1)*BEAT_SEC;
            for (const {ctrl,x,y} of events) {
                applyStep(state,ctrl,x,y);
                if (!isMotion(ctrl)) action = t;
            }
            const prev=knots.at(-1);
            if (prev && t-prev.t>IDLE_GAP_SEC) knots.push({...prev,t:t-IDLE_GAP_SEC});
            add(t,events.at(-1).ctrl);
        }
        prepare(knots);
        return {
            init, end:state,
            isEmpty: () => isUnused(init) && !knots.length,
            // Segment times can round to either side of an exact beat.
            // Resolve the clock in nanoseconds before scaling a short beat.
            atTime(seconds, startNs, end=Infinity) {
                const now=Math.round(seconds*1e9)-startNs;
                if (now<0) return emptySample();
                const beatNs=62500000, beat=Math.floor(now/beatNs);
                const elapsed=now-beat*beatNs;
                const length=Math.min(beatNs,Math.round(end*1e9)-startNs-beat*beatNs);
                const part=length<=0?0:Math.min(1,elapsed/length);
                return this.at((beat+part)*BEAT_SEC);
            },
            at(offsetSec) {
                const t = Math.max(0,offsetSec);
                let lo = 0, hi = knots.length;
                while (lo < hi) {
                    const mid = (lo + hi) >>> 1;
                    if (knots[mid].t <= t) lo = mid + 1;
                    else hi = mid;
                }
                if (!lo) return emptySample(init.held, init.mods);
                const k=knots[lo-1], next=knots[lo];
                let {x,y}=k;
                if (next) {
                    const h=next.t-k.t, u=(t-k.t)/h;
                    x=bezier(u,h,x,k.mx,next.x,next.mx);
                    y=bezier(u,h,y,k.my,next.y,next.my);
                }
                let lastCtrl=k.ctrl, sinceDiscreteSec=t-k.action;
                if (init.valid && previous && k.action===-Infinity) {
                    prior ??= previous();
                    if (!lastCtrl) lastCtrl=prior.ctrl;
                    sinceDiscreteSec=t+prior.age;
                }
                return {
                    valid:true, x, y, col:Math.floor(x), row:Math.floor(y),
                    held:k.held, mods:k.mods, lastCtrl, sinceDiscreteSec,
                };
            },
        };
    }

    // A button action in beat 239 takes effect at the next slice.
    // Only read the control bytes. A cold seek has no prior display state.
    function previous(rec,index,slice,RdClass,keyframe,skipOp) {
        const start = slice ? index : rec.starts[rec.starts.indexOf(index)-1];
        const result = {ctrl:0, age:Infinity};
        if (start===undefined) return result;
        const c=rec.chunk(start), i=slice?slice-1:c.offsets.length-1;
        const rd=new RdClass(c.raw,c.offsets[i],c.offsets[i+1]??c.bodyLength);
        keyframe(rd,null,true);
        const elapsed=(index-start)/1e9+(slice-i)*15;
        let beat=0;
        while (rd.i<rd.end) {
            const op=rd.byte();
            if (op===243) break;
            if (op===224) beat++;
            else if (op===225) beat+=rd.var();
            else {
                if (op===248 && (beat+1)*BEAT_SEC<=elapsed) {
                    const pos=rd.i, ctrls=rd.take(rd.var());
                    rd.i=pos;
                    result.ctrl=ctrls.at(-1);
                    if (ctrls.some(c=>!isMotion(c))) result.age=elapsed-(beat+1)*BEAT_SEC;
                }
                skipOp(rd,op);
            }
        }
        return result;
    }

    function fromSliceMoves(initState, RdClass, skipOp, raw, start, end, rec, keyframe) {
        const rd = new RdClass(raw, start, end);
        const state = cloneState(initState);
        let beat = 0;
        const beats = [];
        while (rd.i < rd.end) {
            const op = rd.byte();
            if (op === 243) break;
            if (op === 224) beat++;
            else if (op === 225) beat += rd.var();
            else if (op === 248) {
                const evs = decodeBeat(rd, state);
                if (beats.length && beats[beats.length - 1][0] === beat) {
                    const last = beats[beats.length - 1][1];
                    for (const ev of evs) last.push(ev);
                } else beats.push([beat, evs]);
            } else skipOp(rd, op);
        }
        const index=rec?.index, slice=rec?.slice;
        return fromBeats(initState, beats, rec && (()=>previous(rec,index,slice,RdClass,keyframe,skipOp)));
    }

    Object.assign(mouse,{emptySample,fromBeats,fromSliceMoves});
})(typeof thMouse==='undefined'?require('./mouse.js'):thMouse);
