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
        refs.push({offset: Number(ns - start), move, screen: flags & 1, top, bottom, k});
    }
    return refs;
}

// Use a separate reader for historical rows so undo and the selected
// playback frame remain unchanged. Each chunk has its own glyph numbers.
function thHistory(rec, seconds) {
    const groups = new Map(), live = rec.f, now = Math.round(seconds * 1e9);
    let skip = 0, top = 0, bottom = live.rows - 1;
    for (const index of rec.starts) {
        if (index > now) break;
        const c = rec.chunk(index);
        if (!c.refs) c.refs = thScrollIndex(c.scrollBytes, c.start);
        for (const e of c.refs) {
            if (e.screen !== live.active || index + e.offset > now) continue;
            if (!e.k) {
                groups.clear();
                skip = e.bottom === 65535 ? e.top : 0;
            } else if (e.k < 0) {
                const group = groups.get(e.top);
                if (group && group.bottom === e.bottom)
                    group.rows.length = Math.max(0, group.rows.length + e.k);
            } else {
                top = e.top;
                bottom = e.bottom;
                const rows = groups.get(top)?.rows || [];
                groups.set(top, {rows, bottom});
                for (let r = 0; r < e.k; r++) {
                    if (skip > top) skip--;
                    else rows.push({index, e, r});
                }
            }
        }
    }
    const rows = groups.get(top)?.rows || [];
    const reader = new rec.constructor(rec.starts, rec.fetch);
    top = Math.min(top, live.rows - 1);
    bottom = Math.min(bottom, live.rows - 1);
    return {
        count: rows.length,
        view(up) {
            const f = {...live, s: live.s.slice(), flags: 0};
            const dst = f.s[f.active] = live.s[f.active].map(a => a.slice());
            const glyphs = rec.glyphs.slice(), cols = f.cols;
            for (let y = top; y <= bottom; y++) {
                const row = rows[rows.length - up + y - top];
                let src = live, from = y - up;
                if (row) {
                    const beat = row.e.offset / 62500000;
                    reader.enter(row.index, Math.floor(beat / 240));
                    reader.to(beat % 240, 0, row.e.move);
                    src = reader.f;
                    from = row.e.top + row.r;
                }
                for (let l = 0; l < dst.length; l++) {
                    const a = src.s[f.active][l];
                    const begin = from * src.cols;
                    dst[l].fill(0, y * cols, (y + 1) * cols);
                    dst[l].set(a.subarray(begin, begin + Math.min(cols, src.cols)), y * cols);
                }
                if (row) for (let i = y * cols; i < (y + 1) * cols; i++) {
                    if (dst[0][i] >= 96) dst[0][i] = glyphs.push(reader.glyphs[dst[0][i]]) - 1;
                }
            }
            return {f, glyphs, all: true, rows: new Uint8Array(f.rows)};
        }
    };
}

// The page defaults apply to files without per-frame metadata.
function thTerminalModes(root, meta, lines, originalAgent, originalMouse) {
    const flags = meta && meta.length >= 6 && meta[0] === 0 && meta[1] === 66 &&
    meta[2] === 77 && meta[3] === 54 && meta[4] === 84 ? meta[5] : null;
    root.dataset.agentHarness = lines ? 'no' : flags === null ? originalAgent : flags & 1 ? 'yes' : 'no';
    root.dataset.mouseReporting = lines ? 'off' : flags === null ? originalMouse : flags & 2 ? 'on' : 'off';
}
