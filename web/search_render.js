// Cell-aligned, styled canvas renderer for search result rows so block art,
// box-drawing, colors, and highlights line up seamlessly across rows without
// collapsing spaces or shifting columns.
function thSearchRowRenderer(getState) {
    'use strict';
    const ROW_H = 18;
    const FONT_PX = ROW_H / 1.2;
    const WIDE_RE = /[\p{Extended_Pictographic}\u1100-\u115f\u2e80-\ua4cf\uac00-\ud7a3\uf900-\ufaff\uff01-\uff60]/u;
    const EMOJI_RE = /\p{Emoji_Presentation}|\uFE0F/u;
    const segs = typeof Intl !== 'undefined' && Intl.Segmenter
        ? new Intl.Segmenter(undefined, {granularity: 'grapheme'})
        : null;
    const fontFamily = typeof thFonts === 'string' ? thFonts : 'ui-monospace, monospace';
    const enc = new TextEncoder();
    const probeCanvas = typeof document !== 'undefined' ? document.createElement('canvas') : null;
    const probeCtx = probeCanvas?.getContext?.('2d') || null;
    let mRatio = 0.5;
    if (probeCtx?.measureText) {
        probeCtx.font = `100px ${fontFamily}`;
        const w = probeCtx.measureText('M').width;
        if (w > 0) mRatio = w / 100;
    }

    function colorResolver() {
        const st = getState();
        const pal = typeof st.palette === 'function' ? st.palette() : null;
        const fg = typeof st.foreground === 'function' ? st.foreground() : '#e5e9eb';
        const bg = typeof st.background === 'function' ? st.background() : '#16181d';
        const resolve = typeof thColors === 'function' && pal
            ? thColors(() => pal)
            : (v, def) => (v > 256 ? '#' + ((v - 256) & 0xffffff).toString(16).padStart(6, '0') : def);
        return {
            fg, bg,
            pick: (v, def, f6) => (!f6 && v === 256 ? '#000000' : resolve(v, def)),
        };
    }

    function matchRanges(text, needle) {
        if (!needle || typeof thFold !== 'function') return [];
        const offsets = [];
        const folded = thFold(text, offsets);
        const ranges = [];
        let from = 0;
        while (from <= folded.length - needle.length) {
            const idx = folded.indexOf(needle, from);
            if (idx < 0) break;
            const start = offsets[idx];
            const end = offsets[idx + needle.length] ?? text.length;
            if (end > start) ranges.push([start, end]);
            from = idx + Math.max(1, needle.length);
        }
        return ranges;
    }

    function layoutCells(text) {
        const cells = [];
        const parts = segs ? Array.from(segs.segment(text), s => s.segment) : Array.from(text);
        let col = 0, byteOff = 0, u16Off = 0;
        for (const g of parts) {
            const bLen = enc.encode(g).length;
            const uLen = g.length;
            if (g === '\t') {
                const tabW = 8 - (col % 8);
                for (let k = 0; k < tabW; k++) {
                    cells.push({ch: ' ', cw: 1, col: col++, byteOff, u16Start: u16Off, u16End: u16Off + uLen});
                }
            } else {
                const cw = WIDE_RE.test(g) ? 2 : 1;
                cells.push({ch: g, cw, col, byteOff, u16Start: u16Off, u16End: u16Off + uLen});
                col += cw;
            }
            byteOff += bLen;
            u16Off += uLen;
        }
        return {cells, totalCols: col};
    }

    function render(container, row, needle, wrapOn, availCssW) {
        const text = row.text || '';
        const canvas = typeof document !== 'undefined' ? document.createElement('canvas') : null;
        const ctx = canvas?.getContext?.('2d') || null;
        if (!canvas || !ctx?.fillRect || !ctx?.clearRect) {
            container.textContent = text;
            return;
        }
        const dpr = Math.min(3, (typeof window !== 'undefined' && window.devicePixelRatio) || 1);
        const devRowH = Math.max(10, Math.round(ROW_H * dpr));
        const fontPx = devRowH / 1.2;
        const devCellW = Math.max(4, Math.round(fontPx * mRatio));
        const availDevW = Math.max(devCellW * 8, Math.floor((availCssW || 720) * dpr));
        const {cells, totalCols} = layoutCells(text);
        const spans = row.spans || [];
        const ranges = matchRanges(text, needle);
        const colsPerLine = wrapOn ? Math.max(8, Math.floor(availDevW / devCellW)) : Math.max(1, totalCols);
        const placed = [];
        let vr = 0, vc = 0, maxCols = 1;
        for (const c of cells) {
            if (wrapOn && vc > 0 && vc + c.cw > colsPerLine) {
                vr++;
                vc = 0;
            }
            placed.push({c, vr, vc});
            vc += c.cw;
            if (vc > maxCols) maxCols = vc;
        }
        const visualRows = Math.max(1, vr + 1);
        const pw = wrapOn ? availDevW : Math.max(1, Math.min(availDevW, maxCols * devCellW));
        const ph = visualRows * devRowH;
        canvas.width = pw;
        canvas.height = ph;
        canvas.style.display = 'block';
        canvas.style.width = (pw / dpr) + 'px';
        canvas.style.height = (visualRows * ROW_H) + 'px';
        ctx.clearRect(0, 0, pw, ph);

        const pal = colorResolver();
        const drawShape = typeof thShapes === 'function' ? thShapes(ctx) : () => false;
        const line = Math.max(1, Math.round(devRowH / 16));
        const accentH = Math.max(1, Math.round(2 * dpr));
        let si = 0, ri = 0, curFont = '';
        const spanAt = (byteOff) => {
            while (si < spans.length && spans[si].offset + spans[si].byteLen <= byteOff) si++;
            const sp = spans[si];
            return sp && byteOff >= sp.offset && byteOff < sp.offset + sp.byteLen ? sp : null;
        };
        const hitAt = (u16Start, u16End) => {
            while (ri < ranges.length && ranges[ri][1] <= u16Start) ri++;
            const r = ranges[ri];
            return Boolean(r && u16End > r[0] && u16Start < r[1]);
        };

        ctx.textBaseline = 'middle';
        ctx.textAlign = 'center';
        for (const {c, vr: rIdx, vc: cIdx} of placed) {
            const x = cIdx * devCellW;
            if (x >= pw) continue;
            const w = c.cw * devCellW;
            const y = rIdx * devRowH;
            const sp = spanAt(c.byteOff);
            const attrs = sp ? sp.attrs : 0;
            const reverse = (attrs & 32) !== 0;
            const hasBg = Boolean(sp && (reverse ? sp.fg : sp.bg));
            if (hasBg) {
                ctx.globalAlpha = 1;
                ctx.fillStyle = reverse ? pal.pick(sp.fg, pal.fg, sp.f6) : pal.pick(sp.bg, pal.bg, sp.f6);
                ctx.fillRect(x, y, w, devRowH);
            }
            if (hitAt(c.u16Start, c.u16End)) {
                ctx.globalAlpha = 1;
                ctx.fillStyle = '#9df3ce36';
                ctx.fillRect(x, y, w, devRowH);
                ctx.fillStyle = '#9df3ce';
                ctx.fillRect(x, y + devRowH - accentH, w, accentH);
            }
            const fgColor = sp
                ? (reverse ? pal.pick(sp.bg, pal.bg, sp.f6) : pal.pick(sp.fg, pal.fg, sp.f6))
                : pal.fg;
            ctx.fillStyle = fgColor;
            ctx.globalAlpha = (attrs & 2) ? 0.6 : 1;
            if (c.ch !== ' ' && !drawShape(c.ch, x, y, w, devRowH, line)) {
                const nextFont = `${attrs & 4 ? 'italic ' : ''}${attrs & 1 ? 'bold ' : ''}${fontPx}px ${fontFamily}`;
                if (nextFont !== curFont) ctx.font = curFont = nextFont;
                if (c.ch.length === 1 && c.ch < '\x7f') ctx.fillText(c.ch, x + w / 2, y + devRowH / 2);
                else {
                    if (EMOJI_RE.test(c.ch)) ctx.fillStyle = pal.fg;
                    ctx.fillText(c.ch, x + w / 2, y + devRowH / 2, w);
                    ctx.fillStyle = fgColor;
                }
            }
            if (attrs & 8) {
                if (sp?.ul) ctx.fillStyle = pal.pick(sp.ul, fgColor, sp.f6);
                ctx.fillRect(x, y + devRowH - 2 * line, w, line);
                ctx.fillStyle = fgColor;
            }
            if (attrs & 128) ctx.fillRect(x, y + Math.round(devRowH / 2), w, line);
            if (attrs & 256) ctx.fillRect(x, y + line, w, line);
        }
        ctx.globalAlpha = 1;
        container.replaceChildren(canvas);
    }

    return {render, rowHeight: ROW_H};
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

if (typeof module !== 'undefined') module.exports = {thSearchRowRenderer, thPinotFocusHit};
