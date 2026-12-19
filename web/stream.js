// Browser & Node Format 6 live streaming decoder (`THSTRM06` / `T6` + CRC32C)
// and transport-agnostic keyboard/mouse/paste/resize backchannel encoder.
(function (root) {
    'use strict';

    const LAYERS = 6, MAX_CELLS = 1 << 22;
    const mouse = typeof thMouse !== 'undefined' ? thMouse : require('./mouse.js');
    const utf8 = new TextDecoder();
    const utf8Enc = new TextEncoder();

    const CRC_TABLE = (() => {
        const t = new Uint32Array(256);
        for (let i = 0; i < 256; i++) {
            let c = i;
            for (let b = 0; b < 8; b++) c = (c & 1) ? ((c >>> 1) ^ 0x82f63b78) : (c >>> 1);
            t[i] = c >>> 0;
        }
        return t;
    })();

    function crc32c(bytes, previous = 0) {
        let crc = previous ^ 0xffffffff;
        for (let i = 0; i < bytes.length; i++) {
            crc = CRC_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
        }
        return (crc ^ 0xffffffff) >>> 0;
    }

    function putVar(out, n) {
        let v = BigInt(n);
        while (v >= 128n) {
            out.push(Number(v & 127n) | 128);
            v >>= 7n;
        }
        out.push(Number(v));
    }

    function putU16(out, v) { out.push(v & 255, (v >>> 8) & 255); }
    function putU32(out, v) { out.push(v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255); }
    function putU64(out, big) {
        let v = BigInt(big);
        for (let i = 0; i < 8; i++) { out.push(Number(v & 255n)); v >>= 8n; }
    }
    function putBytes(out, b) {
        putVar(out, b.length);
        for (let i = 0; i < b.length; i++) out.push(b[i]);
    }

    function wrapPacket(tag, payload) {
        const body = payload instanceof Uint8Array ? payload : new Uint8Array(payload);
        const frame = new Uint8Array(12 + body.length);
        frame.set([0x54, 0x36, tag, 0]);
        const dv = new DataView(frame.buffer);
        dv.setUint32(4, body.length, true);
        dv.setUint32(8, crc32c(body, crc32c(frame.subarray(0, 8))), true);
        frame.set(body, 12);
        return frame;
    }

    function encodeClientHello(opts) {
        const o = opts || {};
        const out = [];
        out.push((o.wantBootstrap !== false ? 1 : 0) | (o.readonly ? 2 : 0));
        putU16(out, o.rows || 24);
        putU16(out, o.cols || 80);
        return wrapPacket(0x81, out);
    }

    const KEY_TAGS = {
        Enter: 1, Tab: 2, Backspace: 3, Escape: 4,
        ArrowUp: 5, Up: 5, ArrowDown: 6, Down: 6,
        ArrowRight: 7, Right: 7, ArrowLeft: 8, Left: 8,
        Home: 9, End: 10, PageUp: 11, PageDown: 12,
        Insert: 13, Delete: 14,
    };

    function modBits(m) {
        if (!m) return 0;
        return (m.shift || m.shiftKey ? 1 : 0) | ((m.alt || m.altKey ? 1 : 0) << 1) | ((m.ctrl || m.ctrlKey ? 1 : 0) << 2);
    }

    function encodeKeyInput(key, mods) {
        const out = [1, modBits(mods)];
        if (KEY_TAGS[key] !== undefined) {
            out.push(KEY_TAGS[key]);
        } else if (/^F([1-9]|1[0-2])$/.test(key)) {
            out.push(15, Number(key.slice(1)));
        } else {
            const chars = Array.from(String(key));
            if (chars.length !== 1) return null;
            out.push(0);
            putU32(out, chars[0].codePointAt(0));
        }
        return wrapPacket(0x82, out);
    }

    const MOUSE_KINDS = {
        press: 0, release: 1, drag: 2, move: 3,
        wheelUp: 4, wheelDown: 5, wheelLeft: 6, wheelRight: 7,
    };

    function encodeMouseInput(kind, col, row, button, mods) {
        const k = typeof kind === 'number' ? kind : (MOUSE_KINDS[kind] ?? 3);
        const btn = button === 'middle' || button === 1 ? 1 : (button === 'right' || button === 2 ? 2 : 0);
        const out = [2, modBits(mods), k, btn];
        putU16(out, Math.max(0, Math.min(65535, col | 0)));
        putU16(out, Math.max(0, Math.min(65535, row | 0)));
        return wrapPacket(0x82, out);
    }

    function encodeMouseBatch(batchBytes) {
        const b = batchBytes instanceof Uint8Array ? batchBytes : new Uint8Array(batchBytes);
        const out = [5];
        putBytes(out, b);
        return wrapPacket(0x82, out);
    }

    function createMouseLink() {
        const link = mouse.createLink();
        return {
            ...link,
            flushPacket() {
                const batch = link.flushBatch();
                return batch ? encodeMouseBatch(batch) : null;
            },
        };
    }

    function encodePasteInput(textOrBytes) {
        const b = typeof textOrBytes === 'string' ? utf8Enc.encode(textOrBytes) : textOrBytes;
        const out = [3];
        putBytes(out, b);
        return wrapPacket(0x82, out);
    }

    function encodeResizeInput(rows, cols) {
        const out = [4];
        putU16(out, Math.max(1, rows | 0));
        putU16(out, Math.max(1, cols | 0));
        return wrapPacket(0x82, out);
    }

    function encodeRawInput(bytes) {
        const b = typeof bytes === 'string' ? utf8Enc.encode(bytes) : bytes;
        const out = [0];
        putBytes(out, b);
        return wrapPacket(0x82, out);
    }

    function baseGlyphTable() {
        const g = [''];
        for (let c = 0x20; c < 0x7f; c++) g.push(String.fromCharCode(c));
        return g;
    }

    function createClient(inflate) {
        const chunkMod = (typeof thChunk !== 'undefined' ? thChunk : require('./chunk.js'))(inflate, LAYERS, MAX_CELLS);
        const RecClass = (typeof thRecording !== 'undefined' ? thRecording : require('./reader.js'))(inflate);
        const {Rd, blank, clone, keyframe, parseChunk} = chunkMod;

        const rec = new RecClass([], () => null);
        rec.defining = true;
        rec.f = blank(24, 80);
        rec.glyphs = baseGlyphTable();
        rec.pen = [0, 0, 0, 0, 0, 0];
        rec.xor = false;
        rec.page = 0;
        rec.last = -1;
        rec.notes = new Uint8Array(64);
        rec.n = 0;
        rec.big = [];
        rec.inside = false;
        rec.damage();

        let buf = new Uint8Array(0);
        let greeted = false;
        let hello = null;
        let lastFull = null;
        let baseGlyphs = 96;
        let chunkHasFull = false;
        let chunkStartNs = null;
        let tailOffset = 0;
        let phase = 'defs'; // 'defs' | 'kf' | 'moves'
        let ended = null;

        function resetNotes() {
            rec.n = 0;
            rec.big.length = 0;
        }

        function getU16(rd) { const b = rd.take(2); return b[0] | (b[1] << 8); }
        function getU32(rd) { const b = rd.take(4); return (b[0] | (b[1] << 8) | (b[2] << 16) | (b[3] << 24)) >>> 0; }
        function getI32(rd) { const b = rd.take(4); return b[0] | (b[1] << 8) | (b[2] << 16) | (b[3] << 24); }
        function getU64(rd) {
            const b = rd.take(8);
            let v = 0n;
            for (let i = 7; i >= 0; i--) v = (v << 8n) | BigInt(b[i]);
            return v;
        }

        function applyBootstrap(rd) {
            chunkStartNs = getU64(rd);
            rd.byte(); // slice_count
            getU32(rd); // beat_in_slice
            tailOffset = getU32(rd);
            baseGlyphs = getU32(rd);
            const flags = rd.byte();
            const pen = [0, 0, 0, 0, 0, 0];
            for (let i = 0; i < LAYERS; i++) pen[i] = getU32(rd);
            const page = getU32(rd);
            const penLast = (flags & 2) ? getU32(rd) : null;
            const gcount = rd.var();
            const glyphs = baseGlyphTable();
            for (let i = 0; i < gcount; i++) glyphs.push(utf8.decode(rd.take(rd.var())));
            const curBytes = rd.take(rd.var());
            const curFrame = keyframe(new Rd(curBytes, 0, curBytes.length), null);
            let fullFrame = null;
            if (flags & 4) {
                const kfBytes = rd.take(rd.var());
                fullFrame = keyframe(new Rd(kfBytes, 0, kfBytes.length), null);
            }
            rec.glyphs = glyphs;
            rec.f = curFrame;
            rec.pen = pen;
            rec.xor = Boolean(flags & 8);
            rec.page = page;
            rec.last = penLast === null ? -1 : (penLast === 0xffffffff ? -2 : penLast);
            rec.inside = Boolean(flags & 1);
            lastFull = fullFrame;
            chunkHasFull = fullFrame !== null;
            phase = tailOffset === 0 ? 'defs' : 'moves';
            resetNotes();
            rec.damage();
        }

        function applyTailDelta(rd) {
            const startNs = getU64(rd);
            const hasBase = rd.byte();
            if (hasBase === 1) { getU64(rd); rd.byte(); }
            else if (hasBase !== 0) throw new Error('Stream: bad base flag');
            const offset = getU32(rd);
            const delta = rd.take(rd.var());

            if (chunkStartNs !== startNs) {
                if (chunkHasFull) baseGlyphs = rec.glyphs.length;
                if (offset !== 0) throw new Error('Stream: non-zero chunk start offset');
                if (hasBase) rec.glyphs.length = Math.min(rec.glyphs.length, baseGlyphs);
                else { rec.glyphs = baseGlyphTable(); lastFull = null; }
                chunkStartNs = startNs;
                chunkHasFull = false;
                phase = 'defs';
                tailOffset = 0;
            }
            if (offset !== tailOffset) throw new Error('Stream: offset mismatch');

            applyMoves(delta);
        }

        function applyMoves(delta) {
            const drd = new Rd(delta, 0, delta.length);
            rec.rd = drd;
            rec.limit = Infinity;
            while (drd.i < drd.end) {
                if (phase === 'defs') {
                    const op = drd.byte();
                    if (op === 237) rec.glyphs.push(utf8.decode(drd.take(drd.var())));
                    else if (op === 243) phase = 'kf';
                    else throw new Error('Stream: unexpected op in defs ' + op);
                } else if (phase === 'kf') {
                    const isFull = (drd.b[drd.i] & 1) !== 0;
                    const next = keyframe(drd, lastFull);
                    if (isFull) { lastFull = clone(next); chunkHasFull = true; }
                    rec.f = next;
                    rec.pen = [0, 0, 0, 0, 0, 0];
                    rec.xor = false;
                    rec.page = 0;
                    rec.last = -1;
                    rec.inside = false;
                    rec.damage();
                    phase = 'moves';
                } else {
                    const op = drd.byte();
                    if (op === 224) continue;
                    if (op === 225) { drd.var(); continue; }
                    if (op === 243) { rec.inside = false; phase = 'kf'; continue; }
                    rec.apply(op);
                    resetNotes();
                }
            }
            tailOffset += delta.length;
        }

        function applyChunkSealed(record) {
            const c = parseChunk(record);
            chunkHasFull = c.map !== 0;
            if (chunkStartNs !== c.start) {
                const base = lastFull;
                if (c.map !== 0) {
                    let topFull = 0;
                    for (let i = 0; i < c.offsets.length; i++) if ((c.map >> i) & 1) topFull = i;
                    lastFull = keyframe(new Rd(c.raw, c.offsets[topFull], c.bodyLength), base);
                }
                const lastSlice = c.offsets.length - 1;
                const srd = new Rd(c.raw, c.offsets[lastSlice], c.bodyLength);
                const kfBase = ((c.map >> lastSlice) & 1) ? null : (lastFull || base);
                rec.f = keyframe(srd, kfBase);
                rec.glyphs = c.glyphs.slice();
                rec.pen = [0, 0, 0, 0, 0, 0];
                rec.xor = false;
                rec.page = 0;
                rec.last = -1;
                rec.inside = false;
                rec.rd = srd;
                rec.limit = Infinity;
                rec.damage();
                while (srd.i < srd.end) {
                    const op = srd.byte();
                    if (op === 243) break;
                    if (op === 224) continue;
                    if (op === 225) { srd.var(); continue; }
                    rec.apply(op);
                    resetNotes();
                }
                if (c.map !== 0) baseGlyphs = rec.glyphs.length;
            } else {
                if (tailOffset > c.bodyLength) throw new Error('Stream: seal shorter than live tail');
                applyMoves(c.raw.subarray(tailOffset, c.bodyLength));
                if (chunkHasFull) baseGlyphs = rec.glyphs.length;
            }
        }

        function feed(chunk) {
            const incoming = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
            if (!incoming.length) return [];
            const merged = new Uint8Array(buf.length + incoming.length);
            merged.set(buf, 0);
            merged.set(incoming, buf.length);
            buf = merged;

            if (!greeted && buf.length >= 8) {
                if (utf8.decode(buf.subarray(0, 8)) === 'THSTRM06') buf = buf.subarray(8);
                greeted = true;
            }

            const events = [];
            while (buf.length >= 12) {
                if (buf[0] !== 0x54 || buf[1] !== 0x36) throw new Error('Stream: invalid T6 magic');
                const tag = buf[2], flags = buf[3];
                const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
                const len = dv.getUint32(4, true);
                if (flags & ~1 || len > 16 * 1024 * 1024) throw new Error('Stream: invalid header');
                if (buf.length < 12 + len) break;
                let payload = buf.subarray(12, 12 + len);
                const sum = crc32c(payload, crc32c(buf.subarray(0, 8)));
                if (sum !== dv.getUint32(8, true)) throw new Error('Stream: CRC32C mismatch');
                buf = buf.subarray(12 + len);
                if (flags & 1) {
                    const zrd = new Rd(payload, 0, payload.length);
                    const rawLength = zrd.var();
                    if (rawLength > 16 * 1024 * 1024) throw new Error('Stream: packet too large');
                    payload = inflate(payload.subarray(zrd.i));
                    if (payload.length !== rawLength) throw new Error('Stream: wrong packet size');
                }
                const rd = new Rd(payload, 0, payload.length);
                if (tag === 0x01) {
                    const originNs = getU64(rd), rows = getU16(rd), cols = getU16(rd), caps = getU32(rd);
                    const title = utf8.decode(rd.take(rd.var()));
                    if (rows * cols > MAX_CELLS) throw new Error('Stream: screen too large');
                    hello = {originNs, rows, cols, capabilities: caps, title};
                    if (chunkStartNs === null) { rec.f = blank(Math.max(1, rows), Math.max(1, cols)); rec.damage(); }
                    events.push({type: 'hello', hello});
                } else if (tag === 0x02) {
                    applyBootstrap(rd);
                    events.push({type: 'bootstrap'});
                } else if (tag === 0x03) {
                    applyTailDelta(rd);
                    events.push({type: 'delta'});
                } else if (tag === 0x04) {
                    applyChunkSealed(payload);
                    events.push({type: 'chunk', record: payload});
                } else if (tag === 0x06) {
                    events.push({type: 'pong', ts: getU64(rd)});
                } else if (tag === 0x07) {
                    ended = {endNs: getU64(rd), exitCode: getI32(rd)};
                    events.push({type: 'end', ...ended});
                } else {
                    throw new Error('Stream: unsupported packet tag');
                }
            }
            return events;
        }

        return {
            source: rec,
            feed,
            getHello: () => hello,
            getEnded: () => ended,
            mouseState: () => mouse.cloneState(rec.f.mouse),
            mouseReporting: () => {
                const ex = rec.f.extra;
                return ex && ex.length >= 6 && ex[0] === 0 && ex[1] === 66 && ex[2] === 77 &&
                    ex[3] === 54 && ex[4] === 84 && (ex[5] & 2) !== 0;
            },
        };
    }

    const api = {
        crc32c,
        createClient,
        encodeClientHello,
        encodeKeyInput,
        encodeMouseInput,
        encodeMouseBatch,
        createMouseLink,
        encodePasteInput,
        encodeResizeInput,
        encodeRawInput,
    };

    root.thStream = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
