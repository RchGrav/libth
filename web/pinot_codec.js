// Shared binary codec, planar-XOR engine, and wide-grapheme wrapper for
// Pinot v2.0 (PINOT002 / PNK2 / PNLG / PNUN / PNIX / PNSTRM01).
(function (root) {
    'use strict';

    const BLOCK_BEATS = 240, ANCHOR_INTERVAL = 16, BITMAP_BYTES = 30;
    const LAYERS = 6, MAX_PLANES = 4, BEAT_NS = 62500000;
    const ASCII = Array.from({length: 95}, (_, i) => String.fromCharCode(0x20 + i));
    const dec = new TextDecoder();
    const enc = new TextEncoder();

    const u16 = (b, o) => b[o] | (b[o + 1] << 8);
    const u32 = (b, o) => (b[o] | (b[o + 1] << 8) | (b[o + 2] << 16) | (b[o + 3] << 24)) >>> 0;
    const u64 = (b, o) => Number(BigInt(u32(b, o)) | (BigInt(u32(b, o + 4)) << 32n));
    const u64Big = (b, o) => BigInt(u32(b, o)) | (BigInt(u32(b, o + 4)) << 32n);
    const putU16 = (out, v) => { out.push(v & 0xff, (v >>> 8) & 0xff); };
    const putU32 = (out, v) => { out.push(v & 0xff, (v >>> 8) & 0xff, (v >>> 16) & 0xff, (v >>> 24) & 0xff); };
    const putU64 = (out, v) => {
        let x = BigInt(v);
        for (let i = 0; i < 8; i++) { out.push(Number(x & 0xffn)); x >>= 8n; }
    };
    const putVar = (out, n) => {
        let v = BigInt(n);
        while (v >= 128n) { out.push(Number(v & 0x7fn) | 0x80); v >>= 7n; }
        out.push(Number(v));
    };
    const readVar = (b, o) => {
        let v = 0n, s = 0n, i = o;
        while (i < b.length) {
            const x = b[i++];
            v |= BigInt(x & 0x7f) << s;
            if ((x & 0x80) === 0) return [v, i];
            s += 7n;
            if (s > 63n) throw new Error('varint overflow');
        }
        throw new Error('truncated varint');
    };
    const bmGet = (bm, i) => ((bm[i >> 3] >> (i & 7)) & 1) !== 0;
    const bmPrev = (bm, from) => {
        for (let i = Math.min(from, BLOCK_BEATS - 1); i >= 0; i--) if (bmGet(bm, i)) return i;
        return -1;
    };
    const bmNext = (bm, from) => {
        for (let i = Math.max(0, from); i < BLOCK_BEATS; i++) if (bmGet(bm, i)) return i;
        return -1;
    };

    function charWidth(cp) {
        if (cp === 0) return 0;
        if ((cp >= 0x0300 && cp <= 0x036f) || (cp >= 0x200b && cp <= 0x200f) || (cp >= 0xfe00 && cp <= 0xfe0f)) return 0;
        if (
            (cp >= 0x1100 && cp <= 0x115f) || (cp >= 0x2e80 && cp <= 0xa4cf) ||
            (cp >= 0xac00 && cp <= 0xd7a3) || (cp >= 0xf900 && cp <= 0xfaff) ||
            (cp >= 0xfe10 && cp <= 0xfe6f) || (cp >= 0xff00 && cp <= 0xff60) ||
            (cp >= 0xffe0 && cp <= 0xffe6) || (cp >= 0x1f300 && cp <= 0x1faff) ||
            (cp >= 0x20000 && cp <= 0x3fffd)
        ) return 2;
        return 1;
    }

    const utf8CharLen = cp => (cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4);
    const encIdx = i => (i === 255 ? 255 : i + 1);
    const encRgb = (r, g, b) => 256 + ((r << 16) | (g << 8) | b);

    function decodeSpan(prevEnd, b, off) {
        let [d, n] = readVar(b, off); off = n;
        let [len, n2] = readVar(b, off); off = n2;
        const mask = b[off++];
        const s = { offset: prevEnd + Number(d), byteLen: Number(len), fg: 0, bg: 0, attrs: 0, ul: 0, linkId: 0 };
        if (mask & 1) s.fg = encIdx(b[off++]);
        else if (mask & 2) { s.fg = encRgb(b[off], b[off + 1], b[off + 2]); off += 3; }
        if (mask & 4) s.bg = encIdx(b[off++]);
        else if (mask & 8) { s.bg = encRgb(b[off], b[off + 1], b[off + 2]); off += 3; }
        if (mask & 16) s.attrs = b[off++];
        if (mask & 32) {
            const ef = b[off++];
            if (ef & 1) s.attrs |= b[off++] << 8;
            if (ef & 2) s.ul = encIdx(b[off++]);
            else if (ef & 4) { s.ul = encRgb(b[off], b[off + 1], b[off + 2]); off += 3; }
            if (ef & 8) { const [lid, m] = readVar(b, off); off = m; s.linkId = Number(lid); }
        }
        return [s, off];
    }

    function decodeLineCompact(b, off) {
        const head = b[off++];
        const hardNl = (head & 1) !== 0, hasSpans = (head & 2) !== 0, lenHi = head >> 2;
        let byteLen = lenHi;
        if (lenHi === 63) { const [ex, n] = readVar(b, off); off = n; byteLen = 63 + Number(ex); }
        const text = dec.decode(b.subarray(off, off + byteLen)); off += byteLen;
        const spans = [];
        if (hasSpans) {
            const [cnt, n] = readVar(b, off); off = n;
            let pe = 0;
            for (let i = 0; i < Number(cnt); i++) {
                const [sp, m] = decodeSpan(pe, b, off); off = m;
                pe = sp.offset + sp.byteLen;
                spans.push(sp);
            }
        }
        return [{ hardNl, truncated: false, version: 0, prevUndo: 0, text, spans }, off];
    }

    function decodeOsc8Table(b, off) {
        let [ocnt, cur] = readVar(b, off);
        const osc8 = [''];
        for (let i = 0; i < Number(ocnt); i++) {
            const [l, n] = readVar(b, cur); cur = n;
            osc8.push(dec.decode(b.subarray(cur, cur + Number(l))));
            cur += Number(l);
        }
        return [osc8, cur];
    }

    function decodeLogicalArena(b) {
        const inherited = u16(b, 0);
        let [osc8, off] = decodeOsc8Table(b, 2);
        const [lcnt, n1] = readVar(b, off); off = n1;
        const [mcnt, nm] = readVar(b, off); off = nm;
        const overrides = [];
        for (let i = 0; i < Number(mcnt); i++) {
            const [id, m1] = readVar(b, off); off = m1;
            const tr = b[off++] !== 0;
            const [ver, m2] = readVar(b, off); off = m2;
            let prevUndo = 0;
            if (ver > 0n) { const [u, m3] = readVar(b, off); off = m3; prevUndo = Number(u); }
            overrides.push([Number(id), tr, Number(ver), prevUndo]);
        }
        const [scnt, n2] = readVar(b, off); off = n2;
        const sparse = [];
        for (let i = 0; i < Number(scnt); i++) { sparse.push(u32(b, off)); off += 4; }
        const [blen, n3] = readVar(b, off); off = n3;
        const end = off + Number(blen), lines = [];
        for (let i = 0; i < Number(lcnt) && off < end; i++) {
            const [line, m3] = decodeLineCompact(b, off); off = m3;
            lines.push(line);
        }
        for (const [id, tr, ver, prevUndo] of overrides) {
            if (lines[id]) { lines[id].truncated = tr; lines[id].version = ver; lines[id].prevUndo = prevUndo; }
        }
        return { inherited, osc8, sparse, lines };
    }

    function decodeUndoEntries(b, minOff) {
        const out = [];
        let pos = minOff > 0 ? minOff - 1 : 0;
        while (pos < b.length) {
            const start = pos + 1, tag = b[pos++];
            if (tag === 1) {
                const [tid, n1] = readVar(b, pos); pos = n1;
                const [ver, n2] = readVar(b, pos); pos = n2;
                const [prev, n3] = readVar(b, pos); pos = n3;
                const [line, n4] = decodeLineCompact(b, pos); pos = n4;
                line.version = Number(ver); line.prevUndo = Number(prev);
                out.push({ offset: start, kind: 1, lineId: Number(tid), line });
            } else if (tag === 2) {
                const [oldH, n1] = readVar(b, pos); pos = n1;
                const [newH, n2] = readVar(b, pos); pos = n2;
                out.push({ offset: start, kind: 2, oldHead: Number(oldH), newHead: Number(newH) });
            } else if (tag === 3) {
                const oldW = u16(b, pos), oldH = u16(b, pos + 2), oldRows = u16(b, pos + 4), oldFl = b[pos + 6];
                pos += 7;
                const [pl, n1] = readVar(b, pos); pos = n1;
                const oldPlanes = b.subarray(pos, pos + Number(pl)); pos += Number(pl);
                out.push({ offset: start, kind: 3, oldW, oldH, oldRows, oldFl, oldPlanes });
            } else if (tag === 4) {
                const [tid, n1] = readVar(b, pos); pos = n1;
                const [prefix, n2] = readVar(b, pos); pos = n2;
                const [ol, n3] = readVar(b, pos); pos = n3;
                const oldBytes = b.subarray(pos, pos + Number(ol)); pos += Number(ol);
                const [newLen, n4] = readVar(b, pos); pos = n4;
                out.push({ offset: start, kind: 4, lineId: Number(tid), prefix: Number(prefix), oldBytes, newLen: Number(newLen) });
            } else break;
        }
        return out;
    }

    function applyPlaneXor(dst, src, flat, shift) {
        let off = 0, cur = 0;
        while (off < src.length) {
            const start = cur, op = src[off++];
            if (op <= 0x7e) cur += op + 1;
            else if (op === 0x7f) { const [ex, n] = readVar(src, off); off = n; cur += Number(ex) + 128; }
            else if (op <= 0xdf) { const len = (op - 0x80) + 1; for (let k = 0; k < len; k++) dst[cur++] ^= src[off++]; }
            else if (op <= 0xfe) { const rep = (op - 0xe0) + 3, v = src[off++]; for (let k = 0; k < rep; k++) dst[cur++] ^= v; }
            else { const [ex, n] = readVar(src, off); off = n; const rep = Number(ex) + 34, v = src[off++]; for (let k = 0; k < rep; k++) dst[cur++] ^= v; }
            if (flat && op >= 0x80) {
                const mask = ~(255 << shift);
                for (let i = start; i < cur; i++) flat[i] = (flat[i] & mask) | (dst[i] << shift);
            }
        }
    }

    function newGrid(rows, cols) {
        return { rows, cols, layers: Array.from({length: LAYERS}, () => []) };
    }

    function rotateRows(grid, top, bot, k) {
        grid.flat = null;
        const cols = grid.cols;
        if (!k || !cols || top >= bot || bot >= grid.rows) return;
        const span = bot - top + 1, ak = Math.abs(k) % span;
        if (!ak) return;
        const start = top * cols, end = (bot + 1) * cols, dist = ak * cols, total = end - start;
        const tmp = new Uint8Array(total);
        for (let l = 0; l < LAYERS; l++) {
            for (const p of grid.layers[l]) {
                if (p.length < end) continue;
                tmp.set(p.subarray(start, end));
                if (k > 0) {
                    p.set(tmp.subarray(dist), start);
                    p.set(tmp.subarray(0, dist), end - dist);
                } else {
                    p.set(tmp.subarray(total - dist), start);
                    p.set(tmp.subarray(0, total - dist), start + dist);
                }
            }
        }
    }

    function applySpatialXor(grid, payload) {
        if (!payload || !payload.length || !grid.rows || !grid.cols) return;
        const cells = grid.rows * grid.cols;
        // Previous frames may still be displayed. Copy just the changed layers.
        const previous = grid.flat;
        if (previous) grid.flat = previous.slice();
        let [mask, off] = readVar(payload, 0), pop = 0;
        for (let m = mask; m !== 0n; m &= m - 1n) pop++;
        const single = pop === 1;
        for (let p = 0; p < MAX_PLANES; p++) {
            for (let l = 0; l < LAYERS; l++) {
                if ((mask & (1n << BigInt(p * LAYERS + l))) === 0n) continue;
                let slice;
                if (single) { slice = payload.subarray(off); off = payload.length; }
                else { const [len, n] = readVar(payload, off); off = n; slice = payload.subarray(off, off + Number(len)); off += Number(len); }
                while (grid.layers[l].length <= p) grid.layers[l].push(new Uint8Array(cells));
                if (previous && grid.flat[l] === previous[l]) grid.flat[l] = previous[l].slice();
                applyPlaneXor(grid.layers[l][p], slice, grid.flat?.[l], 8 * p);
            }
        }
    }

    function decodeBeatOp(b, off) {
        const op = b[off++];
        if (op === 0x01) {
            const [cnt, n] = readVar(b, off); off = n;
            const lines = [];
            for (let i = 0; i < Number(cnt); i++) { const [l, m] = decodeLineCompact(b, off); off = m; lines.push(l); }
            return [{ op, lines }, off];
        } else if (op === 0x02) {
            const ef = b[off++];
            const [len, n] = readVar(b, off); off = n;
            const text = dec.decode(b.subarray(off, off + Number(len))); off += Number(len);
            const spans = [];
            if (ef & 2) {
                const [sc, m] = readVar(b, off); off = m;
                let pe = 0;
                for (let i = 0; i < Number(sc); i++) { const [sp, k] = decodeSpan(pe, b, off); off = k; pe = sp.offset + sp.byteLen; spans.push(sp); }
            }
            return [{ op, text, spans, hardNl: (ef & 1) !== 0 }, off];
        } else if (op === 0x03) {
            const [lid, n1] = readVar(b, off); off = n1;
            const [pu, n2] = readVar(b, off); off = n2;
            const [ver, n3] = readVar(b, off); off = n3;
            const [line, n4] = decodeLineCompact(b, off); off = n4;
            line.version = Number(ver); line.prevUndo = Number(pu);
            return [{ op, lineId: Number(lid), line }, off];
        } else if (op === 0x04) {
            const [oc, n1] = readVar(b, off); off = n1;
            const [nc, n2] = readVar(b, off); off = n2;
            const [uo, n3] = readVar(b, off); off = n3;
            return [{ op, oldCount: Number(oc), newCount: Number(nc), undoOff: Number(uo) }, off];
        } else if (op === 0x05) {
            const [tag, n1] = readVar(b, off); off = n1;
            let openTail = undefined;
            if (tag & 1n) { const [tb, n2] = readVar(b, off); off = n2; openTail = Number(tb); }
            return [{ op, count: Number(tag >> 1n), openTail }, off];
        } else if (op === 0x06) {
            const [tag, n1] = readVar(b, off); off = n1;
            return [{ op, delta: Number(tag >> 1n), hardNl: (tag & 1n) !== 0n }, off];
        } else if (op === 0x07) {
            const [lid, n1] = readVar(b, off); off = n1;
            const [uo, n2] = readVar(b, off); off = n2;
            const [prefix, n3] = readVar(b, off); off = n3;
            const [ol, n4] = readVar(b, off); off = n4;
            const oldBytes = b.subarray(off, off + Number(ol)); off += Number(ol);
            const [nl, n5] = readVar(b, off); off = n5;
            const newBytes = b.subarray(off, off + Number(nl)); off += Number(nl);
            return [{ op, lineId: Number(lid), undoOff: Number(uo), prefix: Number(prefix), oldBytes, newBytes }, off];
        } else if (op === 0x10) {
            const newW = u16(b, off), newH = u16(b, off + 2), newRows = u16(b, off + 4), flags = b[off + 6]; off += 7;
            const [pu, n1] = readVar(b, off); off = n1;
            const [kl, n2] = readVar(b, off); off = n2;
            const kf = b.subarray(off, off + Number(kl)); off += Number(kl);
            return [{ op, newW, newH, newRows, flags, prevUndo: Number(pu), kf }, off];
        } else if (op === 0x11) {
            const [len, n] = readVar(b, off); off = n;
            const payload = b.subarray(off, off + Number(len)); off += Number(len);
            return [{ op, payload }, off];
        } else if (op === 0x12) {
            const df = b[off++];
            if ((df & 0x80) === 0) { const [bo, n] = readVar(b, off); off = n; return [{ op, domain: 0, byteOffset: Number(bo), flags: df & 0x7f }, off]; }
            const [r, n1] = readVar(b, off); off = n1;
            const [c, n2] = readVar(b, off); off = n2;
            return [{ op, domain: 1, row: Number(r), col: Number(c), flags: df & 0x7f }, off];
        } else if (op === 0x13) {
            const [cnt, n] = readVar(b, off); off = n;
            const pictures = [];
            for (let i = 0; i < Number(cnt); i++) {
                const subtick = b[off++];
                const [sl, m] = readVar(b, off); off = m + Number(sl);
                if (off > b.length) throw new Error('truncated subbeat');
                pictures.push({ subtick, payload: b.subarray(m, off) });
            }
            return [{ op, pictures }, off];
        } else if (op === 0x14) {
            const [cnt, n] = readVar(b, off); off = n + Number(cnt) * 8;
            return [{ op }, off];
        } else if (op === 0x15) {
            const [top, n1] = readVar(b, off); off = n1;
            const [bot, n2] = readVar(b, off); off = n2;
            const [zz, n3] = readVar(b, off); off = n3;
            const k = Number((zz >> 1n) ^ -(zz & 1n));
            const [len, n4] = readVar(b, off); off = n4;
            if (top > 65535n || bot > 65535n || zz > 65535n || len > BigInt(b.length - off)) throw new Error('invalid SpatialRotate');
            const payload = b.subarray(off, off + Number(len)); off += Number(len);
            return [{ op, top: Number(top), bot: Number(bot), k, payload }, off];
        }
        throw new Error('unknown beat op ' + op);
    }

    function decodeBeatRecord(src, off, beat) {
        const f = src[off++], rec = { beat, flags: f, mouseMode: null, kf: null, anchor: null, glyphs: null, glyphAdds: [], ops: [] };
        if (f & 8) rec.mouseMode = src[off++];
        if (f & 64) {
            const [delta, next] = readVar(src, off);
            if (delta >= (1n << 40n) || (f & 1)) throw new Error('invalid cursor delta');
            rec.cursorDelta = Number(delta);
            off = next;
        }
        if (f & 1) {
            const [lh, n1] = readVar(src, off); off = n1;
            const [tb, n2] = readVar(src, off); off = n2;
            const [uo, n3] = readVar(src, off); off = n3;
            const termRows = u16(src, off), termCols = u16(src, off + 2), spH = u16(src, off + 4), spFl = src[off + 6], mm = src[off + 7]; off += 8;
            const [sl, n4] = readVar(src, off); off = n4;
            const snap = src.subarray(off, off + Number(sl)); off += Number(sl);
            rec.kf = { lh: Number(lh), tb: Number(tb), uo: Number(uo), termRows, termCols, spH, spFl, mm, snap };
        } else if (f & 2) {
            const [lh, n1] = readVar(src, off); off = n1;
            const [tb, n2] = readVar(src, off); off = n2;
            const [uo, n3] = readVar(src, off); off = n3;
            const spW = u16(src, off), spH = u16(src, off + 2), spFl = src[off + 4]; off += 5;
            const [dl, n4] = readVar(src, off); off = n4;
            const diffKf = src.subarray(off, off + Number(dl)); off += Number(dl);
            const [pl, n5] = readVar(src, off); off = n5;
            const prevSp = src.subarray(off, off + Number(pl)); off += Number(pl);
            rec.anchor = { lh: Number(lh), tb: Number(tb), uo: Number(uo), spW, spH, spFl, diffKf, prevSp };
        }
        if (f & 4) {
            const k = src[off++];
            if (k === 1) {
                const [ep, n1] = readVar(src, off); off = n1;
                const [cnt, n2] = readVar(src, off); off = n2;
                const entries = [];
                for (let i = 0; i < Number(cnt); i++) { const [l, n3] = readVar(src, off); off = n3; entries.push(dec.decode(src.subarray(off, off + Number(l)))); off += Number(l); }
                rec.glyphs = { epoch: Number(ep), entries };
            } else {
                const [cnt, n1] = readVar(src, off); off = n1;
                for (let i = 0; i < Number(cnt); i++) {
                    const [id, n2] = readVar(src, off); off = n2;
                    const [l, n3] = readVar(src, off); off = n3;
                    rec.glyphAdds.push([Number(id), dec.decode(src.subarray(off, off + Number(l)))]); off += Number(l);
                }
            }
        }
        const [oc, no] = readVar(src, off); off = no;
        for (let i = 0; i < Number(oc); i++) { const [op, m] = decodeBeatOp(src, off); off = m; rec.ops.push(op); }
        return [rec, off];
    }

    function decodeDictSnapshot(b) {
        if (!b || !b.length) return null;
        const [ep, n1] = readVar(b, 0);
        const [cnt, n2] = readVar(b, n1);
        let off = n2;
        const entries = [];
        for (let i = 0; i < Number(cnt); i++) {
            const [l, m] = readVar(b, off); off = m;
            entries.push(dec.decode(b.subarray(off, off + Number(l))));
            off += Number(l);
        }
        return { epoch: Number(ep), entries };
    }

    function decodeHistorySlice(b) {
        if (!b || b.length < 10) throw new Error('truncated history slice');
        const startLine = u64(b, 0);
        let [osc8, off] = decodeOsc8Table(b, 8);
        const [cnt, n] = readVar(b, off); off = n;
        const lines = [];
        for (let i = 0; i < Number(cnt); i++) {
            const [line, m] = decodeLineCompact(b, off); off = m;
            lines.push(line);
        }
        return { startLine, osc8, lines };
    }

    function parseArchive(bytes, inflate) {
        if (dec.decode(bytes.subarray(0, 8)) !== 'PINOT002') throw new Error('not PINOT002');
        if (![2, 3, 4].includes(bytes[8])) throw new Error('unsupported PINOT002 version');
        const decomp = (raw, codec) => (codec === 0 ? raw : inflate(raw));
        const rows = u16(bytes, 10), cols = u16(bytes, 12), totalBeats = u64(bytes, 14);
        const lgOff = u64(bytes, bytes.length - 28), unOff = u64(bytes, bytes.length - 20), idxOff = u64(bytes, bytes.length - 12);
        const lgRaw = decomp(bytes.subarray(lgOff + 13, lgOff + 13 + u32(bytes, lgOff + 9)), bytes[lgOff + 4]);
        const logical = decodeLogicalArena(lgRaw);
        const undoRaw = decomp(bytes.subarray(unOff + 13, unOff + 13 + u32(bytes, unOff + 9)), bytes[unOff + 4]);
        const bCount = u32(bytes, idxOff + 4), blocks = [];
        for (let i = 0; i < bCount; i++) {
            const eo = idxOff + 8 + i * 20, bIdx = u32(bytes, eo), fOff = u64(bytes, eo + 4);
            const raw = decomp(bytes.subarray(fOff + 9, fOff + 9 + u32(bytes, fOff + 5)), bytes[fOff]);
            const fs = raw.length - BITMAP_BYTES * 2;
            const activeBm = raw.subarray(fs, fs + BITMAP_BYTES), kfBm = raw.subarray(fs + BITMAP_BYTES);
            const map = new Map();
            let pos = 20;
            for (let b = 0; b < BLOCK_BEATS; b++) {
                if (!bmGet(activeBm, b)) continue;
                const [rec, next] = decodeBeatRecord(raw, pos, b); pos = next;
                map.set(b, rec);
            }
            blocks.push({ index: bIdx, activeBm, kfBm, map });
        }
        return { rows, cols, totalBeats, blocks, logical, undoRaw };
    }

    function wrapLine(lineId, line, wPlay, clampBytes) {
        const w = Math.max(1, wPlay), raw = line.text || '';
        let clamped = raw;
        if (clampBytes !== undefined) {
            const bytes = enc.encode(raw);
            let end = Math.min(clampBytes, bytes.length);
            while (end > 0 && (bytes[end] & 0xc0) === 0x80) end--;
            clamped = dec.decode(bytes.subarray(0, end));
        }
        const spans = line.spans || [];
        if (!clamped.length) return [{ lineId, graphemeOff: 0, byteStart: 0, cells: [], spans }];
        const rows = [];
        let cur = [], col = 0, gOff = 0, rowStartG = 0, byteOff = 0, rowStartB = 0;
        for (const ch of clamped) {
            const cp = ch.codePointAt(0), blen = utf8CharLen(cp), cw = charWidth(cp);
            if (cw === 0) { gOff++; byteOff += blen; continue; }
            if (col > 0 && col + cw > w) {
                rows.push({ lineId, graphemeOff: rowStartG, byteStart: rowStartB, cells: cur, spans });
                cur = []; col = 0; rowStartG = gOff; rowStartB = byteOff;
            }
            cur.push({ ch, cw, gOff, byteOff });
            col += cw; gOff++; byteOff += blen;
        }
        rows.push({ lineId, graphemeOff: rowStartG, byteStart: rowStartB, cells: cur, spans });
        return rows;
    }

    function logicalCursorPos(line, byteOffset, wPlay) {
        const w = Math.max(1, wPlay), raw = line.text || '';
        let row = 0, col = 0, byteOff = 0;
        for (const ch of raw) {
            if (byteOff >= byteOffset) break;
            const cp = ch.codePointAt(0);
            byteOff += utf8CharLen(cp);
            const cw = charWidth(cp);
            if (cw === 0) continue;
            if (col > 0 && col + cw > w) { row++; col = 0; }
            col += cw;
            if (col >= w) { row++; col = 0; }
        }
        return [row, Math.min(col, w - 1)];
    }

    const api = {
        BLOCK_BEATS, ANCHOR_INTERVAL, BITMAP_BYTES, LAYERS, MAX_PLANES, BEAT_NS, ASCII,
        dec, enc, u16, u32, u64, u64Big, putU16, putU32, putU64, putVar, readVar,
        bmGet, bmPrev, bmNext, charWidth, utf8CharLen,
        decodeSpan, decodeLineCompact, decodeLogicalArena, decodeUndoEntries,
        applyPlaneXor, newGrid, rotateRows, applySpatialXor, decodeBeatOp,
        decodeBeatRecord, decodeDictSnapshot, decodeHistorySlice, parseArchive,
        wrapLine, logicalCursorPos,
    };
    root.thPinotCodec = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
