function thFrameFlags(f) {
    const b=f.extra;
    return b?.length>=6 && !b[0] && b[1]===66 && b[2]===77 && b[3]===54 && b[4]===84 ? b[5] : null;
}
function thIsTerminal(f, ownsMouse) {
    const mode=thFrameFlags(f);
    return !f.active && (!!(mode&64) || (!ownsMouse && (mode===null || (!(mode&2) && !!(mode&32)))));
}
function thWraps(f,y) {
    const b=f.extra;
    if(y<0 || !thIsTerminal(f,false) || !(thFrameFlags(f)&128) || b.length<8) return false;
    const size=b[6]+256*b[7];
    return 8+size<=b.length && (y>>3)<size && !!(b[8+(y>>3)]&(1<<(y&7)));
}

function thScrollBar(root) {
    const track = root.querySelector('[data-history-track]');
    if (track) track.hidden = true;
}

// The page defaults apply to files without per-frame metadata.
function thTerminalModes(root, meta, originalAgent, originalMouse, f) {
    const flags = meta && meta.length >= 6 && meta[0] === 0 && meta[1] === 66 &&
    meta[2] === 77 && meta[3] === 54 && meta[4] === 84 ? meta[5] : null;
    root.dataset.agentHarness = flags === null ? originalAgent : flags & 1 ? 'yes' : 'no';
    root.dataset.mouseReporting = flags === null
        ? (f?.pinot ? (((f.mouseMode || 0) & 7) ? 'on' : 'off') : originalMouse)
        : flags & 2 ? 'on' : 'off';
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
    const port=stage.parentElement;
    port.addEventListener('wheel',e=>{
        if(!e.deltaY||e.ctrlKey||e.defaultPrevented||root.dataset.live||root.hasAttribute('data-search')) return;
        e.preventDefault();
        try {
            const h=current()[1];
            if(h?.bar()?.count) return scrollAt(0,0,-Math.sign(e.deltaY)*3);
        }catch(error){fail(error);}
    },{passive:false});
    return {
        cellAt:(x,y)=>root._thCellAt(x,y),scrollAt,
        getViewport() {
            const [src,h]=current();
            return {rows:src?.f.rows,cols:src?.f.cols,count:0,up:0,...h?.bar()};
        },
        getRowText(row){
            const [src]=current(), f=src?.f;
            if(!f||!Number.isInteger(row)||row<0||row>=f.rows) return null;
            const cells=f.s[f.active];
            let text='',wide=false;
            for(let i=row*f.cols;i<(row+1)*f.cols;i++){
                text+=src.glyphs[cells[0][i]]||(wide?'':' ');
                wide=f.pinot ? !!(cells[3][i]&2048) : (cells[3][i]>>12&3)===2;
            }
            return text.trimEnd();
        }
    };
}

// Pinot already indexes unwrapped lines. Use the same reader for wheel,
// script controls, and paint so viewport changes retain its line anchor.
function thPinotHistory(rec) {
    const terminal = () => !(rec.spFl & 1);
    const bar = () => {
        if (!terminal()) return null;
        const pinned = (rec.spFl & 2) !== 0;
        const total = (rec.f.rWrapped || 0) + (pinned ? 0 : rec.spH);
        const avail = pinned ? Math.max(0, rec.f.rows - rec.spH) : rec.f.rows;
        const count = Math.max(0, total - avail);
        return {count, up: Math.min(count, rec.scrollUp)};
    };
    return {
        terminal, bar, select() {},
        view(rows, cols) {
            if (terminal() && !rec.spH && rows && cols && (rec.wPlay !== cols || rec.hPlay !== rows))
                rec.resizeViewport(cols, rows);
            const pos = bar();
            if (pos && pos.up !== rec.scrollUp) {
                rec.scrollUp = pos.up;
                rec.compose();
            }
            return rec;
        },
        wheel(row, col, delta) {
            const pos = bar();
            if (!pos?.count) return false;
            const next = Math.max(0, Math.min(pos.count, pos.up + delta));
            if (next === pos.up) return false;
            rec.scrollUp = next;
            rec.compose();
            return true;
        },
    };
}

if (typeof module !== 'undefined') module.exports = {thPinotHistory, thTerminalModes, thSurface, thScrollBar};
