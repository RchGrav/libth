// FNV-32 token similarity deduplication and ANSI-color stripping for search.
// Matches `src/search/dedup.rs` so Rust and JS collapse spinner/timer churn
// identically (`Cosine > 0.85`) without touching `thFold` or exclusion hashes.
(() => {
    'use strict';
    const FNV_OFFSET = 2166136261;
    const FNV_PRIME = 16777619;
    const MAX_TERMS = 64;
    const COSINE_NUM = 10000;
    const COSINE_DEN = 7225;
    const enc = new TextEncoder();
    const TOKEN_RE = /[\p{L}\p{N}]+/gu;
    const DUR_RE = /^\d+(?:ms|s)$/i;
    const ANSI_RE = /\x1b(?:\[[0-?]*[ -/]*[@-~]|[\]P^_][\s\S]*?(?:\x07|\x1b\\)|.)/g;

    function stripAnsi(s) {
        if (!s || s.indexOf('\x1b') === -1) return s || '';
        return s.replace(ANSI_RE, '');
    }

    function fnv1a32(bytes) {
        let h = FNV_OFFSET;
        for (let i = 0; i < bytes.length; i++) {
            h = Math.imul(h ^ bytes[i], FNV_PRIME) >>> 0;
        }
        return h;
    }

    function isSingleNonDigit(tok) {
        const cp = tok.codePointAt(0);
        const isOne = cp <= 0xffff ? tok.length === 1 : tok.length === 2;
        return isOne && !(cp >= 0x30 && cp <= 0x39);
    }

    function dedupProfile(text) {
        const clean = stripAnsi(text);
        const prof = [];
        const seen = new Set();
        TOKEN_RE.lastIndex = 0;
        let m;
        while ((m = TOKEN_RE.exec(clean)) !== null) {
            const tok = m[0];
            if (isSingleNonDigit(tok)) continue;
            const norm = DUR_RE.test(tok) ? '#dur' : tok.toLowerCase();
            const h = fnv1a32(enc.encode(norm));
            if (!seen.has(h)) {
                seen.add(h);
                prof.push(h);
                if (prof.length === MAX_TERMS) break;
            }
        }
        return prof;
    }

    function isSimilar(profA, textA, profB, textB) {
        if (!profA.length || !profB.length) {
            return !profA.length && !profB.length && (textA || '').trim() === (textB || '').trim();
        }
        let inter = 0;
        for (let i = 0; i < profA.length; i++) {
            if (profB.indexOf(profA[i]) !== -1) inter++;
        }
        return COSINE_NUM * inter * inter > COSINE_DEN * profA.length * profB.length;
    }

    function copyInto(dst, src, prof) {
        if (src.startAt !== undefined || dst.startAt !== undefined) {
            dst.startAt = Math.min(dst.startAt ?? dst.at, src.startAt ?? src.at);
        }
        if (src.endAt !== undefined || dst.endAt !== undefined) {
            dst.endAt = Math.max(dst.endAt ?? dst.at, src.endAt ?? src.at);
        }
        dst.text = src.text;
        dst.spans = src.spans;
        dst.at = src.at;
        dst.line = src.line;
        if (src.time !== undefined) dst.time = src.time;
        if (src.op !== undefined) dst.op = src.op;
        if (dst._prof !== undefined || Object.isExtensible(dst)) {
            Object.defineProperty(dst, '_prof', { value: prof, writable: true, enumerable: false, configurable: true });
        }
    }

    function attachProf(hit, prof) {
        Object.defineProperty(hit, '_prof', { value: prof, writable: true, enumerable: false, configurable: true });
        return hit;
    }

    function retire(arr, byRow, rowKey) {
        if (!byRow.has(rowKey)) return;
        const idx = byRow.get(rowKey);
        if (arr[idx]) Object.defineProperty(arr[idx], '_retired', { value: true, writable: true, enumerable: false, configurable: true });
        byRow.delete(rowKey);
    }

    function createHistory(arr, maxLen) {
        const byRow = new Map();
        return {
            reset() { byRow.clear(); },
            clearRow(rowKey) { retire(arr, byRow, rowKey); },
            push(hit, rowKey) {
                const prof = dedupProfile(hit.text);
                if (rowKey !== undefined && rowKey !== null) {
                    if (byRow.has(rowKey)) {
                        const cur = arr[byRow.get(rowKey)];
                        if (cur && !cur._retired && isSimilar(cur._prof || dedupProfile(cur.text), cur.text, prof, hit.text)) {
                            copyInto(cur, hit, prof);
                            return;
                        }
                        retire(arr, byRow, rowKey);
                    }
                    arr.push(attachProf(hit, prof));
                    byRow.set(rowKey, arr.length - 1);
                } else {
                    const last = arr.length ? arr[arr.length - 1] : null;
                    if (last && !last._retired && isSimilar(last._prof || dedupProfile(last.text), last.text, prof, hit.text)) {
                        copyInto(last, hit, prof);
                        return;
                    }
                    if (last) Object.defineProperty(last, '_retired', { value: true, writable: true, enumerable: false, configurable: true });
                    arr.push(attachProf(hit, prof));
                }
                if (arr.length > maxLen) {
                    const drop = arr.length - maxLen;
                    arr.splice(0, drop);
                    for (const [k, v] of byRow) {
                        if (v < drop) byRow.delete(k);
                        else byRow.set(k, v - drop);
                    }
                }
            },
        };
    }

    function createCoalescer() {
        let cur = null;
        return {
            *push(hit) {
                if (!hit || !hit.text) return;
                const prof = dedupProfile(hit.text);
                if (cur && isSimilar(cur._prof, cur.text, prof, hit.text)) {
                    copyInto(cur, hit, prof);
                    return;
                }
                if (cur) yield cur;
                cur = attachProf(hit, prof);
            },
            *flush() {
                if (cur) { const out = cur; cur = null; yield out; }
            },
        };
    }

    function createSpatialCoalescer() {
        const slots = new Map();
        return {
            *clearRow(rowY) {
                if (!slots.has(rowY)) return;
                const prev = slots.get(rowY);
                slots.delete(rowY);
                yield prev;
            },
            *push(hit, rowY) {
                if (!hit || !hit.text) { yield* this.clearRow(rowY); return; }
                const prof = dedupProfile(hit.text);
                if (slots.has(rowY)) {
                    const prev = slots.get(rowY);
                    if (isSimilar(prev._prof, prev.text, prof, hit.text)) {
                        copyInto(prev, hit, prof);
                        return;
                    }
                    yield prev;
                }
                slots.set(rowY, attachProf(hit, prof));
            },
            *flush() {
                const rest = Array.from(slots.values()).sort((a, b) => a.at - b.at || a.line - b.line);
                slots.clear();
                for (const h of rest) yield h;
            },
        };
    }

    const api = { stripAnsi, dedupProfile, isSimilar, createHistory, createCoalescer, createSpatialCoalescer };
    globalThis.thSpinnerDedup = api;
    if (typeof module !== 'undefined') module.exports = api;
})();
