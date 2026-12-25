// Browser & Node PNSTRM01 wire framing, DN_FRAG (0x07) reassembly (1 MiB packet /
// 32 MiB reassembled cap), DN_TIMED_FRAME (0x08) codec, and WS client helper.
(function (root) {
    'use strict';

    const C = globalThis.thPinotCodec || require('./pinot_codec.js');
    const { u16, u32, u64, u64Big, putU16, putU32, putU64, putVar, readVar, dec, enc } = C;

    const MAX_WIRE_PAYLOAD = 1024 * 1024;
    const MAX_REASSEMBLED = 32 * 1024 * 1024;
    const FRAG_HEADER_LEN = 13;
    const MAX_FRAG_DATA = MAX_WIRE_PAYLOAD - FRAG_HEADER_LEN;
    const MAX_PASTE_BYTES = 8 * 1024 * 1024;
    let nextFragId = 1;

    const TAG = {
        DN_WELCOME: 0x01,
        DN_FRAME: 0x02,
        DN_DICT: 0x03,
        DN_HISTORY: 0x04,
        DN_EVENT: 0x05,
        DN_SPOOL_CHUNK: 0x06,
        DN_FRAG: 0x07,
        DN_TIMED_FRAME: 0x08,
        DN_SIDECAR: 0x09,
        UP_TEXT: 0x20,
        UP_KEY: 0x21,
        UP_PASTE: 0x22,
        UP_MOUSE: 0x30,
        CTRL_RESIZE: 0x40,
        CTRL_FOCUS: 0x41,
        CTRL_SIGNAL: 0x42,
        CTRL_SEEK: 0x43,
        CTRL_HISTORY: 0x44,
        CTRL_LIVE: 0x45,
        CTRL_EXPORT: 0x46,
    };

    const TIMED_KIND = { LIVE: 0, SEEK_PREVIEW: 1, LIVE_RESYNC: 2 };
    const KEY_MOD = { SHIFT: 1, ALT: 2, CTRL: 4, SUPER: 8 };
    const KEY_CODE = {
        Enter: 0x000d, Tab: 0x0009, Backspace: 0x007f, Escape: 0x001b,
        ArrowUp: 0x0101, ArrowDown: 0x0102, ArrowRight: 0x0103, ArrowLeft: 0x0104,
        Home: 0x0105, End: 0x0106, PageUp: 0x0107, PageDown: 0x0108,
        Insert: 0x0109, Delete: 0x010a,
    };
    for (let i = 1; i <= 12; i++) KEY_CODE['F' + i] = 0x0200 + i;

    const CHUNKABLE = new Set([
        TAG.DN_FRAME, TAG.DN_DICT, TAG.DN_HISTORY, TAG.DN_SPOOL_CHUNK, TAG.DN_TIMED_FRAME, TAG.DN_SIDECAR, TAG.UP_PASTE,
    ]);

    function packEnv(tag, payload) {
        const body = payload instanceof Uint8Array ? payload : Uint8Array.from(payload);
        const hdr = [tag];
        putVar(hdr, body.length);
        const out = new Uint8Array(hdr.length + body.length);
        out.set(hdr, 0);
        out.set(body, hdr.length);
        return out;
    }

    function toBytes(v) {
        return v instanceof Uint8Array ? v : enc.encode(String(v));
    }

    function stripPasteEnd(bytes) {
        // Strip closing bracketed paste marker ESC[201~ (0x1b 0x5b 0x32 0x30 0x31 0x7e).
        const out = [];
        for (let i = 0; i < bytes.length; i++) {
            if (
                i + 6 <= bytes.length &&
                bytes[i] === 0x1b && bytes[i + 1] === 0x5b &&
                bytes[i + 2] === 0x32 && bytes[i + 3] === 0x30 &&
                bytes[i + 4] === 0x31 && bytes[i + 5] === 0x7e
            ) {
                i += 5;
                continue;
            }
            out.push(bytes[i]);
        }
        return Uint8Array.from(out);
    }

    function keyModBits(m) {
        if (!m) return 0;
        return (m.shift || m.shiftKey ? KEY_MOD.SHIFT : 0) |
            (m.alt || m.altKey ? KEY_MOD.ALT : 0) |
            (m.ctrl || m.ctrlKey ? KEY_MOD.CTRL : 0) |
            (m.meta || m.metaKey || m.super ? KEY_MOD.SUPER : 0);
    }

    const encodeUpText = (strOrBytes) => packEnv(TAG.UP_TEXT, toBytes(strOrBytes));

    function encodeUpKey(key, mods, kind = 0) {
        if (key === 'Shift' || key === 'Control' || key === 'Alt' || key === 'Meta') return null;
        let code = KEY_CODE[key];
        if (code === undefined) {
            const chars = Array.from(String(key));
            if (chars.length !== 1) return null;
            code = chars[0].codePointAt(0);
            if (code > 0xffff) return null;
        }
        const m = keyModBits(mods);
        return Uint8Array.of(TAG.UP_KEY, 4, code & 0xff, (code >>> 8) & 0xff, m, kind & 0xff);
    }

    function encodeKeyOrText(key, mods) {
        if (key === 'Shift' || key === 'Control' || key === 'Alt' || key === 'Meta') return null;
        const m = keyModBits(mods);
        if (KEY_CODE[key] !== undefined || (m & (KEY_MOD.CTRL | KEY_MOD.ALT | KEY_MOD.SUPER))) {
            return encodeUpKey(key, mods, 0);
        }
        const chars = Array.from(String(key));
        if (chars.length === 1) return encodeUpText(chars[0]);
        return null;
    }

    function encodeUpPastePackets(strOrBytes) {
        const clean = stripPasteEnd(toBytes(strOrBytes));
        if (clean.length > MAX_PASTE_BYTES) return null;
        if (clean.length <= MAX_WIRE_PAYLOAD) return [packEnv(TAG.UP_PASTE, clean)];
        const tid = nextFragId >>> 0;
        nextFragId = (nextFragId + 1) >>> 0;
        const pkts = [];
        for (let off = 0; off < clean.length; off += MAX_FRAG_DATA) {
            const slice = clean.subarray(off, Math.min(off + MAX_FRAG_DATA, clean.length));
            const hdr = [];
            hdr.push(TAG.UP_PASTE);
            putU32(hdr, tid);
            putU32(hdr, clean.length);
            putU32(hdr, off);
            const payload = new Uint8Array(FRAG_HEADER_LEN + slice.length);
            payload.set(hdr, 0);
            payload.set(slice, FRAG_HEADER_LEN);
            pkts.push(packEnv(TAG.DN_FRAG, payload));
        }
        return pkts;
    }

    function encodeUpPaste(strOrBytes) {
        const pkts = encodeUpPastePackets(strOrBytes);
        if (!pkts) return null;
        if (pkts.length === 1) return pkts[0];
        let total = 0;
        for (const p of pkts) total += p.length;
        const out = new Uint8Array(total);
        let pos = 0;
        for (const p of pkts) { out.set(p, pos); pos += p.length; }
        return out;
    }

    function encodeUpMouse(kind, col, row, button, mods, subcellQ4) {
        const k = (kind === 'move' || kind === 'drag') ? 0 : kind === 'press' ? 1 : kind === 'release' ? 2
            : kind === 'wheelUp' ? 3 : kind === 'wheelDown' ? 4 : kind === 'wheelLeft' ? 5 : 6;
        const isWheelOrMove = kind === 'move' || kind === 'wheelUp' || kind === 'wheelDown' || kind === 'wheelLeft' || kind === 'wheelRight';
        const b = isWheelOrMove ? 3 : button === 1 ? 1 : button === 2 ? 2 : 0;
        const m = (mods && (mods.shift || mods.shiftKey) ? 1 : 0) |
            (mods && (mods.alt || mods.altKey) ? 2 : 0) |
            (mods && (mods.ctrl || mods.ctrlKey) ? 4 : 0);
        return Uint8Array.of(TAG.UP_MOUSE, 8, k, b, m, (subcellQ4 | 0) & 0xff, col & 0xff, (col >>> 8) & 0xff, row & 0xff, (row >>> 8) & 0xff);
    }

    function encodeCtrlResize(rows, cols, xpx = 0, ypx = 0) {
        const p = [];
        putU16(p, Math.max(1, rows | 0));
        putU16(p, Math.max(1, cols | 0));
        putU16(p, Math.max(0, xpx | 0));
        putU16(p, Math.max(0, ypx | 0));
        return packEnv(TAG.CTRL_RESIZE, p);
    }

    const encodeCtrlFocus = (on) => Uint8Array.of(TAG.CTRL_FOCUS, 1, on ? 1 : 0);
    const encodeCtrlSignal = (sig) => Uint8Array.of(TAG.CTRL_SIGNAL, 1, sig & 0xff);
    function encodeCtrlSeek(tick) {
        const p = [];
        putU64(p, tick);
        return packEnv(TAG.CTRL_SEEK, p);
    }
    function encodeCtrlHistory(thaltSlot, beforeLine, count) {
        const p = [];
        putU32(p, thaltSlot >>> 0);
        putU64(p, beforeLine);
        putU16(p, count & 0xffff);
        return packEnv(TAG.CTRL_HISTORY, p);
    }
    const encodeCtrlLive = () => Uint8Array.of(TAG.CTRL_LIVE, 0);
    const encodeCtrlExport = (fmt = 0) => Uint8Array.of(TAG.CTRL_EXPORT, 1, fmt & 0xff);

    function decodeEvent(p) {
        if (!p.length) throw new Error('empty event');
        const k = p[0], rest = p.subarray(1);
        if (k === 0) return { event: 'bell' };
        if (k === 1) return { event: 'title', title: dec.decode(rest) };
        if (k === 2) return { event: 'osc52', bytes: rest };
        if (k === 3 && rest.length === 4) {
            const code = rest[0] | (rest[1] << 8) | (rest[2] << 16) | (rest[3] << 24);
            return { event: 'exit', code };
        }
        if (k === 4 && rest.length === 2) return { event: 'backpressure', queued: u16(rest, 0) };
        if (k === 5) return { event: 'export_ready', path: dec.decode(rest) };
        if (k === 6 && rest.length === 1) return { event: 'resize_owner', owner: rest[0] !== 0 };
        throw new Error('bad event kind ' + k);
    }

    function decodePayload(t, p) {
        if (t === TAG.DN_WELCOME && p.length === 24) {
            return {
                type: 'welcome',
                rows: u16(p, 0),
                cols: u16(p, 2),
                termModes: u16(p, 4),
                hSpatial: u16(p, 6),
                logicalLines: u64(p, 8),
                epoch: u32(p, 16),
                activeThalt: u32(p, 20),
            };
        }
        if (t === TAG.DN_SIDECAR && p.length >= 8) {
            return { type: 'sidecar', hour: u64(p, 0), bytes: p.subarray(8) };
        }
        if (t === TAG.DN_FRAME) return { type: 'frame', bytes: p };
        if (t === TAG.DN_DICT) return { type: 'dict', bytes: p };
        if (t === TAG.DN_HISTORY) return { type: 'history', bytes: p };
        if (t === TAG.DN_EVENT) return { type: 'event', ...decodeEvent(p) };
        if (t === TAG.DN_TIMED_FRAME && p.length >= 18) {
            const kind = p[0];
            if (kind > 2) throw new Error('bad timed frame kind ' + kind);
            const absTickBig = u64Big(p, 1);
            const absTick = Number(absTickBig);
            const snapshotGen = u64(p, 9);
            const [dlen, dstart] = readVar(p, 17);
            const dend = dstart + Number(dlen);
            if (dend > p.length) throw new Error('truncated timed frame dict');
            return {
                type: 'timed_frame',
                kind,
                absTick,
                absTickBig,
                snapshotGen,
                dictBytes: p.subarray(dstart, dend),
                frameBytes: p.subarray(dend),
            };
        }
        if (t === TAG.UP_PASTE) {
            if (p.length > MAX_PASTE_BYTES) throw new Error('UP_PASTE exceeds 8 MiB cap');
            return { type: 'paste', bytes: p };
        }
        if (t === TAG.DN_FRAG && p.length > 13) {
            return {
                type: 'frag',
                origTag: p[0],
                transferId: u32(p, 1),
                totalLen: u32(p, 5),
                offset: u32(p, 9),
                data: p.subarray(13),
            };
        }
        throw new Error('unsupported PNSTRM01 tag ' + t);
    }

    function createDecoder() {
        let rx = new Uint8Array(0);
        let active = null;

        function reset() {
            rx = new Uint8Array(0);
            active = null;
        }

        function feedFrag(fr) {
            if (!CHUNKABLE.has(fr.origTag) || !fr.data.length) {
                active = null;
                throw new Error('invalid DN_FRAG');
            }
            if (fr.totalLen === 0 || fr.totalLen > MAX_REASSEMBLED) {
                active = null;
                throw new Error('DN_FRAG exceeds 32 MiB cap');
            }
            if (fr.origTag === TAG.UP_PASTE && fr.totalLen > MAX_PASTE_BYTES) {
                active = null;
                throw new Error('UP_PASTE DN_FRAG exceeds 8 MiB cap');
            }
            if (fr.offset + fr.data.length > fr.totalLen) {
                active = null;
                throw new Error('DN_FRAG out of bounds');
            }
            if (fr.offset === 0) {
                const buf = new Uint8Array(fr.totalLen);
                buf.set(fr.data, 0);
                active = { origTag: fr.origTag, transferId: fr.transferId, totalLen: fr.totalLen, filled: fr.data.length, buf };
            } else {
                if (!active || active.origTag !== fr.origTag || active.transferId !== fr.transferId ||
                    active.totalLen !== fr.totalLen || active.filled !== fr.offset) {
                    active = null;
                    throw new Error('DN_FRAG sequence mismatch');
                }
                active.buf.set(fr.data, fr.offset);
                active.filled += fr.data.length;
            }
            if (active.filled === active.totalLen) {
                const done = active;
                active = null;
                return decodePayload(done.origTag, done.buf);
            }
            return null;
        }

        function feed(chunk) {
            const incoming = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
            if (incoming.length) {
                if (rx.length === 0) {
                    rx = incoming;
                } else {
                    const merged = new Uint8Array(rx.length + incoming.length);
                    merged.set(rx, 0);
                    merged.set(incoming, rx.length);
                    rx = merged;
                }
            }
            const out = [];
            while (rx.length >= 2) {
                const t = rx[0];
                let lenBig, start;
                try {
                    [lenBig, start] = readVar(rx, 1);
                } catch {
                    if (rx.length > 12) throw new Error('bad PNSTRM01 varint');
                    break;
                }
                const len = Number(lenBig);
                if (len > MAX_WIRE_PAYLOAD) throw new Error('PNSTRM01 payload exceeds 1 MiB');
                const end = start + len;
                if (end > rx.length) break;
                const payload = rx.subarray(start, end);
                rx = rx.subarray(end);
                const msg = decodePayload(t, payload);
                if (msg.type === 'frag') {
                    const done = feedFrag(msg);
                    if (done) out.push(done);
                } else {
                    out.push(msg);
                }
            }
            return out;
        }

        return { feed, reset, hasPendingFrag: () => active !== null };
    }

    function encodeTimedFrame(kind, absTick, snapshotGen, dictBytes, frameBytes) {
        const d = dictBytes || new Uint8Array(0);
        const f = frameBytes || new Uint8Array(0);
        const p = [];
        p.push(kind & 0xff);
        putU64(p, absTick);
        putU64(p, snapshotGen);
        putVar(p, d.length);
        const out = new Uint8Array(p.length + d.length + f.length);
        out.set(p, 0);
        out.set(d, p.length);
        out.set(f, p.length + d.length);
        return packEnv(TAG.DN_TIMED_FRAME, out);
    }

    function createPinotLiveClient(opts) {
        const o = opts || {};
        let url = String(o.wsUrl || '');
        if (url.startsWith('/')) {
            const proto = (typeof location !== 'undefined' && location.protocol === 'https:') ? 'wss://' : 'ws://';
            url = proto + (typeof location !== 'undefined' ? location.host : '') + url;
        }
        const ws = new WebSocket(url);
        ws.binaryType = 'arraybuffer';
        ws.onopen = () => { if (typeof o.onOpen === 'function') o.onOpen(); };
        ws.onclose = (ev) => { if (typeof o.onClose === 'function') o.onClose(ev); };
        ws.onerror = (ev) => { if (typeof o.onError === 'function') o.onError(ev); };
        ws.onmessage = (ev) => {
            if (ev.data instanceof ArrayBuffer && typeof o.onBytes === 'function') {
                o.onBytes(new Uint8Array(ev.data));
            }
        };
        return {
            send(pkt) {
                if (!pkt || ws.readyState !== 1) return false;
                if (Array.isArray(pkt)) {
                    if (!pkt.length) return false;
                    for (const p of pkt) ws.send(p);
                    return true;
                }
                ws.send(pkt);
                return true;
            },
            close() { ws.close(); },
            readyState: () => ws.readyState,
        };
    }

    const api = {
        TAG, TIMED_KIND, KEY_CODE, KEY_MOD, MAX_WIRE_PAYLOAD, MAX_REASSEMBLED, MAX_FRAG_DATA, MAX_PASTE_BYTES,
        packEnv, stripPasteEnd,
        encodeUpText, encodeUpKey, encodeKeyOrText, encodeUpPaste, encodeUpPastePackets, encodeUpMouse,
        encodeCtrlResize, encodeCtrlFocus, encodeCtrlSignal, encodeCtrlSeek,
        encodeCtrlHistory, encodeCtrlLive, encodeCtrlExport, encodeTimedFrame,
        createDecoder, createPinotLiveClient,
    };
    root.thPinotWire = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
