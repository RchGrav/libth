// Nearby playback keeps the decoded picture. Rebuild from checkpoints for
// discontinuities or old records without a reversible cursor transition.
(function(root) {
    'use strict';
    const {BLOCK_BEATS, applySpatialXor, rotateRows, enc} = root.thPinotCodec || require('./pinot_codec.js');
    function step(p, target, limit) {
        let at = p.wholeBeat;
        if (at == null || Math.abs(target - at) > limit) return false;
        const back = target < at;
        let changed = false;
        while (at !== target) {
            const next = at + (back ? -1 : 1);
            const b = Math.max(next, at);
            const r = p.byBlock.get(Math.floor(b / BLOCK_BEATS))?.map.get(b % BLOCK_BEATS);
            at = next;
            if (!r) continue;
            if (r.kf || (r.flags & 48)) return false;
            changed = true;
            if (!back) { p.applyRec(r, b); continue; }
            if (r.mouseMode != null || r.ops.some(o => ![5,6,17,19,20,21].includes(o.op))) return false;
            if (r.anchor?.prevSp.length) applySpatialXor(p.grid, r.anchor.prevSp);
            for (let i = r.ops.length - 1; i >= 0; i--) {
                const o = r.ops[i];
                if (o.op === 5) {
                    p.logicalHead -= o.count;
                    p.tailBytes = enc.encode(p.getLine(p.logicalHead - 1)?.text || '').length;
                } else if (o.op === 6) p.tailBytes -= o.delta;
                else if (o.op === 17) applySpatialXor(p.grid, o.payload);
                else if (o.op === 21) {
                    if (o.payload.length) applySpatialXor(p.grid, o.payload);
                    rotateRows(p.grid, o.top, o.bot, -o.k);
                }
            }
            p.applyCursorDelta(r.cursorDelta);
        }
        p.wholeBeat = target;
        if (changed || p.paintScroll !== p.scrollUp) { p.compose(); p.all = true; }
        return true;
    }

    // Reuse the stable prefix. An appended line releases the preceding
    // tail's byte clamp. A patch invalidates rows starting at the edit.
    function wrapped(p, width) {
        let cache = p.wrapIndex;
        if (!cache || cache.width !== width) {
            cache = p.wrapIndex = {width, offsets: [0], rows: [], head: 0};
        }
        const head = p.logicalHead;
        let start = Math.min(cache.head, head, p.changedLine ?? Infinity);
        if (cache.head !== head || cache.bytes !== p.tailBytes) start = Math.max(0, start - 1);
        cache.rows.length = cache.offsets[start];
        for (let id = start; id < head; id++) {
            const line = p.getLine(id);
            if (line && !line.truncated) {
                const clamp = id === head - 1 ? p.tailBytes : undefined;
                for (const r of p.wrapCached(id, line, width, clamp)) cache.rows.push(r);
            }
            cache.offsets[id + 1] = cache.rows.length;
        }
        cache.head = head;
        cache.bytes = p.tailBytes;
        p.changedLine = undefined;
        let tail = head - 1;
        while (tail >= 0 && cache.offsets[tail] === cache.rows.length) tail--;
        return {allWrapped: cache.rows, tailLine: tail >= 0 ? p.getLine(tail) : null,
            tailWrapCount: tail < 0 ? 0 : cache.rows.length - cache.offsets[tail]};
    }
    root.thPinotStep = {step, wrapped};
    if (typeof module !== 'undefined') module.exports = root.thPinotStep;
})(typeof globalThis !== 'undefined' ? globalThis : window);
