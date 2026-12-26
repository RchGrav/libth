// Cell rasterizer extracted from player.js. Computes a zoomed backing pixel
// ratio clamped to 4096px so vector fonts stay crisp when optically zoomed.
const TH_MAX_BACKING_PX = 4096;

function thZoomedRatio(baseRatio, scale, boxW, boxH) {
    const raw = (baseRatio || 1) * Math.max(1, scale || 1);
    const maxDim = Math.max(boxW || 0, boxH || 0);
    if (maxDim <= 0) return raw;
    return Math.min(raw, TH_MAX_BACKING_PX / maxDim);
}

function thDrawCanvas(o) {
    const { ctx, canvas, frame, source, bounds, cols, rows, cellRatio, maxCellH,
            crtOn, aspect, baseRatio, scale, background, foreground, color: paletteColor,
            fonts, drawShape, colorEmoji, everything, shown, lastLayoutKey,
            agentView, mouse, rowOffset } = o;
    const f = source && source.f;
    if (!f) return null;
    // Pinot v8 preserves xterm palette index 255 at 256 and encodes TrueColor
    // starting at 257; wide-cell and decoration flags stay in terminal layout.
    const color = paletteColor;
    const reverseBit = f.pinot ? 32 : 16;
    const ratio = thZoomedRatio(baseRatio, scale, bounds.width, bounds.height);
    const useAgent = Boolean(agentView && !crtOn && !bounds.lcd && typeof thAgentView === 'object' && thAgentView);
    const mPos = useAgent ? thAgentView.resolveMouse(mouse, f, rowOffset) : null;
    const box = useAgent
        ? thAgentView.layoutBox(bounds, cols, rows, cellRatio, maxCellH, ratio, Boolean(mPos))
        : thBox(bounds, cols, rows, cellRatio, maxCellH, crtOn, aspect, ratio);
    if (!box) return null;
    const { boxW, boxH, pw: pixelsWide, ph: pixelsHigh, padX, padY, contentW, contentH } = box;
    frame.style.width = boxW + 'px';
    frame.style.height = boxH + 'px';
    const padBounds = [padX / pixelsWide, padY / pixelsHigh, contentW / pixelsWide, contentH / pixelsHigh];
    const agentKey = useAgent
        ? `A:${f.col},${f.row}:${mPos ? `${mPos.col},${mPos.row}` : '-'}`
        : '';
    const layoutKey = `${pixelsWide}:${pixelsHigh}:${padX}:${padY}:${contentW}:${contentH}:${agentKey}`;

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
        thAgentView.paint(ctx, box, f, mouse, rowOffset, fonts);
    }
    ctx.globalAlpha = 1;
    source.all = false;
    return { dirty, padBounds, layoutKey, shown: f };
}

if (typeof module !== 'undefined') module.exports = { thZoomedRatio, thDrawCanvas, TH_MAX_BACKING_PX };
