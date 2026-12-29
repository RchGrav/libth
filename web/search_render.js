// 1/8-subblock search timeline quantizer, canvas match-track painter,
// scrub/step gap-skipping helpers, and Pinot scrollback hit focusing.
function thQuantizeMatchEighths(frames, durationSec, cellCount, beatSec = 0.0625) {
    const cells = Math.max(1, cellCount | 0);
    const masks = new Uint8Array(cells);
    const counts = new Uint8Array(cells);
    if (!Array.isArray(frames) || !frames.length || !(durationSec > 0)) {
        return { cells, masks, counts, totalEighths: cells * 8 };
    }
    const totalEighths = cells * 8;
    const totalNs = Math.max(1, Math.round(durationSec * 1e9));
    const beatNs = Math.max(1, Math.round(beatSec * 1e9));
    for (const fr of frames) {
        const at = Math.max(0, Number(fr.at) || 0);
        if (at > totalNs) continue;
        let e0 = Math.floor((at * totalEighths) / totalNs);
        let e1 = Math.ceil(((at + beatNs) * totalEighths) / totalNs);
        if (e0 >= totalEighths) e0 = totalEighths - 1;
        if (e1 <= e0) e1 = e0 + 1;
        if (e1 > totalEighths) e1 = totalEighths;
        for (let e = e0; e < e1; e++) {
            masks[e >> 3] |= 1 << (e & 7);
        }
    }
    for (let c = 0; c < cells; c++) {
        let m = masks[c], n = 0;
        while (m) { m &= m - 1; n++; }
        counts[c] = n;
    }
    return { cells, masks, counts, totalEighths };
}

function thSnapMatchSec(frames, targetSec) {
    if (!Array.isArray(frames) || !frames.length) {
        return { sec: Math.max(0, Number(targetSec) || 0), index: -1, frame: null };
    }
    const targetNs = Math.max(0, Math.round((Number(targetSec) || 0) * 1e9));
    let lo = 0, hi = frames.length;
    while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (frames[mid].at < targetNs) lo = mid + 1;
        else hi = mid;
    }
    let idx = lo < frames.length ? lo : frames.length - 1;
    if (idx > 0 && Math.abs(frames[idx - 1].at - targetNs) <= Math.abs(frames[idx].at - targetNs)) {
        idx--;
    }
    return { sec: frames[idx].at / 1e9, index: idx, frame: frames[idx] };
}

function thStepMatchSec(frames, curSec, dir) {
    if (!Array.isArray(frames) || !frames.length) return null;
    const snapped = thSnapMatchSec(frames, curSec);
    const step = dir >= 0 ? 1 : -1;
    const nextIdx = ((snapped.index + step) % frames.length + frames.length) % frames.length;
    return { sec: frames[nextIdx].at / 1e9, index: nextIdx, frame: frames[nextIdx] };
}

function thPaintSearchTrack(canvas, wrapEl, active, frames, elapsedSec, durationSec) {
    if (wrapEl) wrapEl.toggleAttribute('data-search-filtering', Boolean(active));
    if (!canvas) return;
    canvas.hidden = !active;
    if (!active) return;
    const ctx = canvas.getContext?.('2d');
    if (!ctx) return;
    const rect = (wrapEl || canvas).getBoundingClientRect?.();
    const cssW = Math.max(48, Math.round(rect?.width || 320));
    const cssH = Math.max(6, Math.round(canvas.clientHeight || 8));
    const dpr = Math.min(3, (typeof window !== 'undefined' && window.devicePixelRatio) || 1);
    const pw = Math.max(48, Math.round(cssW * dpr));
    const ph = Math.max(6, Math.round(cssH * dpr));
    if (canvas.width !== pw || canvas.height !== ph) {
        canvas.width = pw;
        canvas.height = ph;
    }
    ctx.clearRect(0, 0, pw, ph);
    const trackH = Math.max(4 * dpr, Math.round(ph * 0.65));
    const trackY = Math.round((ph - trackH) / 2);
    ctx.fillStyle = '#ffffff22';
    ctx.fillRect(0, trackY, pw, trackH);

    const cellCount = Math.max(12, Math.floor(cssW / 8));
    const { masks, counts, totalEighths } = thQuantizeMatchEighths(frames, durationSec, cellCount);
    const headCell = durationSec > 0
        ? Math.max(0, Math.min(cellCount - 1, Math.floor((Math.max(0, elapsedSec) / durationSec) * cellCount)))
        : 0;
    for (let c = 0; c < cellCount; c++) {
        if (!counts[c]) continue;
        const mask = masks[c];
        ctx.fillStyle = c === headCell ? '#fde047' : '#9df3ce';
        let sub = 0;
        while (sub < 8) {
            if (!(mask & (1 << sub))) { sub++; continue; }
            let end = sub + 1;
            while (end < 8 && (mask & (1 << end))) end++;
            const x0 = Math.round(((c * 8 + sub) * pw) / totalEighths);
            const x1 = Math.max(x0 + 1, Math.round(((c * 8 + end) * pw) / totalEighths));
            ctx.fillRect(x0, 0, x1 - x0, ph);
            sub = end;
        }
    }
}

function thPinotFocusHit(rec, exact) {
    if (!rec?.f?.pinot || !exact) return;
    if (exact.op < Number.MAX_SAFE_INTEGER - 1 && Array.isArray(rec._wrapped)) {
        const wIdx = rec._wrapped.findIndex(w => w.lineId === exact.line);
        if (wIdx >= 0) {
            const pinned = (rec.spFl & 2) !== 0;
            const total = (rec.f.rWrapped || 0) + (pinned ? 0 : rec.spH);
            const avail = pinned ? Math.max(1, rec.f.rows - rec.spH) : Math.max(1, rec.f.rows);
            const maxScroll = Math.max(0, total - avail);
            const desiredEnd = Math.min(total, Math.max(avail, wIdx + Math.ceil(avail / 2)));
            rec.scrollUp = Math.min(maxScroll, Math.max(0, total - desiredEnd));
            rec.compose();
            rec.all = true;
        }
    } else if (exact.op === Number.MAX_SAFE_INTEGER - 1 && rec.scrollUp !== 0) {
        rec.scrollUp = 0;
        rec.compose();
        rec.all = true;
    }
}

if (typeof globalThis !== 'undefined') {
    Object.assign(globalThis, {
        thQuantizeMatchEighths,
        thSnapMatchSec,
        thStepMatchSec,
        thPaintSearchTrack,
        thPinotFocusHit,
    });
}
if (typeof module !== 'undefined') {
    module.exports = {
        thQuantizeMatchEighths,
        thSnapMatchSec,
        thStepMatchSec,
        thPaintSearchTrack,
        thPinotFocusHit,
    };
}
