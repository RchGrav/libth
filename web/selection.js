// On-screen terminal mouse selection + clipboard copy for recorded and live frames.
// Supports character-stream drag, double-click word, triple-click line, wrap-aware
// extraction, auto-copy on release, and Ctrl+C/Cmd+C interception when non-empty.
function thSelection(root, frame, getSource, shouldYieldToPtyMouse, onChange) {
    'use strict';
    let anchor = null, head = null, dragging = false, startPt = null;
    const isWordChar = (ch) => ch && /[A-Za-z0-9_./:-]/.test(ch);

    function clampCell(clientX, clientY) {
        const src = getSource(), f = src?.f;
        if (!f) return null;
        if (typeof root._thCellAt === 'function') {
            const pos = root._thCellAt(clientX, clientY, f);
            if (pos) return { col: pos.col, row: pos.row };
        }
        const box = frame.getBoundingClientRect?.();
        if (!box?.width || !box?.height) return null;
        const fc = Math.floor(((clientX - box.left) / box.width) * f.cols);
        const fr = Math.floor(((clientY - box.top) / box.height) * f.rows);
        return {
            col: Math.max(0, Math.min(f.cols - 1, fc)),
            row: Math.max(0, Math.min(f.rows - 1, fr)),
        };
    }

    function normalized() {
        if (!anchor || !head) return null;
        if (anchor.row < head.row || (anchor.row === head.row && anchor.col <= head.col)) {
            return { r0: anchor.row, c0: anchor.col, r1: head.row, c1: head.col };
        }
        return { r0: head.row, c0: head.col, r1: anchor.row, c1: anchor.col };
    }

    function rowGlyphAt(src, r, c) {
        const f = src?.f;
        if (!f || r < 0 || r >= f.rows || c < 0 || c >= f.cols) return '';
        const cells = f.s[f.active];
        return src.glyphs[cells[0][r * f.cols + c]] || ' ';
    }

    function isSoftWrapped(src, r) {
        const w = src?._wrapped;
        if (!Array.isArray(w) || r < 0 || r + 1 >= w.length) return false;
        const off = src.rowOffset || 0;
        const i0 = r + off, i1 = i0 + 1;
        return i0 >= 0 && i1 < w.length && w[i0]?.lineId !== undefined && w[i0].lineId === w[i1]?.lineId;
    }

    function extractText(src, range) {
        const f = src?.f;
        if (!f || !range) return '';
        const cells = f.s[f.active];
        const lines = [];
        let cur = '';
        for (let r = range.r0; r <= range.r1 && r < f.rows; r++) {
            const cStart = r === range.r0 ? Math.max(0, range.c0) : 0;
            const cEnd = r === range.r1 ? Math.min(f.cols - 1, range.c1) : f.cols - 1;
            let seg = '', wide = false;
            for (let c = cStart; c <= cEnd; c++) {
                const i = r * f.cols + c;
                const ch = src.glyphs[cells[0][i]] || (wide ? '' : ' ');
                seg += ch;
                wide = f.pinot ? !!(cells[3][i] & 2048) : ((cells[3][i] >> 12) & 3) === 2;
            }
            const wrapped = r < range.r1 && cEnd === f.cols - 1 && isSoftWrapped(src, r);
            if (wrapped) {
                cur += seg;
            } else {
                cur += seg.replace(/ +$/, '');
                lines.push(cur);
                cur = '';
            }
        }
        if (cur) lines.push(cur);
        return lines.join('\n');
    }

    function copyText(text) {
        if (!text) return false;
        const nav = typeof navigator !== 'undefined' ? navigator : null;
        if (nav?.clipboard?.writeText) {
            try { nav.clipboard.writeText(text).catch?.(() => fallbackCopy(text)); return true; } catch {}
        }
        return fallbackCopy(text);
    }

    function fallbackCopy(text) {
        if (typeof document === 'undefined' || !document.createElement) return false;
        const prev = document.activeElement;
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0;';
        document.body?.appendChild(ta);
        ta.select?.();
        let ok = false;
        try { ok = Boolean(document.execCommand?.('copy')); } catch {}
        ta.remove?.();
        try { prev?.focus?.({ preventScroll: true }); } catch {}
        return ok;
    }

    function selectWord(src, cell) {
        const f = src?.f;
        if (!f || !cell) return;
        const target = rowGlyphAt(src, cell.row, cell.col);
        const matchWord = isWordChar(target);
        let c0 = cell.col, c1 = cell.col;
        while (c0 > 0 && isWordChar(rowGlyphAt(src, cell.row, c0 - 1)) === matchWord &&
               (matchWord || rowGlyphAt(src, cell.row, c0 - 1) === target)) c0--;
        while (c1 < f.cols - 1 && isWordChar(rowGlyphAt(src, cell.row, c1 + 1)) === matchWord &&
               (matchWord || rowGlyphAt(src, cell.row, c1 + 1) === target)) c1++;
        anchor = { row: cell.row, col: c0 };
        head = { row: cell.row, col: c1 };
        onChange?.();
    }

    function selectLine(src, cell) {
        const f = src?.f;
        if (!f || !cell) return;
        anchor = { row: cell.row, col: 0 };
        head = { row: cell.row, col: f.cols - 1 };
        onChange?.();
    }

    function clear() {
        if (!anchor && !head) return;
        anchor = head = null;
        dragging = false;
        onChange?.();
    }

    function hasSelection() {
        return Boolean(anchor && head);
    }

    function selectedText() {
        const r = normalized();
        return r ? extractText(getSource(), r) : '';
    }

    const onDown = (e) => {
        if (!e.isPrimary || e.button !== 0 || e.altKey || e._thClaimed) return;
        if (shouldYieldToPtyMouse?.(e)) return;
        const src = getSource();
        const cell = clampCell(e.clientX, e.clientY);
        if (!src || !cell) return;
        e.preventDefault();
        if (e.detail === 2) { selectWord(src, cell); copyText(selectedText()); return; }
        if (e.detail >= 3) { selectLine(src, cell); copyText(selectedText()); return; }
        dragging = true;
        startPt = { x: e.clientX, y: e.clientY };
        anchor = head = cell;
    };

    const onMove = (e) => {
        if (!dragging) return;
        if (!(e.buttons & 1)) { onUp(e); return; }
        if (startPt && Math.hypot(e.clientX - startPt.x, e.clientY - startPt.y) < 4 && anchor.row === head.row && anchor.col === head.col) return;
        const cell = clampCell(e.clientX, e.clientY);
        if (!cell) return;
        if (cell.row !== head.row || cell.col !== head.col) {
            head = cell;
            onChange?.();
        }
    };

    const onUp = (e) => {
        if (!dragging) return;
        dragging = false;
        const moved = startPt ? Math.hypot((e.clientX ?? startPt.x) - startPt.x, (e.clientY ?? startPt.y) - startPt.y) : 0;
        startPt = null;
        if (moved < 4 && anchor && head && anchor.row === head.row && anchor.col === head.col) {
            clear();
            return;
        }
        onChange?.();
        const txt = selectedText();
        if (txt) copyText(txt);
    };

    const onKey = (e) => {
        if (!hasSelection()) return;
        if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'c') {
            copyText(selectedText());
            e.preventDefault();
            e.stopImmediatePropagation?.();
        } else if (e.key === 'Escape' && !root.querySelector?.('[data-search-ui]:not([hidden])')) {
            clear();
            e.preventDefault();
        }
    };

    const onCopy = (e) => {
        const txt = selectedText();
        if (!txt) return;
        e.clipboardData?.setData?.('text/plain', txt);
        e.preventDefault?.();
    };

    const win = typeof window !== 'undefined' ? window : null;
    frame?.addEventListener?.('pointerdown', onDown);
    win?.addEventListener?.('pointermove', onMove);
    win?.addEventListener?.('pointerup', onUp);
    root?.addEventListener?.('keydown', onKey, true);
    root?.addEventListener?.('copy', onCopy);

    return {
        get range() { return normalized(); },
        hasSelection,
        selectedText,
        copy: () => copyText(selectedText()),
        clear,
        extractText,
        selectWord: (c) => selectWord(getSource(), c),
        selectLine: (c) => selectLine(getSource(), c),
        setRange(a, b) { anchor = a; head = b; onChange?.(); },
        dispose() {
            frame?.removeEventListener?.('pointerdown', onDown);
            win?.removeEventListener?.('pointermove', onMove);
            win?.removeEventListener?.('pointerup', onUp);
            root?.removeEventListener?.('keydown', onKey, true);
            root?.removeEventListener?.('copy', onCopy);
        },
    };
}

if (typeof module !== 'undefined') module.exports = thSelection;
