// Agent View coordinate ruler & interactive cell reticle overlay for Web Player.
// Matches Backmux's screenshot ruler framing (src/screen/render.c & render_ruler.h):
//   - #2a2e37 top and left ruler bands with 1-cell blank gutter before viewport
//   - #f2f2f2 axis rules, 1/5/10 ticks, column labels every 10, every row number
//   - #ff3b30 cursor column/row markers and callout numbers
//   - #00e5ff recorded pointer reticle + crosshair arms + markers
//   - #fbbf24 (hover) / #34d399 (pinned) interactive agent target reticle & callout
//   - CURSOR / SIZE / MOUSE / TARGET status footer below a 1-cell blank gutter
(function (root) {
    'use strict';
    const RULER_BG = '#2a2e37';
    const RULER_FG = '#f2f2f2';
    const CURSOR_MARK = '#ff3b30';
    const MOUSE_MARK = '#00e5ff';
    const TARGET_MARK = '#fbbf24';
    const PIN_MARK = '#34d399';
    const MAX_PX = 4096;

    function digitsOf(n) {
        return String(Math.max(0, n | 0)).length;
    }

    function resolveTarget(target, f) {
        if (!target || !f || !Number.isInteger(target.col) || !Number.isInteger(target.row)) return null;
        if (target.col < 0 || target.col >= f.cols || target.row < 0 || target.row >= f.rows) return null;
        return {
            col: target.col | 0,
            row: target.row | 0,
            pinned: Boolean(target.pinned),
        };
    }

    function footerSegmentsFor(cols, rows, mouseInfo) {
        const segs = [
            { text: `CURSOR: col ${mouseInfo.curCol}, row ${mouseInfo.curRow}`, kind: 'cursor' },
            { text: `SIZE: ${cols}x${rows}`, kind: 'base' },
        ];
        if (mouseInfo.hasMouse) {
            segs.push({ text: `MOUSE: col ${mouseInfo.mCol}, row ${mouseInfo.mRow}`, isMouse: true, kind: 'mouse' });
        }
        if (mouseInfo.hasTarget) {
            const tag = mouseInfo.tPinned ? 'PINNED' : 'TARGET';
            segs.push({ text: `${tag}: col ${mouseInfo.tCol}, row ${mouseInfo.tRow}`, kind: mouseInfo.tPinned ? 'pin' : 'target' });
        }
        let avail = Math.max(1, cols);
        for (const s of segs) if (s.text.length > avail) avail = s.text.length;
        const placed = [];
        let line = 0, col = 0, maxCols = 0;
        for (const s of segs) {
            if (col > 0 && col + 3 + s.text.length > avail) { line++; col = 0; }
            if (col > 0) col += 3;
            placed.push({ text: s.text, line, col, isMouse: Boolean(s.isMouse), kind: s.kind });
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

    function metrics(cols, rows, hasMouse, hasTarget) {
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
            hasTarget: Boolean(hasTarget),
            tCol: Math.max(0, cols - 1),
            tRow: Math.max(0, rows - 1),
            tPinned: true,
        });
        const totalCols = lmCols + Math.max(cols, info.maxCols);
        const totalRows = tmRows + rows + 1 + info.linesCount;
        return { leftBandCols, topBandRows, lmCols, tmRows, footRows: info.linesCount, totalCols, totalRows };
    }

    function layoutBox(bounds, cols, rows, cellRatio, maxCellH, ratio, hasMouse, fixedScreen, hasTarget) {
        const { width: availW, height: availH } = bounds;
        if (!availW || !availH || !cols || !rows) return null;
        const m = metrics(cols, rows, hasMouse, hasTarget);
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

    function separateLabels(secondary, primary, lm, right) {
        if (secondary.width <= 0 || primary.width <= 0) return;
        if (secondary.col === primary.col) {
            secondary.width = 0;
            return;
        }
        const a = secondary.col < primary.col ? secondary : primary;
        const b = a === secondary ? primary : secondary;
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

    function paintReticle(ctx, mx, my, cw, ch, s, color, alpha, fullCross, lm, tm, contentW, contentH) {
        const arm = 4 * s;
        ctx.fillStyle = color;
        if (fullCross) {
            ctx.globalAlpha = 0.16;
            ctx.fillRect(lm, my + ch / 2 - s / 2, contentW, s);
            ctx.fillRect(mx + cw / 2 - s / 2, tm, s, contentH);
        }
        ctx.globalAlpha = alpha;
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

    function paint(ctx, box, f, mouse, offset, fonts, themeBg, target) {
        const { pw, ph, padX: lm, padY: tm, contentW, contentH, bl, bt, cw, ch } = box;
        const ox = box.ox || 0, oy = box.oy || 0;
        const cols = f.cols, rows = f.rows;
        const s = Math.max(1, ch / 16);
        const tick = 8 * s;
        const axisY = oy + bt - tick - s;
        const axisX = ox + bl - tick - s;
        const mPos = resolveMouse(mouse, f, offset);
        const tPos = resolveTarget(target, f);
        const curCol = Math.max(0, Math.min(cols - 1, f.col | 0));
        const curRow = Math.max(0, Math.min(rows - 1, f.row | 0));
        const bg = themeBg || '#16181d';

        ctx.save();
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.globalAlpha = 1;

        ctx.fillStyle = bg;
        if (oy > 0) ctx.fillRect(0, 0, pw, oy);
        if (ox > 0) ctx.fillRect(0, 0, ox, ph);
        ctx.fillRect(0, tm + contentH, pw, ph - (tm + contentH));
        ctx.fillRect(lm + contentW, 0, pw - (lm + contentW), tm + contentH);
        ctx.fillRect(ox + bl, oy + bt, lm - (ox + bl), tm + contentH - (oy + bt));
        ctx.fillRect(ox + bl, oy + bt, lm + contentW - (ox + bl), tm - (oy + bt));

        ctx.fillStyle = RULER_BG;
        ctx.fillRect(ox, oy, lm + contentW - ox, bt);
        ctx.fillRect(ox, oy, bl, tm + contentH - oy);

        ctx.fillStyle = RULER_FG;
        ctx.fillRect(lm, axisY, contentW, s);
        ctx.fillRect(axisX, tm, s, contentH);

        const fontSize = ch / 1.25;
        ctx.font = `${fontSize}px ${fonts}`;
        ctx.textBaseline = 'middle';

        const cursorLbl = rulerLabelAt(curCol, cols, lm, pw, cw);
        const mouseLbl = mPos ? rulerLabelAt(mPos.col, cols, lm, pw, cw) : { col: -1, x: 0, width: 0 };
        const targetLbl = tPos ? rulerLabelAt(tPos.col, cols, lm, pw, cw) : { col: -1, x: 0, width: 0 };
        if (mPos) separateLabels(mouseLbl, cursorLbl, lm, pw);
        if (tPos) {
            separateLabels(cursorLbl, targetLbl, lm, pw);
            if (mPos) separateLabels(mouseLbl, targetLbl, lm, pw);
        }

        ctx.textAlign = 'left';
        for (let c = 0; c < cols; c++) {
            const len = c % 10 === 0 ? tick : c % 5 === 0 ? tick * 0.75 : tick * 0.5;
            const tx = lm + c * cw + cw / 2 - s / 2;
            ctx.fillStyle = RULER_FG;
            ctx.fillRect(tx, axisY, s, len + s);
            if (c % 10 === 0) {
                const lx = lm + c * cw;
                const lw = digitsOf(c) * cw;
                if (overlaps(cursorLbl, lx, lw, s) || overlaps(mouseLbl, lx, lw, s) || overlaps(targetLbl, lx, lw, s)) continue;
                ctx.fillText(String(c), lx, axisY - ch / 2);
            }
        }

        ctx.textAlign = 'right';
        for (let r = 0; r < rows; r++) {
            const len = r % 10 === 0 ? tick : r % 5 === 0 ? tick * 0.75 : tick * 0.5;
            const ty = tm + r * ch + ch / 2 - s / 2;
            ctx.fillStyle = RULER_FG;
            ctx.fillRect(axisX, ty, len + s, s);
            ctx.fillText(String(r), axisX - s * 2, tm + r * ch + ch / 2);
        }

        const marks = [];
        if (mPos) marks.push({ lbl: mouseLbl, row: mPos.row, color: MOUSE_MARK });
        marks.push({ lbl: cursorLbl, row: curRow, color: CURSOR_MARK });
        if (tPos) marks.push({ lbl: targetLbl, row: tPos.row, color: tPos.pinned ? PIN_MARK : TARGET_MARK });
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

        if (mPos) {
            paintReticle(ctx, lm + mPos.col * cw, tm + mPos.row * ch, cw, ch, s, MOUSE_MARK, 0.5, false, lm, tm, contentW, contentH);
        }
        if (tPos) {
            const tColor = tPos.pinned ? PIN_MARK : TARGET_MARK;
            paintReticle(ctx, lm + tPos.col * cw, tm + tPos.row * ch, cw, ch, s, tColor, tPos.pinned ? 0.92 : 0.72, true, lm, tm, contentW, contentH);
        }

        const foot = footerSegmentsFor(cols, rows, {
            curCol, curRow,
            hasMouse: Boolean(mPos),
            mCol: mPos ? mPos.col : 0,
            mRow: mPos ? mPos.row : 0,
            hasTarget: Boolean(tPos),
            tCol: tPos ? tPos.col : 0,
            tRow: tPos ? tPos.row : 0,
            tPinned: Boolean(tPos?.pinned),
        });
        ctx.textAlign = 'left';
        for (const seg of foot.segments) {
            ctx.fillStyle = seg.kind === 'mouse' ? MOUSE_MARK
                : seg.kind === 'pin' ? PIN_MARK
                : seg.kind === 'target' ? TARGET_MARK
                : RULER_FG;
            ctx.fillText(seg.text, lm + seg.col * cw, tm + contentH + (1.5 + seg.line) * ch);
        }
        ctx.restore();
    }

    root.thAgentView = { metrics, layoutBox, paint, footerLinesFor, footerSegmentsFor, resolveMouse, resolveTarget };
    if (typeof module !== 'undefined') module.exports = root.thAgentView;
})(typeof globalThis !== 'undefined' ? globalThis : window);
