// Reads Pinot (PINOT001 / PNK1 / PNSB / PNIX) recordings in the browser
// with zero undo stack, exact symmetric planar XOR, and 2-tier radix-16 seek.
const thPinotRecording = inflate => {
    'use strict';
    const BLOCK_BEATS = 240, ANCHOR_INTERVAL = 16, BITMAP_BYTES = 30;
    const LAYERS = 6, MAX_PLANES = 4, BEAT_NS = 62500000;
    const ASCII = Array.from({length: 95}, (_, i) => String.fromCharCode(0x20 + i));

    const u16 = (b, o) => b[o] | (b[o + 1] << 8);
    const i16 = (b, o) => { const v = u16(b, o); return v & 0x8000 ? v - 0x10000 : v; };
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
    const dec = new TextDecoder();
    const bmGet = (bm, i) => ((bm[i >> 3] >> (i & 7)) & 1) !== 0;
    const bmPrev = (bm, from) => {
        for (let i = Math.min(from, BLOCK_BEATS - 1); i >= 0; i--) if (bmGet(bm, i)) return i;
        return -1;
    };
    const bmNext = (bm, from) => {
        for (let i = Math.max(0, from); i < BLOCK_BEATS; i++) if (bmGet(bm, i)) return i;
        return -1;
    };

    function applyPlaneXor(dst, src) {
        let off = 0, cur = 0;
        while (off < src.length) {
            const op = src[off++];
            if (op <= 0x7e) {
                cur += op + 1;
            } else if (op === 0x7f) {
                const [extra, n] = readVar(src, off); off = n;
                cur += Number(extra) + 128;
            } else if (op <= 0xdf) {
                const len = (op - 0x80) + 1;
                for (let k = 0; k < len; k++) dst[cur++] ^= src[off++];
            } else if (op <= 0xfe) {
                const rep = (op - 0xe0) + 3, val = src[off++];
                for (let k = 0; k < rep; k++) dst[cur++] ^= val;
            } else {
                const [extra, n] = readVar(src, off); off = n;
                const rep = Number(extra) + 34, val = src[off++];
                for (let k = 0; k < rep; k++) dst[cur++] ^= val;
            }
        }
    }

    function applyFrameXor(frame, payload) {
        if (!payload || !payload.length) return;
        let [mask, off] = readVar(payload, 0);
        let pop = 0;
        for (let m = mask; m !== 0n; m &= m - 1n) pop++;
        const single = pop === 1;
        const cells = frame.rows * frame.cols;
        for (let s = 0; s < 2; s++) {
            for (let l = 0; l < LAYERS; l++) {
                for (let p = 0; p < MAX_PLANES; p++) {
                    const bit = 1n << BigInt((s * LAYERS + l) * MAX_PLANES + p);
                    if ((mask & bit) === 0n) continue;
                    let slice;
                    if (single) {
                        slice = payload.subarray(off);
                        off = payload.length;
                    } else {
                        const [len, n] = readVar(payload, off); off = n;
                        slice = payload.subarray(off, off + Number(len));
                        off += Number(len);
                    }
                    const layer = frame.layers[s][l];
                    while (layer.length <= p) layer.push(new Uint8Array(cells));
                    applyPlaneXor(layer[p], slice);
                }
            }
        }
        syncLegacyScreens(frame);
    }

    function newFrame(rows, cols) {
        const layers = [
            Array.from({length: LAYERS}, () => []),
            Array.from({length: LAYERS}, () => []),
        ];
        const f = {
            rows, cols, active: 0, cursor: [0, 0, 1], layers,
            s: [Array.from({length: LAYERS}, () => new Uint32Array(rows * cols)),
                Array.from({length: LAYERS}, () => new Uint32Array(rows * cols))],
            mouse: [], extra: [0, 0, 0, 0, 0, 0],
        };
        return f;
    }

    function cloneFrame(f) {
        const nf = newFrame(f.rows, f.cols);
        nf.active = f.active;
        nf.cursor = [...f.cursor];
        for (let s = 0; s < 2; s++) {
            for (let l = 0; l < LAYERS; l++) {
                nf.layers[s][l] = f.layers[s][l].map(p => new Uint8Array(p));
                nf.s[s][l] = new Uint32Array(f.s[s][l]);
            }
        }
        return nf;
    }

    function syncLegacyScreens(f) {
        const cells = f.rows * f.cols;
        for (let s = 0; s < 2; s++) {
            for (let l = 0; l < LAYERS; l++) {
                const planes = f.layers[s][l];
                const dst = f.s[s][l];
                dst.fill(0);
                for (let p = 0; p < planes.length; p++) {
                    const pl = planes[p];
                    const sh = p * 8;
                    for (let i = 0; i < cells; i++) dst[i] |= pl[i] << sh;
                }
            }
        }
    }

    function shiftRows(f, top, bot, k) {
        const cols = f.cols, span = bot - top + 1, absK = Math.min(Math.abs(k), span);
        if (!absK) return;
        const start = top * cols, end = (bot + 1) * cols, dist = absK * cols;
        for (let l = 0; l < LAYERS; l++) {
            for (const pl of f.layers[f.active & 1][l]) {
                if (k > 0) { pl.copyWithin(start, start + dist, end); pl.fill(0, end - dist, end); }
                else { pl.copyWithin(start + dist, start, end - dist); pl.fill(0, start, start + dist); }
            }
        }
    }

    function decodeRowData(b, off) {
        const cols = u16(b, off), flags = b[off + 2]; off += 3;
        const wrapped = (flags & 1) !== 0, lmask = (flags >> 1) & 0x3f;
        const layers = Array.from({length: LAYERS}, () => null);
        for (let l = 0; l < LAYERS; l++) {
            if (!(lmask & (1 << l))) continue;
            const pcount = b[off++];
            const vals = new Uint32Array(cols);
            for (let p = 0; p < pcount; p++) {
                const [elen, n] = readVar(b, off); off = n;
                const pl = new Uint8Array(cols);
                applyPlaneXor(pl, b.subarray(off, off + Number(elen)));
                off += Number(elen);
                for (let c = 0; c < cols; c++) vals[c] |= pl[c] << (p * 8);
            }
            layers[l] = vals;
        }
        return [{cols, wrapped, layers}, off];
    }

    function unshiftRows(f, top, bot, k, evicted) {
        shiftRows(f, top, bot, -k);
        const span = bot - top + 1, count = Math.min(Math.abs(k), span);
        const base = k > 0 ? top : bot + 1 - count;
        for (let i = 0; i < count && i < evicted.length; i++) {
            const row = evicted[i], rOff = (base + i) * f.cols;
            for (let l = 0; l < LAYERS; l++) {
                const src = row.layers[l];
                if (!src) continue;
                for (let c = 0; c < f.cols && c < row.cols; c++) {
                    const v = src[c];
                    if (!v) continue;
                    const needed = v <= 0xff ? 1 : v <= 0xffff ? 2 : 3;
                    const layer = f.layers[f.active & 1][l];
                    while (layer.length < needed) layer.push(new Uint8Array(f.rows * f.cols));
                    for (let p = 0; p < needed; p++) layer[p][rOff + c] = (v >> (p * 8)) & 0xff;
                }
            }
        }
        syncLegacyScreens(f);
    }

    function decodeBeatRecord(src, off, beatInBlock) {
        const f = src[off++], f2 = src[off++];
        const rec = {beat: beatInBlock, flags: f, flags2: f2, cursor: null, scrolls: [], extra: null, glyphs: null, glyphAdds: [], payload: null, anchorPrev: null};
        if (f & 32) { rec.cursor = [u16(src, off), u16(src, off + 2), src[off + 4]]; off += 5; }
        if (f & 16) {
            const [scnt, n] = readVar(src, off); off = n;
            for (let i = 0; i < Number(scnt); i++) {
                const top = u16(src, off), bot = u16(src, off + 2), k = i16(src, off + 4), kind = src[off + 6]; off += 7;
                const [evOff, n1] = readVar(src, off); off = n1;
                const [ep, n2] = readVar(src, off); off = n2;
                const [wlen, n3] = readVar(src, off); off = n3 + Number(wlen);
                const [plen, n4] = readVar(src, off); off = n4;
                const patch = src.subarray(off, off + Number(plen)); off += Number(plen);
                rec.scrolls.push({top, bot, k, kind, evOff: Number(evOff), epoch: Number(ep), patch});
            }
        }
        if (f2 & 1) {
            const m = src[off++], e = {};
            if (m & 1) { e.mouseMode = src[off++]; }
            if (m & 2) { e.footerRows = u16(src, off); off += 2; }
            if (m & 4) { e.inheritedRows = u16(src, off); off += 2; }
            if (m & 8) { e.rows = u16(src, off); e.cols = u16(src, off + 2); off += 4; }
            if (m & 16) { e.active = src[off++]; }
            rec.extra = e;
        }
        if (f2 & 2) {
            const kind = src[off++];
            if (kind === 1) {
                const [ep, n1] = readVar(src, off); off = n1;
                const [cnt, n2] = readVar(src, off); off = n2;
                const entries = [];
                for (let i = 0; i < Number(cnt); i++) {
                    const [l, n3] = readVar(src, off); off = n3;
                    entries.push(dec.decode(src.subarray(off, off + Number(l))));
                    off += Number(l);
                }
                rec.glyphs = {epoch: Number(ep), entries};
            } else {
                const [cnt, n1] = readVar(src, off); off = n1;
                for (let i = 0; i < Number(cnt); i++) {
                    const [id, n2] = readVar(src, off); off = n2;
                    const [l, n3] = readVar(src, off); off = n3;
                    rec.glyphAdds.push([Number(id), dec.decode(src.subarray(off, off + Number(l)))]);
                    off += Number(l);
                }
            }
        }
        const [plen, np] = readVar(src, off); off = np;
        rec.payload = src.subarray(off, off + Number(plen)); off += Number(plen);
        if (f2 & 16) {
            const [aplen, na] = readVar(src, off); off = na;
            rec.anchorPrev = src.subarray(off, off + Number(aplen)); off += Number(aplen);
        }
        if (f & 128) {
            const [scnt, ns] = readVar(src, off); off = ns;
            for (let i = 0; i < Number(scnt); i++) { off++; const [sl, n1] = readVar(src, off); off = n1 + Number(sl); }
        }
        if (f & 64) {
            const [mcnt, nm] = readVar(src, off); off = nm + Number(mcnt) * 8;
        }
        return [rec, off];
    }

    function decomp(raw, codec, rawLen) {
        return codec === 0 ? raw : inflate(raw);
    }

    function parseArchive(bytes) {
        if (dec.decode(bytes.subarray(0, 8)) !== 'PINOT001') throw new Error('not PINOT001');
        const rows = u16(bytes, 10), cols = u16(bytes, 12), totalBeats = u64(bytes, 14);
        const sbOff = u64(bytes, bytes.length - 20), idxOff = u64(bytes, bytes.length - 12);
        const sbCodec = bytes[sbOff + 4], sbRawLen = u32(bytes, sbOff + 5), sbCompLen = u32(bytes, sbOff + 9);
        const sbRaw = decomp(bytes.subarray(sbOff + 13, sbOff + 13 + sbCompLen), sbCodec, sbRawLen);
        const batches = [];
        let so = 2;
        const [bcnt, sn] = readVar(sbRaw, so); so = sn;
        for (let i = 0; i < Number(bcnt); i++) {
            const kind = sbRaw[so++];
            const [ep, n1] = readVar(sbRaw, so); so = n1;
            const [rcnt, n2] = readVar(sbRaw, so); so = n2;
            const evRows = [];
            for (let r = 0; r < Number(rcnt); r++) { const [rd, n3] = decodeRowData(sbRaw, so); so = n3; evRows.push(rd); }
            batches.push({kind, epoch: Number(ep), rows: evRows});
        }
        const bCount = u32(bytes, idxOff + 4), blocks = [];
        for (let i = 0; i < bCount; i++) {
            const eo = idxOff + 8 + i * 20;
            const bIdx = u32(bytes, eo), fOff = u64(bytes, eo + 4);
            const bc = bytes[fOff], rl = u32(bytes, fOff + 1), cl = u32(bytes, fOff + 5);
            const raw = decomp(bytes.subarray(fOff + 9, fOff + 9 + cl), bc, rl);
            const fs = raw.length - BITMAP_BYTES * 2;
            const activeBm = raw.subarray(fs, fs + BITMAP_BYTES), kfBm = raw.subarray(fs + BITMAP_BYTES);
            const map = new Map();
            let pos = 20;
            for (let b = 0; b < BLOCK_BEATS; b++) {
                if (!bmGet(activeBm, b)) continue;
                const [rec, next] = decodeBeatRecord(raw, pos, b);
                pos = next;
                map.set(b, rec);
            }
            blocks.push({index: bIdx, activeBm, kfBm, map});
        }
        return {rows, cols, totalBeats, blocks, batches};
    }

    return class PinotRecording {
        constructor(bytes) {
            this.arch = parseArchive(bytes);
            this.endNs = this.arch.totalBeats * BEAT_NS;
            this.f = newFrame(this.arch.rows, this.arch.cols);
            this.glyphs = ['', ...ASCII];
            this.all = true;
            this.rows = new Uint8Array(0);
            this.show(0);
        }
        applyRec(rec) {
            if (rec.extra) {
                if (rec.extra.rows && rec.extra.cols) this.f = newFrame(rec.extra.rows, rec.extra.cols);
                if (rec.extra.active !== undefined) this.f.active = rec.extra.active & 1;
            }
            if (rec.glyphs) this.glyphs = ['', ...ASCII, ...rec.glyphs.entries];
            else for (const [id, txt] of rec.glyphAdds) this.glyphs[id] = txt;
            if (rec.flags & 1) {
                const act = this.f.active;
                this.f = newFrame(this.f.rows, this.f.cols);
                this.f.active = act;
            } else {
                for (const sc of rec.scrolls) shiftRows(this.f, sc.top, sc.bot, sc.k);
            }
            applyFrameXor(this.f, rec.payload);
            if (rec.cursor) this.f.cursor = rec.cursor;
        }
        seekBeat(target) {
            const blocks = this.arch.blocks;
            if (!blocks.length) return;
            const tBlk = Math.floor(target / BLOCK_BEATS), tIn = target % BLOCK_BEATS;
            let tPos = blocks.findIndex(b => b.index === tBlk);
            if (tPos < 0) tPos = blocks.length - 1;
            let kfPos = tPos, kfIn = bmPrev(blocks[tPos].kfBm, tIn);
            while (kfIn < 0 && kfPos > 0) { kfPos--; kfIn = bmPrev(blocks[kfPos].kfBm, BLOCK_BEATS - 1); }
            if (kfIn < 0) return;
            const kfRec = blocks[kfPos].map.get(kfIn);
            this.applyRec(kfRec);
            const refs = [];
            for (let bp = kfPos; bp < blocks.length; bp++) {
                const blk = blocks[bp], base = blk.index * BLOCK_BEATS;
                if (base > target + ANCHOR_INTERVAL) break;
                let cur = bp === kfPos ? kfIn + 1 : 0;
                while (cur < BLOCK_BEATS) {
                    const bit = bmNext(blk.activeBm, cur);
                    if (bit < 0) break;
                    const abs = base + bit;
                    if (abs > target + ANCHOR_INTERVAL) break;
                    refs.push([abs, blk.map.get(bit)]);
                    cur = bit + 1;
                }
            }
            const kfFrame = cloneFrame(this.f);
            let aIdx = -1;
            for (let i = 0; i < refs.length; i++) if ((refs[i][1].flags & 2) && refs[i][0] <= target) aIdx = i;
            if (aIdx >= 0) { this.f = kfFrame; applyFrameXor(this.f, refs[aIdx][1].payload); }
            for (let i = aIdx + 1; i < refs.length; i++) {
                if (refs[i][0] > target) break;
                this.applyRec(refs[i][1]);
            }
            this.all = true;
        }
        show(seconds) { this.seekBeat(Math.max(0, Math.floor(seconds * 16))); }
        width() { return this.arch.cols; }
    };
};
if (typeof module !== 'undefined') module.exports = thPinotRecording;
