// Optional Agent View overlay for terminal playback.
// Matches Backmux's screenshot ruler framing (src/screen/render.c & render_ruler.h):
//   - #2a2e37 top and left ruler bands with 1-cell blank gutter before viewport
//   - #f2f2f2 axis rules, 1/5/10 ticks, column labels every 10, every row number
//   - #ff3b30 cursor column/row markers and callout numbers
//   - #00e5ff mouse reticle + crosshair arms + markers (label-separated from cursor)
//   - CURSOR / SIZE / MOUSE status footer below a 1-cell blank gutter
(function (root) {
    'use strict';
    const RULER_BG = '#2a2e37';
    const RULER_FG = '#f2f2f2';
    const CURSOR_MARK = '#ff3b30';
    const MOUSE_MARK = '#00e5ff';
    const MAX_PX = 4096;

    function digitsOf(n) {
        return String(Math.max(0, n | 0)).length;
    }

    function footerSegmentsFor(cols, rows, mouseInfo) {
        const segs = [
            { text: `CURSOR: col ${mouseInfo.curCol}, row ${mouseInfo.curRow}`, isMouse: false },
            { text: `SIZE: ${cols}x${rows}`, isMouse: false },
        ];
        if (mouseInfo.hasMouse) {
            segs.push({ text: `MOUSE: col ${mouseInfo.mCol}, row ${mouseInfo.mRow}`, isMouse: true });
        }
        let avail = Math.max(1, cols);
        for (const s of segs) if (s.text.length > avail) avail = s.text.length;
        const placed = [];
        let line = 0, col = 0, maxCols = 0;
        for (const s of segs) {
            if (col > 0 && col + 3 + s.text.length > avail) { line++; col = 0; }
            if (col > 0) col += 3;
            placed.push({ text: s.text, line, col, isMouse: s.isMouse });
            col += s.text.length;
            if (col > maxCols) maxCols = col;
        }
        return { segments: placed, linesCount: line + 1, maxCols };
    }

    function footerLinesFor(cols, rows, mouseInfo) {
        const info = footerSegmentsFor(cols, rows, mouseInfo);
        const lines = Array.from({ length: info.linesCount }, () => '');
        for (const seg of info.segments) {
            if (lines[seg.line].length < seg.col) lines[seg.line] += ' '.repeat(seg.col - lines[seg.line].length);
            lines[seg.line] += seg.text;
        }
        return lines;
    }

    function metrics(cols, rows, hasMouse) {
        const leftBandCols = digitsOf(rows - 1) + 1.25;
        const topBandRows = 1 + 10 / 16;
        const lmCols = leftBandCols + 1;
        const tmRows = topBandRows + 1;
        const info = footerSegmentsFor(cols, rows, {
            curCol: Math.max(0, cols - 1),
            curRow: Math.max(0, rows - 1),
            hasMouse: Boolean(hasMouse),
            mCol: Math.max(0, cols - 1),
            mRow: Math.max(0, rows - 1),
        });
        const totalCols = lmCols + Math.max(cols, info.maxCols);
        const totalRows = tmRows + rows + 1 + info.linesCount;
        return { leftBandCols, topBandRows, lmCols, tmRows, footRows: info.linesCount, totalCols, totalRows };
    }

    function layoutBox(bounds, cols, rows, cellRatio, maxCellH, ratio, hasMouse, fixedScreen) {
        const { width: availW, height: availH } = bounds;
        if (!availW || !availH || !cols || !rows) return null;
        const m = metrics(cols, rows, hasMouse);
        if (fixedScreen) {
            let pw = Math.max(1, Math.round(availW * ratio));
            let ph = Math.max(1, Math.round(availH * ratio));
            if (pw > MAX_PX || ph > MAX_PX) {
                const k = MAX_PX / Math.max(pw, ph);
                pw = Math.max(1, Math.round(pw * k));
                ph = Math.max(1, Math.round(ph * k));
            }
            const insetX = bounds.lcd ? 0.96 : 0.91, insetY = bounds.lcd ? 0.96 : 0.89;
            const ch = Math.min((ph * insetY) / m.totalRows, (pw * insetX) / (m.totalCols * cellRatio));
            const cw = ch * cellRatio;
            const ox = Math.floor((pw - m.totalCols * cw) / 2);
            const oy = Math.floor((ph - m.totalRows * ch) / 2);
            return {
                boxW: availW, boxH: availH, pw, ph,
                ox, oy,
                padX: Math.round(ox + m.lmCols * cw),
                padY: Math.round(oy + m.tmRows * ch),
                contentW: Math.max(1, Math.round(cols * cw)),
                contentH: Math.max(1, Math.round(rows * ch)),
                bl: Math.round(m.leftBandCols * cw),
                bt: Math.round(m.topBandRows * ch),
                cw, ch,
                metrics: m,
            };
        }
        const maxH = Number.isFinite(maxCellH) ? maxCellH : Infinity;
        const cellHCss = Math.min(maxH, availH / m.totalRows, availW / (m.totalCols * cellRatio));
        const boxW = m.totalCols * cellHCss * cellRatio;
        const boxH = m.totalRows * cellHCss;
        let pw = Math.max(1, Math.round(boxW * ratio));
        let ph = Math.max(1, Math.round(boxH * ratio));
        if (pw > MAX_PX || ph > MAX_PX) {
            const k = MAX_PX / Math.max(pw, ph);
            pw = Math.max(1, Math.round(pw * k));
            ph = Math.max(1, Math.round(ph * k));
        }
        const ch = ph / m.totalRows;
        const cw = pw / m.totalCols;
        const padX = Math.round(m.lmCols * cw);
        const padY = Math.round(m.tmRows * ch);
        const contentW = Math.max(1, Math.round(cols * cw));
        const contentH = Math.max(1, Math.round(rows * ch));
        return {
            boxW, boxH, pw, ph, ox: 0, oy: 0, padX, padY, contentW, contentH,
            bl: Math.round(m.leftBandCols * cw),
            bt: Math.round(m.topBandRows * ch),
            cw, ch,
            metrics: m,
        };
    }

    function rulerLabelAt(col, cols, lm, right, cw) {
        const clamped = Math.max(0, Math.min(cols - 1, col | 0));
        const width = digitsOf(clamped) * cw;
        let x = lm + clamped * cw + (cw - width) / 2;
        if (x < lm) x = lm;
        if (x + width > right) x = right - width;
        return { col: clamped, x, width };
    }

    function separateLabels(mouse, cursor, lm, right) {
        if (mouse.col === cursor.col) {
            mouse.width = 0;
            return;
        }
        const a = mouse.col < cursor.col ? mouse : cursor;
        const b = a === mouse ? cursor : mouse;
        if (a.x + a.width <= b.x) return;
        let split = (a.x + a.width + b.x) / 2;
        if (split < lm + a.width) split = lm + a.width;
        if (split > right - b.width) split = right - b.width;
        a.x = split - a.width;
        b.x = split;
    }

    function overlaps(label, x, w, margin) {
        return label.width > 0 && x < label.x + label.width + margin && x + w > label.x - margin;
    }

    function resolveMouse(mouse, f, offset) {
        if (!mouse?.valid || !f) return null;
        if (f.pinot && (f.scrollUp || 0) > 0) return null;
        const row = typeof root.thPinotPointer?.projectY === 'function'
            ? root.thPinotPointer.projectY(mouse, f, offset || 0)
            : mouse.y - (offset || 0);
        if (!Number.isFinite(row) || mouse.x < 0 || mouse.x >= f.cols || row < 0 || row >= f.rows) {
            return null;
        }
        return {
            x: mouse.x,
            y: row,
            col: Math.max(0, Math.min(f.cols - 1, Math.floor(mouse.x))),
            row: Math.max(0, Math.min(f.rows - 1, Math.floor(row))),
        };
    }

    function paint(ctx, box, f, mouse, offset, fonts, themeBg) {
        const { pw, ph, padX: lm, padY: tm, contentW, contentH, bl, bt, cw, ch } = box;
        const ox = box.ox || 0, oy = box.oy || 0;
        const cols = f.cols, rows = f.rows;
        const s = Math.max(1, ch / 16);
        const tick = 8 * s;
        const axisY = oy + bt - tick - s;
        const axisX = ox + bl - tick - s;
        const mPos = resolveMouse(mouse, f, offset);
        const curCol = Math.max(0, Math.min(cols - 1, f.col | 0));
        const curRow = Math.max(0, Math.min(rows - 1, f.row | 0));
        const bg = themeBg || '#16181d';

        ctx.save();
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.globalAlpha = 1;

        // Outer margins / footer / 1-cell gutter match terminal theme background (src/screen/render.c).
        ctx.fillStyle = bg;
        if (oy > 0) ctx.fillRect(0, 0, pw, oy);
        if (ox > 0) ctx.fillRect(0, 0, ox, ph);
        ctx.fillRect(0, tm + contentH, pw, ph - (tm + contentH));
        ctx.fillRect(lm + contentW, 0, pw - (lm + contentW), tm + contentH);
        ctx.fillRect(ox + bl, oy + bt, lm - (ox + bl), tm + contentH - (oy + bt));
        ctx.fillRect(ox + bl, oy + bt, lm + contentW - (ox + bl), tm - (oy + bt));

        // Ruler band backgrounds (leaving the 1-cell gutter and viewport intact).
        ctx.fillStyle = RULER_BG;
        ctx.fillRect(ox, oy, lm + contentW - ox, bt);
        ctx.fillRect(ox, oy, bl, tm + contentH - oy);

        // Axis rules.
        ctx.fillStyle = RULER_FG;
        ctx.fillRect(lm, axisY, contentW, s);
        ctx.fillRect(axisX, tm, s, contentH);

        const fontSize = ch / 1.25;
        ctx.font = `${fontSize}px ${fonts}`;
        ctx.textBaseline = 'middle';

        const cursorLbl = rulerLabelAt(curCol, cols, lm, pw, cw);
        const mouseLbl = mPos ? rulerLabelAt(mPos.col, cols, lm, pw, cw) : { col: -1, x: 0, width: 0 };
        if (mPos) separateLabels(mouseLbl, cursorLbl, lm, pw);

        // Regular column ticks and labels every 10.
        ctx.textAlign = 'left';
        for (let c = 0; c < cols; c++) {
            const len = c % 10 === 0 ? tick : c % 5 === 0 ? tick * 0.75 : tick * 0.5;
            const tx = lm + c * cw + cw / 2 - s / 2;
            ctx.fillStyle = RULER_FG;
            ctx.fillRect(tx, axisY, s, len + s);
            if (c % 10 === 0) {
                const lx = lm + c * cw;
                const lw = digitsOf(c) * cw;
                if (overlaps(cursorLbl, lx, lw, s) || overlaps(mouseLbl, lx, lw, s)) continue;
                ctx.fillText(String(c), lx, axisY - ch / 2);
            }
        }

        // Regular row ticks and every row number.
        ctx.textAlign = 'right';
        for (let r = 0; r < rows; r++) {
            const len = r % 10 === 0 ? tick : r % 5 === 0 ? tick * 0.75 : tick * 0.5;
            const ty = tm + r * ch + ch / 2 - s / 2;
            ctx.fillStyle = RULER_FG;
            ctx.fillRect(axisX, ty, len + s, s);
            ctx.fillText(String(r), axisX - s * 2, tm + r * ch + ch / 2);
        }

        // Highlighted mouse (cyan) and cursor (red) markers (cursor drawn last).
        const marks = [];
        if (mPos) marks.push({ lbl: mouseLbl, row: mPos.row, color: MOUSE_MARK });
        marks.push({ lbl: cursorLbl, row: curRow, color: CURSOR_MARK });
        for (const mk of marks) {
            ctx.fillStyle = mk.color;
            const tx = lm + mk.lbl.col * cw + cw / 2 - s;
            ctx.fillRect(tx, axisY - s, 2 * s, tick + 2 * s);
            if (mk.lbl.width > 0) {
                ctx.textAlign = 'left';
                ctx.fillText(String(mk.lbl.col), mk.lbl.x, axisY - ch / 2);
            }
            const ty = tm + mk.row * ch + ch / 2 - s;
            ctx.fillRect(axisX - s, ty, tick + 2 * s, 2 * s);
            ctx.fillStyle = RULER_BG;
            ctx.fillRect(ox, tm + mk.row * ch, axisX - ox - s, ch);
            ctx.fillStyle = mk.color;
            ctx.textAlign = 'right';
            ctx.fillText(String(mk.row), axisX - s * 2, tm + mk.row * ch + ch / 2);
        }

        // Cyan 50%-alpha reticle + short crosshair arms over the active mouse cell.
        if (mPos) {
            const mx = lm + mPos.col * cw;
            const my = tm + mPos.row * ch;
            const arm = 4 * s;
            ctx.fillStyle = MOUSE_MARK;
            ctx.globalAlpha = 0.5;
            ctx.fillRect(mx - s, my - s, cw + 2 * s, s);
            ctx.fillRect(mx - s, my + ch, cw + 2 * s, s);
            ctx.fillRect(mx - s, my, s, ch);
            ctx.fillRect(mx + cw, my, s, ch);
            ctx.fillRect(mx + cw / 2 - s / 2, my - s - arm, s, arm);
            ctx.fillRect(mx + cw / 2 - s / 2, my + ch + s, s, arm);
            ctx.fillRect(mx - s - arm, my + ch / 2 - s / 2, arm, s);
            ctx.fillRect(mx + cw + s, my + ch / 2 - s / 2, arm, s);
            ctx.globalAlpha = 1;
        }

        // Status footer below a 1-cell blank gutter (MOUSE segment colored cyan).
        const foot = footerSegmentsFor(cols, rows, {
            curCol, curRow,
            hasMouse: Boolean(mPos),
            mCol: mPos ? mPos.col : 0,
            mRow: mPos ? mPos.row : 0,
        });
        ctx.textAlign = 'left';
        for (const seg of foot.segments) {
            ctx.fillStyle = seg.isMouse ? MOUSE_MARK : RULER_FG;
            ctx.fillText(seg.text, lm + seg.col * cw, tm + contentH + (1.5 + seg.line) * ch);
        }
        ctx.restore();
    }

    root.thAgentView = { metrics, layoutBox, paint, footerLinesFor, footerSegmentsFor, resolveMouse };
    if (typeof module !== 'undefined') module.exports = root.thAgentView;
})(typeof globalThis !== 'undefined' ? globalThis : window);
