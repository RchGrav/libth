// Read eviction references without rounding absolute nanosecond timestamps
// to JavaScript numbers. Only the offset within a chunk needs a Number.
function thScrollIndex(bytes, start) {
    let i = 0, ns = 0n;
    function read() {
        let n = 0n;
        for (let shift = 0n; shift < 70n && i < bytes.length; shift += 7n) {
            const b = bytes[i++];
            n |= BigInt(b & 127) << shift;
            if (b < 128) return n;
        }
        throw Error('Invalid scroll reference');
    }
    const refs = [];
    for (let count = read(); count > 0n; count--) {
        ns += read();
        const move = Number(read()), flags = bytes[i++];
        const top = Number(read()), bottom = Number(read()), z = Number(read());
        const k = z % 2 ? -(z + 1) / 2 : z / 2;
        if (flags & 4) read();
        if (bottom > 65535 || top > bottom || Math.abs(k) > bottom - top + 1)
            throw Error('Invalid scroll region');
        refs.push({offset: Number(ns - start), move, screen: flags & 1, explicit: !!(flags & 2), top, bottom, k});
    }
    return refs;
}

// The index points to metadata in the move stream, including rectangles
// that share the same rows. Keep all coordinates in terminal cells.
function thRegionEvent(c, index, ref, Rd) {
    const e = {...ref, index, at: index + ref.offset, left: 0, right: 65535, id: 0, action: ref.k ? 0 : 2};
    if (ref.k || ref.bottom !== 65534) return e;
    const rd = new Rd(c.raw, ref.move - 0x80000000, c.bodyLength);
    const op = rd.byte();
    if (op === 238) return {...e, action: 4, bottom: rd.var(), right: rd.var()};
    if (op !== 242 || rd.var() !== 20) throw Error('Invalid region reference');
    const b = rd.take(20), words = new DataView(b.buffer, b.byteOffset, b.length);
    if (words.getUint32(0) !== 0x00424d36 || b[4] !== 82 || b[5] > 3) throw Error('Invalid region marker');
    const word = i => words.getUint16(i, true);
    Object.assign(e, {action: b[5], id: word(6), top: word(8), bottom: word(10),
        left: word(12), right: word(14), k: words.getInt32(16, true)});
    if (e.top > e.bottom || e.left > e.right || Math.abs(e.k) > e.bottom - e.top + 1)
        throw Error('Invalid region bounds');
    return e;
}

function thHistory(rec) {
    const reader = new rec.constructor(rec.starts, rec.fetch);
    const anchors = new Map(), events = [];
    let cached, pan, projection, extra = 0, first = 0;
    let loaded = 0, revision, regions = [], mouse = false;
    const rect = e => ({top: e.top, bottom: e.bottom, left: e.left, right: e.right});
    const area = r => (r.bottom - r.top + 1) * (r.right - r.left + 1);
    const contains = (r, y, x) => r.top <= y && y <= r.bottom && r.left <= x && x <= r.right;
    function select(ownsMouse) {
        const f = rec.f;
        while (loaded < rec.starts.length && rec.starts[loaded] <= rec.index) {
            const index = rec.starts[loaded], c = rec.chunk(index);
            for (const ref of thScrollIndex(c.scrollBytes, c.start))
                events.push(thRegionEvent(c, index, ref, rec.rd.constructor));
            loaded++;
        }
        const beat = rec.index + (rec.slice * 240 + rec.marks.at(-1).beat) * 62500000;
        let lo = 0, hi = events.length;
        while (lo < hi) {
            const mid = Math.floor((lo + hi) / 2), e = events[mid];
            const applied = e.move >= 0x80000000 ? e.move - 0x80000000 < rec.rd.i : e.move < rec.ordinal;
            if (e.at < beat || (e.at === beat && applied)) lo = mid + 1;
            else hi = mid;
        }
        const key = [lo, f.rows, f.cols, f.active, ownsMouse].join('/');
        if (key === revision) return;
        cached = null;
        revision = key;
        mouse = ownsMouse;
        regions = [];
        let skip = 0, boundary = -1, terminalScroll = false;
        let first = lo;
        while (first && !(events[first - 1].action === 2 && events[first - 1].screen === f.active)) first--;
        for (let i = Math.max(0, first - 1); i < lo; i++) {
            const e = events[i];
            if (e.action === 4) {
                regions = regions.filter(r => r.top < e.bottom && r.left < e.right);
                for (const r of regions) {
                    r.bottom = !r.id && r.bottom === e.top ? e.bottom - 1 : Math.min(r.bottom, e.bottom - 1);
                    if (r.right !== 65535) r.right = Math.min(r.right, e.right - 1);
                }
                continue;
            }
            if (e.screen !== f.active) continue;
            if (e.action === 2) {
                regions = [];
                boundary = i;
                skip = e.bottom === 65535 ? e.top : 0;
                continue;
            }
            if (!mouse && !f.active && e.right === 65535) {
                if (e.explicit && e.k > 0) terminalScroll = !e.top;
                else if (terminalScroll && !e.explicit && e.top) continue;
            }
            const matches = r => e.id ? r.id === e.id :
                r.top === e.top && r.bottom === e.bottom && r.left === e.left && r.right === e.right;
            if (e.action === 1 || e.action === 3) {
                regions = regions.filter(r => !matches(r));
                if (e.action === 1) continue;
            }
            let r = regions.find(matches);
            if (!r && !e.id && !e.action && e.k > 0) {
                const cands = regions.filter(x => !x.id && x.left === e.left && x.right === e.right && x.top === e.top);
                if (cands.length === 1 && !regions.some(o => o !== cands[0] && (o.id || o.rows.length) &&
                    o.left <= e.right && e.left <= o.right && o.top <= e.bottom && e.top <= o.bottom)) {
                    r = cands[0];
                }
            }
            if (!r) {
                if (!e.id && !e.action && e.k < 0) continue;
                r = {key: i, id: e.id, rows: [], skip: Math.max(0, skip - e.top)};
                regions.push(r);
            }
            Object.assign(r, rect(e));
            if (e.k < 0) r.rows.length = Math.max(0, r.rows.length + e.k);
            else {
                if (!e.top && e.right === 65535) skip = Math.max(0, skip - e.k);
                for (let n = 0; n < e.k; n++) {
                    if (r.skip) r.skip--;
                    else r.rows.push({e, i, n});
                }
            }
        }
        if (!mouse) {
            const active = regions.filter(r => r.rows.length);
            const single = active.length === 1 && !active[0].left && active[0].right >= f.cols - 1;
            const top = single ? Math.min(active[0].top, f.rows - 1) : 0;
            const bottom = single && top > 0 ? Math.min(active[0].bottom, f.rows - 1) : f.rows - 1;
            const rows = regions.flatMap(r => r.rows).sort((a, b) => a.i - b.i);
            const terminal = !f.active && active.some(r => !r.top && !r.left && r.right >= f.cols - 1);
            regions = [{key: 'terminal/' + boundary, top, left: 0, bottom, right: f.cols - 1, rows, terminal}];
        }
        regions = regions.filter(r => r.top < f.rows && r.left < f.cols);
        for (const r of regions) {
            r.bottom = Math.min(r.bottom, f.rows - 1);
            r.right = Math.min(r.right, f.cols - 1);
            const a = anchors.get(r.key);
            const pos = a ? r.rows.findIndex(row => row.i === a.i && row.n === a.n) : -1;
            r.up = pos < 0 ? 0 : r.rows.length - pos;
        }
        regions.sort((a, b) => area(b) - area(a));
    }

    // The eviction references describe the upper part of a scrolled
    // viewport. The remaining cells come from the frame at wheel time.
    function bookmark(r) {
        const mark = rec.marks.at(-1);
        return {...rect(r), last: r.rows.at(-1), index: rec.index, slice: rec.slice, beat: mark.beat,
            ordinal: rec.ordinal, done: rec.done, part: rec.partial ? (rec.done + 0.5) / mark.total : null};
    }

    function split(r, up, a) {
        if (!up || !a || a.top !== r.top || a.bottom !== r.bottom || a.left !== r.left || a.right !== r.right)
            return 0;
        const now = bookmark(r);
        for (const key of ['index', 'slice', 'beat', 'ordinal', 'done']) {
            if (a[key] > now[key]) return 0;
            if (a[key] < now[key]) break;
        }
        const first = r.rows.length - up;
        const last = r.rows.findIndex(row => row.i === a.last.i && row.n === a.last.n);
        return last < first ? 0 : last - first + 1;
    }

    function findHit(y, x) {
        const f = rec.f;
        if (!f || y < 0 || x < 0 || y >= f.rows || x >= f.cols) return undefined;
        return regions.findLast(r => contains(r, y, x)) || (!mouse ? regions[0] : undefined);
    }

    function wheel(y, x, delta) {
        const r = findHit(y, x);
        if (!r) return false;
        if (extra && r.terminal) {
            const next = Math.max(-r.rows.length, Math.min(extra, first - r.up - delta));
            if (next === first - r.up) return false;
            pan = next >= 0 && next < extra ? {key:r.key, index:r.rows.length + next} : null;
            first = Math.max(0, next);
            if (next >= 0 && !r.up) return true;
            delta = -Math.min(0, next) - r.up;
        }
        return move(r, delta);
    }

    function move(r, delta) {
        const up = Math.max(0, Math.min(r.rows.length, r.up + delta));
        if (!up) anchors.delete(r.key);
        if (up === r.up) return false;
        if (up) {
            const old = anchors.get(r.key), first = r.rows[r.rows.length - up];
            const a = split(r, up, old) ? old : bookmark(r);
            anchors.set(r.key, {...a, i: first.i, n: first.n});
        }
        cached = null;
        r.up = up;
        return true;
    }

    // Terminal history and the visible portion of the primary grid form
    // one sequence of rows. A resize changes the window, never the grid.
    function view(limit = Infinity) {
        const r = regions[0], live = rec.f;
        const windowRows = r?.terminal ? Math.min(live.rows, Math.max(1, limit)) : live.rows;
        extra = live.rows - windowRows;
        if (!extra) {
            first = 0;
            pan = projection = null;
            return compose();
        }
        first = r.up ? 0 : extra;
        if (pan?.key === r.key && !r.up) {
            const start = pan.index - r.rows.length;
            if (start < 0) {
                move(r, -start);
                first = 0;
                pan = null;
            } else {
                first = Math.min(extra, start);
                if (first === extra) pan = null;
            }
        }
        const src = compose(), grid = src.f, row = grid.row - first;
        const layers = grid.s[grid.active];
        // Keep dirty-row tracking for ordinary playback at a stable offset.
        if (projection?.layers !== layers || projection.first !== first || projection.f.rows !== windowRows) {
            const f = {...grid, s:grid.s.slice(), rows:windowRows};
            const begin = first * f.cols, end = begin + windowRows * f.cols;
            f.s[f.active] = layers.map(layer => layer.subarray(begin, end));
            projection = {f, layers, first, all:true, rows:src.rows.subarray(first, first + windowRows)};
        }
        projection.glyphs = src.glyphs;
        projection.rowOffset = first - r.up;
        projection.f.row = Math.max(0, row);
        projection.f.col = grid.col;
        projection.f.flags = row < 0 || row >= windowRows ? 0 : grid.flags;
        if (src.all) {
            projection.all = true;
            src.all = false;
        }
        return projection;
    }

    function compose() {
        if (!regions.some(r => r.up)) return rec;
        // Reuse an unchanged composition during an idle interval.
        const cut = [rec.index, rec.slice, rec.rd.i, rec.done].join('/');
        if (cached?.cut === cut && cached.frame === rec.f) return cached.result;
        const live = rec.f, f = {...live, s: live.s.slice()}, cols = f.cols;
        const dst = f.s[f.active] = live.s[f.active].map(a => a.slice());
        const glyphs = rec.glyphs.slice();
        for (const r of regions) {
            if (contains(r, live.row, live.col)) f.flags = r.up ? 0 : live.flags;
            const a = anchors.get(r.key), tail = split(r, r.up, a);
            for (let y = r.top; y <= r.bottom; y++) {
                const pinned = tail && y - r.top >= tail;
                const row = !pinned && r.rows[r.rows.length - r.up + y - r.top];
                let src = live, from = y - r.up, x = r.left, right = r.right;
                if (row) {
                    const e = row.e, beat = e.offset / 62500000;
                    const slice = Math.floor(beat / 240);
                    if (reader.index !== e.index || reader.slice !== slice || (reader.inside && e.move < 0x80000000) ||
                        (e.move >= 0x80000000 && reader.rd.i > e.move - 0x80000000)) reader.enter(e.index, slice);
                    reader.to(beat % 240, 0, e.move);
                    src = reader.f;
                    from = e.top + row.n;
                    if (mouse) { x = e.left; right = e.right; }
                } else if (pinned) {
                    if (y - r.top === tail) {
                        reader.enter(a.index, a.slice);
                        if (a.part === null) reader.to(a.beat, 0, a.ordinal);
                        else reader.to(a.beat, a.part);
                    }
                    src = reader.f;
                    from = y - tail;
                }
                const begin = from * src.cols + x, start = y * cols + r.left;
                const count = Math.max(0, Math.min(r.right - r.left + 1, src.cols - x, right - x + 1));
                for (let l = 0; l < dst.length; l++) {
                    dst[l].fill(0, start, y * cols + r.right + 1);
                    dst[l].set(src.s[f.active][l].subarray(begin, begin + count), start);
                }
                if (row || pinned) for (let i = start; i < start + count; i++) {
                    if (dst[0][i] >= 96) dst[0][i] = glyphs.push(reader.glyphs[dst[0][i]]) - 1;
                }
            }
        }
        const result = {f, glyphs, all: true, rows: new Uint8Array(f.rows)};
        cached = {cut, frame: rec.f, result};
        return result;
    }
    function range(r) {
        return {count:r.rows.length + extra, up:r.up + extra - first};
    }
    return {select, wheel, view, hit:findHit, bar:()=>mouse ? null : range(regions[0]),
        regions:()=>regions.map(r=>({...rect(r), id:r.id, ...range(r), bottom:Math.min(r.bottom, rec.f.rows-extra-1)}))};
}

function thScrollBar(root) {
    const track = root.querySelector('[data-history-track]');
    if (track) track.hidden = true;
}

// The page defaults apply to files without per-frame metadata.
function thTerminalModes(root, meta, lines, originalAgent, originalMouse) {
    const flags = meta && meta.length >= 6 && meta[0] === 0 && meta[1] === 66 &&
    meta[2] === 77 && meta[3] === 54 && meta[4] === 84 ? meta[5] : null;
    root.dataset.agentHarness = lines ? 'no' : flags === null ? originalAgent : flags & 1 ? 'yes' : 'no';
    root.dataset.mouseReporting = lines ? 'off' : flags === null ? originalMouse : flags & 2 ? 'on' : 'off';
}

// The visible grid is the single source of coordinates for the viewer,
// script controls and the optional return channel.
function thSurface(stage, root, lens, current, render, fail) {
    function scrollAt(col,row,rows) {
        const [src,history]=current(), f=src?.f;
        if(!f||!history||![col,row,rows].every(Number.isInteger)||col<0||col>=f.cols||row<0||row>=f.rows) return false;
        if(!history.wheel(row,col,rows)) return false;
        render();
        return true;
    }
    // A click gives the wheel to one history. Compare the region's
    // lifetime key because updates rebuild the rectangles during playback.
    let down,focus;
    const port=stage.parentElement;
    root.addEventListener('pointerdown',e=>{
        focus=down=null;
        if(e.isPrimary&&!e.button&&stage.contains(e.target)&&!e.target.closest('[data-hw]'))
            down=[e.clientX,e.clientY];
    },true);
    root.addEventListener('pointermove',e=>{
        if(down&&Math.hypot(e.clientX-down[0],e.clientY-down[1])>=3) down=null;
    },true);
    stage.addEventListener('click',e=>{
        const h=current()[1],p=down&&root._thCellAt(e.clientX,e.clientY);
        down=null;
        if(!p||!h) return;
        const {row,col}=p,r=h.hit?.(row,col);
        if(r?r.rows.length&&row>=r.top&&row<=r.bottom:h.bar()?.count)
            focus={h,row,col,key:r?.key};
    });
    port.addEventListener('wheel',e=>{
        if(!e.deltaY||e.ctrlKey||e.defaultPrevented||root.dataset.live||root.hasAttribute('data-search')) return;
        e.preventDefault();
        try {
            const h=current()[1];
            if(focus&&focus.h===h&&focus.key===h.hit?.(focus.row,focus.col)?.key)
                return scrollAt(focus.col,focus.row,-Math.sign(e.deltaY)*3);
            focus=null;
            const delta=e.deltaY*(e.deltaMode?0.06:.002);
            lens.set(lens.zoom-Math.max(-.5,Math.min(.5,delta)),0,e);
        }catch(error){fail(error);}
    },{passive:false});
    return {
        cellAt:(x,y)=>root._thCellAt(x,y),scrollAt,
        getRegions:()=>current()[1]?.regions?.()||[],
        getRowText(row){
            const [src]=current(), f=src?.f;
            if(!f||!Number.isInteger(row)||row<0||row>=f.rows) return null;
            const cells=f.s[f.active];
            let text='',wide=false;
            for(let i=row*f.cols;i<(row+1)*f.cols;i++){
                text+=src.glyphs[cells[0][i]]||(wide?'':' ');
                wide=(cells[3][i]>>12&3)===2;
            }
            return text.trimEnd();
        }
    };
}
if (typeof module !== 'undefined') module.exports = thHistory;
