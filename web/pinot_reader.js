// Reads Pinot v2.0 (PINOT002 / PNK2 / PNLG / PNUN / PNIX) Quad-Stream Split-Plane
// recordings in the browser with dynamic W_play reflow, East Asian wide-grapheme
// wrapping, top-down Y_spatial placement, and (lineId, graphemeOffset) resize anchors.
const thPinotRecording = inflate => {
    'use strict';
    const BLOCK_BEATS = 240, ANCHOR_INTERVAL = 16, BITMAP_BYTES = 30;
    const LAYERS = 6, MAX_PLANES = 4, BEAT_NS = 62500000;
    const ASCII = Array.from({length: 95}, (_, i) => String.fromCharCode(0x20 + i));
    const dec = new TextDecoder();
    const enc = new TextEncoder();

    const u16 = (b, o) => b[o] | (b[o + 1] << 8);
    const u32 = (b, o) => (b[o] | (b[o + 1] << 8) | (b[o + 2] << 16) | (b[o + 3] << 24)) >>> 0;
    const u64 = (b, o) => Number(BigInt(u32(b, o)) | (BigInt(u32(b, o + 4)) << 32n));
    const readVar = (b, o) => {
        let v = 0n, s = 0n, i = o;
        while (i < b.length) {
            const x = b[i++];
            v |= BigInt(x & 0x7f) << s;
            if ((x & 0x80) === 0) return [v, i];
            s += 7n;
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

    // East Asian / Emoji display width helper (0 = combining, 2 = wide, 1 = normal).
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

    function decodeLogicalArena(b) {
        const inherited = u16(b, 0);
        let [ocnt, off] = readVar(b, 2);
        const osc8 = [''];
        for (let i = 0; i < Number(ocnt); i++) {
            const [l, n] = readVar(b, off); off = n;
            osc8.push(dec.decode(b.subarray(off, off + Number(l)))); off += Number(l);
        }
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

    function applyPlaneXor(dst, src) {
        let off = 0, cur = 0;
        while (off < src.length) {
            const op = src[off++];
            if (op <= 0x7e) cur += op + 1;
            else if (op === 0x7f) { const [ex, n] = readVar(src, off); off = n; cur += Number(ex) + 128; }
            else if (op <= 0xdf) { const len = (op - 0x80) + 1; for (let k = 0; k < len; k++) dst[cur++] ^= src[off++]; }
            else if (op <= 0xfe) { const rep = (op - 0xe0) + 3, v = src[off++]; for (let k = 0; k < rep; k++) dst[cur++] ^= v; }
            else { const [ex, n] = readVar(src, off); off = n; const rep = Number(ex) + 34, v = src[off++]; for (let k = 0; k < rep; k++) dst[cur++] ^= v; }
        }
    }

    function newGrid(rows, cols) {
        return { rows, cols, layers: Array.from({length: LAYERS}, () => []) };
    }

    function rotateRows(grid, top, bot, k) {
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
                applyPlaneXor(grid.layers[l][p], slice);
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
                const [sl, m] = readVar(b, off);
                off = m + Number(sl);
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
            if (top > 65535n || bot > 65535n || zz > 65535n || len > BigInt(b.length - off))
                throw new Error("invalid SpatialRotate");
            const payload = b.subarray(off, off + Number(len)); off += Number(len);
            return [{ op, top: Number(top), bot: Number(bot), k, payload }, off];
        }
        throw new Error('unknown beat op ' + op);
    }

    function decodeBeatRecord(src, off, beat) {
        const f = src[off++], rec = { beat, flags: f, mouseMode: null, kf: null, anchor: null, glyphs: null, glyphAdds: [], ops: [] };
        if (f & 8) rec.mouseMode = src[off++];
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

    const decomp = (raw, codec) => (codec === 0 ? raw : inflate(raw));

    function parseArchive(bytes) {
        if (dec.decode(bytes.subarray(0, 8)) !== 'PINOT002') throw new Error('not PINOT002');
        if (bytes[8] !== 2 && bytes[8] !== 3) throw new Error('unsupported PINOT002 version');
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

    function utf8CharLen(cp) {
        return cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
    }

    // Wrap a single LineRecord to `wPlay` columns with East Asian wide-grapheme padding.
    function wrapLine(lineId, line, wPlay, clampBytes) {
        const w = Math.max(1, wPlay);
        const raw = line.text || '';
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
            const cp = ch.codePointAt(0);
            const blen = utf8CharLen(cp);
            const cw = charWidth(cp);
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
        const w = Math.max(1, wPlay);
        const raw = line.text || '';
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

    return class PinotRecording {
        constructor(bytes) {
            this.arch = parseArchive(bytes);
            this.endNs = this.arch.totalBeats * BEAT_NS;
            this.wPlay = this.arch.cols;
            this.hPlay = this.arch.rows;
            this.scrollUp = 0;
            this.resetPicture();
            this.f = { rows: this.hPlay, cols: this.wPlay, active: 0, cursor: [0, 0, 1], s: [[], []], ySpatial: 0, visibleSpatial: 0 };
            this.all = true;
            this.show(0);
        }
        resetPicture() {
            this.lineOv = new Map();
            this.wrapCache = new Map();
            this.logicalHead = 0;
            this.tailBytes = 0;
            this.mouseMode = 0;
            this.spH = 0; this.spFl = 0;
            this.grid = newGrid(0, this.arch.cols);
            this.cursor = { domain: 0, byteOffset: 0, row: 0, col: 0, flags: 1 };
            this.glyphs = ['', ...ASCII];
            this.glyphIdx = new Map(this.glyphs.map((g, i) => [g, i]));
        }
        internGlyph(ch) {
            let id = this.glyphIdx.get(ch);
            if (id !== undefined) return id;
            id = this.glyphs.length;
            this.glyphs.push(ch);
            this.glyphIdx.set(ch, id);
            return id;
        }
        getLine(id) { return this.lineOv.get(id) || this.arch.logical.lines[id]; }
        wrapCached(id, line, wPlay, clamp) {
            const ver = line.version || 0;
            const hit = this.wrapCache.get(id);
            if (hit && hit.line === line && hit.version === ver && hit.wPlay === wPlay && hit.clamp === clamp) {
                return hit.rows;
            }
            const rows = wrapLine(id, line, wPlay, clamp);
            this.wrapCache.set(id, { line, version: ver, wPlay, clamp, rows });
            return rows;
        }
        unwindUndo(minOff) {
            this.lineOv.clear();
            const entries = decodeUndoEntries(this.arch.undoRaw, minOff);
            for (let i = entries.length - 1; i >= 0; i--) {
                const e = entries[i];
                if (e.kind === 1) this.lineOv.set(e.lineId, e.line);
                else if (e.kind === 2) {
                    for (let id = e.newHead; id < e.oldHead; id++) {
                        const base = this.arch.logical.lines[id];
                        if (base) this.lineOv.set(id, { ...base, truncated: false });
                    }
                } else if (e.kind === 4) {
                    const cur = this.getLine(e.lineId);
                    if (cur) {
                        const raw = enc.encode(cur.text);
                        const merged = new Uint8Array(e.prefix + e.oldBytes.length + Math.max(0, raw.length - e.prefix - e.newLen));
                        merged.set(raw.subarray(0, e.prefix), 0);
                        merged.set(e.oldBytes, e.prefix);
                        merged.set(raw.subarray(e.prefix + e.newLen), e.prefix + e.oldBytes.length);
                        this.lineOv.set(e.lineId, { ...cur, version: Math.max(0, (cur.version || 0) - 1), text: dec.decode(merged) });
                    }
                }
            }
        }
        applyRec(rec) {
            this.mouseMode = rec.kf?.mm ?? rec.mouseMode ?? this.mouseMode;
            if (rec.glyphs) {
                this.glyphs = ['', ...ASCII, ...rec.glyphs.entries];
                this.glyphIdx = new Map(this.glyphs.map((g, i) => [g, i]));
            } else for (const [id, txt] of rec.glyphAdds) { this.glyphs[id] = txt; this.glyphIdx.set(txt, id); }
            if (rec.kf) {
                this.logicalHead = rec.kf.lh; this.tailBytes = rec.kf.tb;
                this.spH = rec.kf.spH; this.spFl = rec.kf.spFl;
                this.grid = newGrid(rec.kf.spH, rec.kf.termCols);
                applySpatialXor(this.grid, rec.kf.snap);
                for (const op of rec.ops) if (op.op === 0x12) this.cursor = op;
                return;
            }
            if (rec.anchor && rec.anchor.prevSp.length && !rec.ops.some(o => o.op === 0x11)) {
                applySpatialXor(this.grid, rec.anchor.prevSp);
            }
            for (const op of rec.ops) {
                if (op.op === 0x01) for (const l of op.lines) { this.lineOv.set(this.logicalHead++, l); this.tailBytes = enc.encode(l.text).length; }
                else if (op.op === 0x02 && this.logicalHead > 0) {
                    const id = this.logicalHead - 1, prev = this.getLine(id) || { text: '', spans: [], hardNl: false, version: 0 };
                    const base = enc.encode(prev.text).length;
                    const spans = prev.spans ? prev.spans.slice() : [];
                    for (const sp of op.spans || []) spans.push({ ...sp, offset: sp.offset + base });
                    const l = { ...prev, version: (prev.version || 0) + 1, text: prev.text + op.text, spans, hardNl: prev.hardNl || op.hardNl };
                    this.lineOv.set(id, l); this.tailBytes = enc.encode(l.text).length;
                } else if (op.op === 0x03) {
                    this.lineOv.set(op.lineId, op.line);
                    if (op.lineId + 1 === this.logicalHead) this.tailBytes = enc.encode(op.line.text).length;
                }
                else if (op.op === 0x04) for (let id = op.newCount; id < op.oldCount; id++) { const b = this.getLine(id); if (b) this.lineOv.set(id, { ...b, truncated: true }); }
                else if (op.op === 0x05) {
                    this.logicalHead += op.count;
                    if (op.openTail !== undefined) this.tailBytes = op.openTail;
                    else { const tl = this.getLine(this.logicalHead - 1); this.tailBytes = tl ? enc.encode(tl.text).length : 0; }
                } else if (op.op === 0x06) { this.tailBytes += op.delta; }
                else if (op.op === 0x07) {
                    const cur = this.getLine(op.lineId);
                    if (cur) {
                        const raw = enc.encode(cur.text);
                        const merged = new Uint8Array(op.prefix + op.newBytes.length + Math.max(0, raw.length - op.prefix - op.oldBytes.length));
                        merged.set(raw.subarray(0, op.prefix), 0);
                        merged.set(op.newBytes, op.prefix);
                        merged.set(raw.subarray(op.prefix + op.oldBytes.length), op.prefix + op.newBytes.length);
                        this.lineOv.set(op.lineId, { ...cur, version: (cur.version || 0) + 1, text: dec.decode(merged) });
                        if (op.lineId + 1 === this.logicalHead) this.tailBytes = merged.length;
                    }
                }
                else if (op.op === 0x10) { this.spH = op.newH; this.spFl = op.flags; this.grid = newGrid(op.newH, op.newW); applySpatialXor(this.grid, op.kf); }
                else if (op.op === 0x11) applySpatialXor(this.grid, op.payload);
                else if (op.op === 0x15) { rotateRows(this.grid, op.top, op.bot, op.k); applySpatialXor(this.grid, op.payload); }
                else if (op.op === 0x12) this.cursor = op;
            }
        }
        seekBeat(target) {
            const blocks = this.arch.blocks;
            if (!blocks.length) { this.compose(); return; }
            const tBlk = Math.floor(target / BLOCK_BEATS), tIn = target % BLOCK_BEATS;
            // PNIX omits silent blocks. Find the last block at or before the target.
            let lo = 0, hi = blocks.length;
            while (lo < hi) {
                const mid = Math.floor((lo + hi) / 2);
                if (blocks[mid].index <= tBlk) lo = mid + 1;
                else hi = mid;
            }
            const tPos = lo - 1;
            if (tPos < 0) { this.resetPicture(); this.compose(); return; }
            let kfPos = tPos, kfIn = bmPrev(blocks[tPos].kfBm, blocks[tPos].index === tBlk ? tIn : BLOCK_BEATS - 1);
            while (kfIn < 0 && kfPos > 0) { kfPos--; kfIn = bmPrev(blocks[kfPos].kfBm, BLOCK_BEATS - 1); }
            if (kfIn < 0) { this.resetPicture(); this.compose(); return; }
            const kfRec = blocks[kfPos].map.get(kfIn);
            this.unwindUndo(kfRec.kf ? kfRec.kf.uo : 0);
            this.applyRec(kfRec);
            const refs = [];
            for (let bp = kfPos; bp <= tPos; bp++) {
                const blk = blocks[bp], base = blk.index * BLOCK_BEATS;
                let cur = bp === kfPos ? kfIn + 1 : 0;
                while (cur < BLOCK_BEATS) {
                    const bit = bmNext(blk.activeBm, cur);
                    if (bit < 0 || base + bit > target) break;
                    refs.push([base + bit, blk.map.get(bit)]); cur = bit + 1;
                }
            }
            let aIdx = -1;
            for (let i = 0; i < refs.length; i++) if (refs[i][1].anchor) aIdx = i;
            if (aIdx >= 0) {
                for (let i = 0; i <= aIdx; i++) {
                    const rec = refs[i][1];
                    this.mouseMode = rec.mouseMode ?? this.mouseMode;
                    for (const op of rec.ops) if (op.op === 0x12) this.cursor = op;
                    for (const [id, txt] of rec.glyphAdds) { this.glyphs[id] = txt; this.glyphIdx.set(txt, id); }
                }
                const an = refs[aIdx][1].anchor;
                this.unwindUndo(an.uo);
                this.logicalHead = an.lh; this.tailBytes = an.tb;
                this.spH = an.spH; this.spFl = an.spFl;
                // Glyph additions leave the freshly decoded keyframe grid intact.
                applySpatialXor(this.grid, an.diffKf);
            }
            for (let i = aIdx + 1; i < refs.length; i++) this.applyRec(refs[i][1]);
            this.compose();
            this.all = true;
        }
        compose() {
            const w = this.wPlay, h = this.hPlay, cells = w * h;
            const scr = Array.from({length: LAYERS}, () => new Uint32Array(cells));
            const alt = (this.spFl & 1) !== 0, pinned = (this.spFl & 2) !== 0;
            const cFlags = this.cursor.flags !== undefined ? this.cursor.flags : 1;
            if (alt) {
                this.blitSpatial(scr, 0, h, w);
                const cr = Math.min(Math.max(0, h - 1), this.cursor.row || 0);
                const cc = Math.min(Math.max(0, w - 1), this.cursor.col || 0);
                this.f = { rows: h, cols: w, active: 0, row: cr, col: cc, flags: cFlags, cursor: [cr, cc, cFlags], s: [scr, scr], ySpatial: 0, visibleSpatial: Math.min(h, this.spH) };
                return this.f;
            }
            const hLog = Math.max(0, h - this.spH);
            const allWrapped = [];
            let tailLine = null, tailWrapCount = 0;
            for (let id = 0; id < this.logicalHead; id++) {
                const l = this.getLine(id);
                if (!l || l.truncated) continue;
                const clamp = id === this.logicalHead - 1 ? this.tailBytes : undefined;
                const rows = this.wrapCached(id, l, w, clamp);
                for (const wr of rows) allWrapped.push(wr);
                tailLine = l;
                tailWrapCount = rows.length;
            }
            const rWrapped = allWrapped.length;
            const endIdx = Math.max(0, rWrapped - this.scrollUp);
            const startIdx = Math.max(0, endIdx - hLog);
            for (let r = startIdx; r < endIdx; r++) {
                const wr = allWrapped[r], rowBase = (r - startIdx) * w;
                const spans = wr.spans || [];
                let si = 0, col = 0;
                for (const c of wr.cells) {
                    if (col + c.cw > w) break;
                    while (si < spans.length && spans[si].offset + spans[si].byteLen <= c.byteOff) si++;
                    const sp = si < spans.length && c.byteOff >= spans[si].offset && c.byteOff < spans[si].offset + spans[si].byteLen ? spans[si] : null;
                    const fg = sp ? sp.fg : 0, bg = sp ? sp.bg : 0, attrs = sp ? sp.attrs : 0, ul = sp ? sp.ul : 0, link = sp ? sp.linkId : 0;
                    const gid = (c.ch === ' ' && bg === 0 && attrs === 0 && link === 0) ? 0 : this.internGlyph(c.ch);
                    const idx = rowBase + col;
                    scr[0][idx] = gid;
                    scr[1][idx] = fg;
                    scr[2][idx] = bg;
                    scr[3][idx] = c.cw === 2 ? (attrs | 0x0800) : attrs;
                    scr[4][idx] = ul;
                    scr[5][idx] = link;
                    if (c.cw === 2 && col + 1 < w) {
                        scr[0][idx + 1] = 0;
                        scr[1][idx + 1] = fg;
                        scr[2][idx + 1] = bg;
                        scr[3][idx + 1] = attrs | 0x1000;
                        scr[4][idx + 1] = ul;
                        scr[5][idx + 1] = link;
                    }
                    col += c.cw;
                }
            }
            const yBase = pinned ? hLog : Math.min(rWrapped, hLog);
            const ySp = yBase + this.scrollUp;
            const visSp = Math.max(0, this.spH - this.scrollUp);
            if (visSp > 0 && ySp < h) this.blitSpatial(scr, ySp, visSp, w);
            this._wrapped = allWrapped;
            this._topRow = startIdx;
            let cr = 0, cc = 0;
            if (this.cursor.domain === 1) {
                cr = Math.min(Math.max(0, h - 1), ySp + (this.cursor.row || 0));
                cc = Math.min(Math.max(0, w - 1), this.cursor.col || 0);
            } else if (tailLine) {
                const [lr, lc] = logicalCursorPos(tailLine, this.cursor.byteOffset || 0, w);
                const absRow = (rWrapped - tailWrapCount) + lr;
                cr = Math.min(Math.max(0, h - 1), Math.max(0, absRow - startIdx));
                cc = Math.min(Math.max(0, w - 1), lc);
            }
            this.f = { rows: h, cols: w, active: 0, row: cr, col: cc, flags: cFlags, cursor: [cr, cc, cFlags], s: [scr, scr], ySpatial: yBase, visibleSpatial: visSp, rWrapped };
            return this.f;
        }
        blitSpatial(scr, yDst, maxRows, wPlay) {
            const cr = Math.min(maxRows, this.grid.rows, this.hPlay - yDst);
            const cc = Math.min(wPlay, this.grid.cols);
            for (let r = 0; r < cr; r++) {
                for (let c = 0; c < cc; c++) {
                    const si = r * this.grid.cols + c, di = (yDst + r) * wPlay + c;
                    for (let l = 0; l < LAYERS; l++) {
                        let v = 0;
                        const planes = this.grid.layers[l];
                        for (let p = 0; p < planes.length; p++) v |= planes[p][si] << (p * 8);
                        scr[l][di] = v;
                    }
                }
            }
        }
        // Resize playback viewport while keeping (anchorLineId, anchorGraphemeOffset) pinned at row 0 when scrollUp > 0.
        resizeViewport(newW, newH) {
            let anchor = null;
            if (this.scrollUp > 0 && this._wrapped && this._wrapped[this._topRow]) {
                const top = this._wrapped[this._topRow];
                anchor = [top.lineId, top.graphemeOff];
            }
            this.wPlay = Math.max(1, newW);
            this.hPlay = Math.max(1, newH);
            if (anchor) {
                const hLog = Math.max(0, this.hPlay - this.spH);
                const rebuilt = [];
                for (let id = 0; id < this.logicalHead; id++) {
                    const l = this.getLine(id);
                    if (!l || l.truncated) continue;
                    const clamp = id === this.logicalHead - 1 ? this.tailBytes : undefined;
                    for (const wr of this.wrapCached(id, l, this.wPlay, clamp)) rebuilt.push(wr);
                }
                let hit = 0;
                for (let i = 0; i < rebuilt.length; i++) {
                    if (rebuilt[i].lineId === anchor[0] && rebuilt[i].graphemeOff <= anchor[1]) hit = i;
                }
                this.scrollUp = Math.max(0, rebuilt.length - hit - hLog);
            }
            return this.compose();
        }
        seekSubbeat(beat, sub) {
            const block = this.arch.blocks.find(b => b.index === Math.floor(beat / BLOCK_BEATS));
            const rec = block?.map.get(beat % BLOCK_BEATS);
            const count = rec?.ops.reduce((n, op) => n + (op.pictures?.length || 0), 0) || 0;
            let index = Math.floor((sub & 63) * (count + 1) / 64);
            if (index >= count || (sub & 63) === 63) return this.seekBeat(beat);

            // Subbeat XORs start at the previous picture. Each resize resets
            // their base to blank, independently of the beat-end keyframe.
            this.seekBeat(beat ? beat - 1 : 0);
            if (!beat) {
                const resize = rec.ops.find(op => op.op === 0x10);
                const old = resize?.prevUndo && decodeUndoEntries(this.arch.undoRaw, resize.prevUndo)[0];
                if (old?.kind === 3) {
                    this.spH = old.oldH;
                    this.spFl = old.oldFl;
                    this.grid = newGrid(old.oldH, old.oldW);
                } else this.grid = newGrid(this.spH, this.grid.cols);
            }
            for (const [id, txt] of rec.glyphAdds) {
                this.glyphs[id] = txt;
                this.glyphIdx.set(txt, id);
            }
            for (const op of rec.ops) {
                if (op.op === 0x10) {
                    this.spH = op.newH;
                    this.spFl = op.flags;
                    this.grid = newGrid(op.newH, op.newW);
                } else if (op.op === 0x13) {
                    for (const picture of op.pictures) {
                        applySpatialXor(this.grid, picture.payload);
                        if (index-- === 0) {
                            this.compose();
                            this.all = true;
                            return;
                        }
                    }
                }
            }
        }
        show(seconds) {
            const tick = Math.max(0, Math.floor(seconds * 1024));
            this.seekSubbeat(Math.floor(tick / 64), tick % 64);
        }
        width() { return this.wPlay; }
    };
};
if (typeof module !== 'undefined') module.exports = thPinotRecording;
