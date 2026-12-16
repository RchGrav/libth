// Optional playback module. The decoder and live link need no spline code.
(function(mouse) {
    const {BEAT_SEC,IDLE_GAP_SEC,cloneState,isUnused,applyStep,isMotion,decodeBeat}=mouse;
    const emptySample = (held = 0, mods = 0) => ({
        valid: false, x: 0, y: 0, col: 0, row: 0,
        held, mods, lastCtrl: 0, sinceDiscreteSec: Infinity,
    });

    // Relax changes in velocity, not speed. A steady sweep is unchanged.
    // Weight unequal intervals by their duration and stay inside each
    // sampled cell. Endpoints and actions are fixed throughout.
    function smooth(knots, a, b, axis, p, bend) {
        const weight = i => (knots[i].t-knots[i-1].t)/(knots[i+1].t-knots[i-1].t);
        for (let pass = 0; pass < 36; pass++) {
            for (let i = a+1; i < b; i++)
                bend[i] = p[i-1] + weight(i)*(p[i+1]-p[i-1]) - p[i];
            for (let i = a+1; i < b; i++) {
                const f = bend[i] - (i>a+1 ? weight(i-1)*bend[i-1] : 0)
                    - (i<b-1 ? (1-weight(i+1))*bend[i+1] : 0);
                const c = knots[i][axis];
                p[i] = Math.max(c-.475, Math.min(c+.475, p[i]+.18*f));
            }
        }
    }

    // The reader keeps A38's native slopes. The visible pointer uses
    // Catmull-Rom through the sub-cell anchors.
    function curve(knots, display) {
        const n = knots.length, link = new Uint8Array(n);
        for (let i = 0; i+1 < n; i++) {
            const k = knots[i], next = knots[i+1];
            if (next.t-k.t > IDLE_GAP_SEC + 1e-12) continue;
            // A connected approach may end on a press, release or wheel.
            // Never glide from one discrete action straight to another.
            const same = k.x === next.x && k.y === next.y;
            link[i] = display ? !same && (isMotion(next.ctrl) || isMotion(k.ctrl)) : isMotion(next.ctrl);
        }
        function axis(name) {
            const p = Float64Array.from(knots, k => k[name]), m = new Float64Array(n);
            for (let a = 0; a+1 < n;) {
                if (!link[a]) { a++; continue; }
                let b = a+1;
                while (link[b] && isMotion(knots[b].ctrl)) b++;
                if (display) {
                    smooth(knots,a,b,name,p,m);
                    // The centered secant gives (P[i+1]-P[i-1])/2 in
                    // uniform knot time. Share the derivative on both sides.
                    // Zero end tangents pin clicks and stationary holds.
                    for (let i = a+1; i < b; i++)
                        m[i] = (p[i+1]-p[i-1])/(knots[i+1].t-knots[i-1].t);
                    a = b;
                    continue;
                }
                let prev;
                for (let i = a; i < b; i++) {
                    const d = (p[i+1]-p[i])/(knots[i+1].t-knots[i].t);
                    if (i === a) m[i] = d;
                    else if (prev*d > 0) {
                        const limit = 3*Math.min(Math.abs(prev),Math.abs(d));
                        m[i] = Math.max(-limit,Math.min(limit,(prev+d)/2));
                    }
                    prev = d;
                }
                m[b] = prev;
                a = b;
            }
            return (i,t) => {
                if (!link[i]) return p[i];
                const h = knots[i+1].t-knots[i].t, u = (t-knots[i].t)/h, v = 1-u;
                return p[i] + u*u*(3-2*u)*(p[i+1]-p[i]) + h*u*v*(v*m[i]-u*m[i+1]);
            };
        }
        return [axis('x'),axis('y')];
    }

    function fromBeats(initState, beats, peek) {
        const init = cloneState(initState), state = cloneState(init), knots = [], paths = Object.create(null);
        let action = -Infinity;
        function add(t, ctrl) {
            knots.push({t, ctrl, action, x:state.x+.5, y:state.y+.5, held:state.held, mods:state.mods});
        }
        if (init.valid) add(0,0);
        for (const [beat,events] of beats) {
            for (let i = 0; i < events.length; i++) {
                const {ctrl,x,y} = events[i], t = (beat+i/events.length)*BEAT_SEC;
                applyStep(state,ctrl,x,y);
                if (!isMotion(ctrl)) action = t;
                if (knots.at(-1)?.t === t) knots.pop();
                add(t,ctrl);
            }
        }
        return {
            init, end:state,
            isEmpty: () => isUnused(init) && !knots.length,
            at(offsetSec, display = false) {
                const t = Math.max(0,offsetSec);
                let lo = 0, hi = knots.length;
                while (lo < hi) {
                    const mid = (lo + hi) >>> 1;
                    if (knots[mid].t <= t) lo = mid + 1;
                    else hi = mid;
                }
                if (!lo) return emptySample(init.held, init.mods);
                const i = lo-1, k = knots[i];
                if (!paths[display]) {
                    const next = display && peek?.();
                    paths[display] = curve(next ? knots.concat(next) : knots,display);
                }
                const [sx,sy] = paths[display];
                const x = sx(i,t), y = sy(i,t);
                return {
                    valid:true, x, y, col:Math.floor(x), row:Math.floor(y),
                    held:k.held, mods:k.mods, lastCtrl:k.ctrl, sinceDiscreteSec:t-k.action,
                };
            },
        };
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
                    for (let i = 0; i < evs.length; i++) last.push(evs[i]);
                } else {
                    beats.push([beat, evs]);
                }
            } else skipOp(rd, op);
        }
        // Look ahead one target at a slice seam. Do not apply its button
        // state, consume terminal moves or advance the reader's playhead.
        return fromBeats(initState, beats, () => {
            if (!rec || !beats.length || beats.at(-1)[0] < 238) return;
            let c = rec.c, i = rec.slice+1;
            if (i === c.offsets.length) {
                const next = rec.index + i*15e9;
                if (!rec.starts.includes(next)) return;
                c = rec.chunk(next);
                i = 0;
            }
            const r = new RdClass(c.raw,c.offsets[i],c.offsets[i+1] ?? c.bodyLength);
            keyframe(r,null,true);
            while (r.i < r.end) {
                const op = r.byte();
                if (op === 224 || op === 225 || op === 243) return;
                if (op === 248) {
                    const {x,y,ctrl} = decodeBeat(r,cloneState(state))[0];
                    return {x:x+.5,y:y+.5,t:15,ctrl};
                }
                skipOp(r,op);
            }
        });
    }

    Object.assign(mouse,{emptySample,fromBeats,fromSliceMoves});
})(typeof thMouse==='undefined'?require('./mouse.js'):thMouse);
