// Cell rasterizer extracted from player.js. Computes a zoomed backing pixel
// ratio clamped to 4096px so vector fonts stay crisp when optically zoomed.
const TH_MAX_BACKING_PX = 4096;

function thZoomedRatio(baseRatio, scale, boxW, boxH) {
    const raw = (baseRatio || 1) * Math.max(1, scale || 1);
    const maxDim = Math.max(boxW || 0, boxH || 0);
    if (maxDim <= 0) return raw;
    return Math.min(raw, TH_MAX_BACKING_PX / maxDim);
}

function thFoldFallback(text, offsets) {
    if (typeof thFold === 'function') return thFold(text, offsets);
    let s = '', i = 0;
    for (const c of text) {
        const v = /[\p{P}]/u.test(c) ? '' : /\s/u.test(c) ? (s.endsWith(' ') ? '' : ' ') : c.toLowerCase();
        if (offsets) for (let j = 0; j < v.length; j++) offsets.push(i);
        i += c.length;
        s += v;
    }
    if (offsets) offsets.push(i);
    return s;
}

function thHighlightCols(layers, glyphs, first, cols, isPinot, needle) {
    if (!needle) return null;
    const colStart = [];
    let rowStr = '', wide = false;
    for (let c = 0; c < cols; c++) {
        const i = first + c;
        const ch = glyphs[layers[0][i]] || (wide ? '' : ' ');
        for (let k = 0; k < ch.length; k++) colStart.push(c);
        rowStr += ch;
        wide = isPinot ? !!(layers[3][i] & 2048) : ((layers[3][i] >> 12) & 3) === 2;
    }
    const offsets = [], folded = thFoldFallback(rowStr, offsets);
    const hits = [];
    let from = 0;
    while (from <= folded.length - needle.length) {
        const idx = folded.indexOf(needle, from);
        if (idx < 0) break;
        const s0 = offsets[idx], s1 = offsets[idx + needle.length] ?? rowStr.length;
        if (s1 > s0 && s0 < colStart.length) {
            const c0 = colStart[s0], c1 = s1 < colStart.length ? colStart[s1] : cols;
            hits.push([c0, Math.max(c0 + 1, c1)]);
        }
        from = idx + Math.max(1, needle.length);
    }
    return hits.length ? hits : null;
}

function thDrawCanvas(o) {
    const { ctx, canvas, frame, source, bounds, cols, rows, cellRatio, maxCellH,
            crtOn, aspect, baseRatio, scale, background, foreground, color: paletteColor,
            fonts, drawShape, colorEmoji, everything, shown, lastLayoutKey,
            agentView, agentTarget, mouse, rowOffset, selection, highlight } = o;
    const f = source && source.f;
    if (!f) return null;
    // Pinot v8 preserves xterm palette index 255 at 256 and encodes TrueColor
    // starting at 257; wide-cell and decoration flags stay in terminal layout.
    const color = paletteColor;
    const reverseBit = f.pinot ? 32 : 16;
    const ratio = thZoomedRatio(baseRatio, scale, bounds.width, bounds.height);
    const fixedScreen = Boolean(bounds.lcd || (crtOn && aspect !== 'fit-browser'));
    const useAgent = Boolean(agentView && typeof thAgentView === 'object' && thAgentView);
    const mPos = useAgent ? thAgentView.resolveMouse(mouse, f, rowOffset) : null;
    const tPos = useAgent && typeof thAgentView.resolveTarget === 'function' ? thAgentView.resolveTarget(agentTarget, f) : null;
    const box = useAgent
        ? thAgentView.layoutBox(bounds, cols, rows, cellRatio, maxCellH, ratio, Boolean(mPos), fixedScreen, Boolean(tPos))
        : thBox(bounds, cols, rows, cellRatio, maxCellH, crtOn, aspect, ratio);
    if (!box) return null;
    const { boxW, boxH, pw: pixelsWide, ph: pixelsHigh, padX, padY, contentW, contentH } = box;
    frame.style.width = boxW + 'px';
    frame.style.height = boxH + 'px';
    const padBounds = [padX / pixelsWide, padY / pixelsHigh, contentW / pixelsWide, contentH / pixelsHigh];
    const agentKey = useAgent
        ? `A:${f.col},${f.row}:${mPos ? `${mPos.col},${mPos.row}` : '-'}:${tPos ? `${tPos.col},${tPos.row},${tPos.pinned ? 1 : 0}` : '-'}`
        : '';
    const selKey = selection ? `${selection.r0},${selection.c0}:${selection.r1},${selection.c1}` : '';
    const layoutKey = `${pixelsWide}:${pixelsHigh}:${padX}:${padY}:${contentW}:${contentH}:${agentKey}:${selKey}:${highlight || ''}`;

    let all = everything === true || source.all || shown !== f || layoutKey !== lastLayoutKey;
    if (canvas.width !== pixelsWide || canvas.height !== pixelsHigh) {
        canvas.width = pixelsWide;
        canvas.height = pixelsHigh;
        all = true;
    }
    const layers = f.s[f.active], glyphs = source.glyphs;
    const edgeX = (c) => padX + Math.round(c * contentW / cols);
    const edgeY = (r) => padY + Math.round(r * contentH / rows);
    const line = Math.max(1, Math.round(contentH / rows / 16));
    const fontSize = contentH / rows / 1.2;
    const squeeze = (contentW / cols) < fontSize * cellRatio * 0.98;
    const fill = (x0, y0, x1, y1) => ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
    let dirty = all;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    if (all && (padX > 0 || padY > 0 || contentW < pixelsWide || contentH < pixelsHigh)) {
        ctx.globalAlpha = 1;
        ctx.fillStyle = '#000000';
        ctx.fillRect(0, 0, pixelsWide, pixelsHigh);
    }
    ctx.textBaseline = 'middle';
    ctx.textAlign = 'center';
    let font = '';
    for (let row = 0; row < rows; row++) {
        if (!all && !source.rows?.[row]) continue;
        dirty = true;
        if (source.rows) source.rows[row] = 0;
        const y = edgeY(row), h = edgeY(row + 1) - y, first = row * cols;
        ctx.globalAlpha = 1;
        ctx.fillStyle = background;
        ctx.fillRect(padX, y, contentW, h);
        for (let column = 0; column < cols;) {
            const i = first + column, reverse = layers[3][i] & reverseBit;
            const bg = reverse ? color(layers[1][i], foreground) : color(layers[2][i], background);
            let end = column + 1;
            while (end < cols && layers[2][first + end] === layers[2][i] &&
                layers[1][first + end] === layers[1][i] && (layers[3][first + end] & reverseBit) === reverse) end++;
            if (bg !== background) { ctx.fillStyle = bg; fill(edgeX(column), y, edgeX(end), y + h); }
            column = end;
        }
        if (highlight) {
            const hits = thHighlightCols(layers, glyphs, first, cols, Boolean(f.pinot), highlight);
            if (hits) {
                const barH = Math.max(2, line * 2);
                for (const [c0, c1] of hits) {
                    const x0 = edgeX(c0), x1 = edgeX(c1);
                    ctx.fillStyle = '#fde0473b';
                    ctx.fillRect(x0, y, x1 - x0, h);
                    ctx.fillStyle = '#fde047';
                    ctx.fillRect(x0, y + h - barH, x1 - x0, barH);
                }
            }
        }
        if (selection && row >= selection.r0 && row <= selection.r1) {
            const c0 = row === selection.r0 ? selection.c0 : 0;
            const c1 = row === selection.r1 ? Math.min(cols - 1, selection.c1) : cols - 1;
            const x0 = edgeX(c0), x1 = edgeX(c1 + 1);
            ctx.fillStyle = '#38bdf855';
            ctx.fillRect(x0, y, x1 - x0, h);
        }
        for (let column = 0; column < cols; column++) {
            const i = first + column, attr = layers[3][i];
            const flags = f.pinot ? (attr & 7) | ((attr & 224) >> 1) : attr & 255;
            const underline = (attr >> 8 & 7) || (f.pinot && (attr & 8));
            const text = glyphs[layers[0][i]];
            if (flags & 32 || (!text && !underline && !(flags & 192))) continue;
            const columns = Math.min(f.pinot ? (attr & 2048 ? 2 : 1) : attr >> 12 & 3 || 1, cols - column);
            const x = edgeX(column), w = edgeX(column + columns) - x;
            const fg = flags & 16 ? color(layers[2][i], background) : color(layers[1][i], foreground);
            ctx.fillStyle = fg;
            ctx.globalAlpha = flags & 2 ? 0.6 : 1;
            if (text && text !== ' ' && !drawShape(text, x, y, w, h, line)) {
                const next = `${flags & 4 ? 'italic ' : ''}${flags & 1 ? 'bold ' : ''}${fontSize}px ${fonts}`;
                if (next !== font) ctx.font = font = next;
                if (!squeeze && text.length === 1 && text < '\x7f') ctx.fillText(text, x + w / 2, y + h / 2);
                else {
                    if (colorEmoji.test(text)) ctx.fillStyle = foreground;
                    ctx.fillText(text, x + w / 2, y + h / 2, w);
                    ctx.fillStyle = fg;
                }
            }
            if (underline) {
                if (layers[4][i]) ctx.fillStyle = color(layers[4][i], foreground);
                ctx.fillRect(x, y + h - 2 * line, w, line);
                ctx.fillStyle = fg;
            }
            if (flags & 64) ctx.fillRect(x, y + Math.round(h / 2), w, line);
            if (flags & 128) ctx.fillRect(x, y + line, w, line);
        }
    }
    if (useAgent && (all || dirty || layoutKey !== lastLayoutKey)) {
        thAgentView.paint(ctx, box, f, mouse, rowOffset, fonts, background, tPos);
    }
    ctx.globalAlpha = 1;
    source.all = false;
    return { dirty, padBounds, layoutKey, shown: f };
}

if (typeof module !== 'undefined') module.exports = { thZoomedRatio, thDrawCanvas, TH_MAX_BACKING_PX };
