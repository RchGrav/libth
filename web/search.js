// Non-blocking floating top type-to-search bar targeting frames directly in
// both offline recordings and live PNSTRM02 streams. Typing jumps straight to
// the first matching frame and highlights hits on the canvas; Play and
// scrubbing both skip non-matching gaps while the floating search box is open.
function thSearch(root, stage, frame, state, redraw, jump, fail) {
    const script = document.currentScript.textContent.split('/* end worker */')[0];
    const button = root.querySelector('[data-find]');
    const pbBtn = root.querySelector('[data-playback]');
    const scrubWrap = root.querySelector('[data-scrub-wrap]');
    const trackCanvas = root.querySelector('[data-search-track]');
    if (button) {
        button.hidden = Boolean(pbBtn?.hidden);
        button.onclick = () => (open ? close() : begin());
    }
    const BEAT_NS = 62500000;
    const BEAT_S = 0.0625;
    let worker, open = false, query = '', generation = 0, sessionGen = 0, segment = 0;
    let frames = [], onsets = [], frameIdx = 0, pendingJump = false, exact = null, done = false;
    let carry = 0;

    const host = stage.parentElement;
    const ui = document.createElement('div');
    ui.dataset.searchUi = '';
    ui.hidden = true;
    ui.innerHTML =
        '<input type="text" data-search-input placeholder="Find frames…" autocomplete="off" spellcheck="false" aria-label="Search recording frames">' +
        '<span data-search-status></span>' +
        '<button type="button" data-search-prev title="Previous matching frame (↑ / Shift+Enter)" aria-label="Previous match">‹ Prev</button>' +
        '<button type="button" data-search-next title="Next matching frame (↓ / Enter)" aria-label="Next match">Next ›</button>' +
        '<button type="button" data-search-clear title="Clear search">Clear</button>' +
        '<button type="button" data-search-close title="Close search (Esc)" aria-label="Close search">✕</button>';
    host.append(ui);
    const $u = (s) => ui.querySelector(s);
    const inputEl = $u('[data-search-input]');
    const statusEl = $u('[data-search-status]');
    const prevBtn = $u('[data-search-prev]');
    const nextBtn = $u('[data-search-next]');
    const clearBtn = $u('[data-search-clear]');
    const closeBtn = $u('[data-search-close]');

    const isFiltering = () => Boolean(open && thFold(query));

    function paintTrack(elapsedSec, durationSec) {
        if (typeof thPaintSearchTrack === 'function') {
            thPaintSearchTrack(trackCanvas, scrubWrap, isFiltering(), frames, elapsedSec, durationSec);
        }
    }

    function reset(idx) {
        worker?.terminate();
        worker = null;
        open = pendingJump = done = false;
        ui.hidden = true;
        if (button?.lastChild) button.lastChild.data = 'Find';
        query = '';
        inputEl.value = '';
        frames = [];
        onsets = [];
        frameIdx = 0;
        carry = 0;
        exact = null;
        segment = idx;
        paintTrack(0, 0);
    }

    function scope() {
        const { at, start, end, smooth } = state();
        return {
            center: Math.round(at * 1e9),
            start: Math.round(start * 1e9),
            end: Math.round(end * 1e9),
            place: at,
            smooth,
            mouse: root.dataset.mouseReporting === 'on',
        };
    }

    function send(data) {
        if (!worker) return;
        worker.postMessage({ ...data, height: 20, sessionGen, generation: ++generation, query: thFold(query) });
    }

    function currentEpisode() {
        if (!onsets.length) return 0;
        let cur = 0;
        for (let k = 0; k < onsets.length; k++) {
            if (onsets[k] <= frameIdx) cur = k;
        }
        return cur;
    }

    function renderUi() {
        if (!open) return;
        const folded = thFold(query);
        if (!folded) statusEl.textContent = '';
        else if (!done && !frames.length) statusEl.textContent = 'Scanning…';
        else if (!frames.length) statusEl.textContent = 'No matches';
        else if (onsets.length > 1) {
            statusEl.textContent = `${currentEpisode() + 1} / ${onsets.length}`;
        } else {
            const label = frames.length === 1 ? 'frame' : 'frames';
            statusEl.textContent = `${frameIdx + 1} / ${frames.length} ${label}`;
        }
        prevBtn.disabled = nextBtn.disabled = frames.length === 0;
        clearBtn.disabled = !query;
    }

    function jumpToIdx(i, focusHit) {
        if (!frames.length) return;
        frameIdx = ((i % frames.length) + frames.length) % frames.length;
        const fr = frames[frameIdx];
        carry = 0;
        exact = focusHit ? { ...fr, live: Boolean(state().liveSnapshot?.()) } : null;
        jump(fr.at / 1e9);
        renderUi();
    }

    function stepEpisode(dir) {
        if (!frames.length) return;
        if (onsets.length > 1) {
            const cur = currentEpisode();
            const next = ((cur + dir) % onsets.length + onsets.length) % onsets.length;
            jumpToIdx(onsets[next], true);
        } else {
            jumpToIdx(frameIdx + dir, true);
        }
    }

    function snapScrub(targetSec) {
        if (!isFiltering() || !frames.length || typeof thSnapMatchSec !== 'function') return targetSec;
        const res = thSnapMatchSec(frames, targetSec);
        if (res.index >= 0) {
            frameIdx = res.index;
            exact = null;
            renderUi();
        }
        return res.sec;
    }

    function stepFrame(curSec, dir) {
        if (!isFiltering() || !frames.length || typeof thStepMatchSec !== 'function') return null;
        const res = thStepMatchSec(frames, curSec, dir);
        if (!res) return null;
        frameIdx = res.index;
        exact = null;
        renderUi();
        return res.sec;
    }

    function begin() {
        const snap = typeof state().liveSnapshot === 'function' ? state().liveSnapshot() : null;
        const staleLive = snap && snap.sessionGen !== sessionGen;
        if (!worker || staleLive) {
            const prevQuery = query;
            reset(segment);
            query = prevQuery;
            if (snap) sessionGen = snap.sessionGen;
            const url = URL.createObjectURL(new Blob([script, '\nthSearchWorker();})({});'], { type: 'text/javascript' }));
            worker = new Worker(url);
            URL.revokeObjectURL(url);
            worker.onerror = (e) => fail(Error(e.message));
            worker.onmessage = ({ data }) => {
                if (data.generation !== generation) return;
                if (data.sessionGen !== undefined && data.sessionGen !== sessionGen) return;
                done = Boolean(data.done);
                frames = Array.isArray(data.frames) ? data.frames : [];
                onsets = Array.isArray(data.onsets) ? data.onsets : [];
                const folded = thFold(query);
                if (!folded || !frames.length) {
                    frameIdx = 0;
                    pendingJump = false;
                } else if (pendingJump) {
                    pendingJump = false;
                    jumpToIdx(0, true);
                    return;
                } else if (frameIdx >= frames.length) {
                    frameIdx = 0;
                }
                renderUi();
                redraw();
            };
            const pinotEl = root.querySelector('[data-pinot-archive]');
            send({ scope: scope(), source: snap ? { liveSnapshot: snap } : { chunks: [], pinot: pinotEl ? pinotEl.textContent : null } });
        }
        open = true;
        ui.hidden = false;
        if (button?.lastChild) button.lastChild.data = 'Close search';
        inputEl.value = query;
        inputEl.focus({ preventScroll: true });
        try { inputEl.setSelectionRange(query.length, query.length); } catch {}
        renderUi();
        redraw();
    }

    function close() {
        open = pendingJump = false;
        ui.hidden = true;
        if (button?.lastChild) button.lastChild.data = 'Find';
        exact = null;
        paintTrack(0, 0);
        root.focus({ preventScroll: true });
        redraw();
    }

    function stepPlay(curSec, dtSec, rate, loop = true) {
        if (!isFiltering() || !frames.length) return null;
        const mag = Math.abs(rate || 1), dir = (rate || 1) >= 0 ? 1 : -1;
        const curNs = Math.round(curSec * 1e9);
        if (frameIdx < 0 || frameIdx >= frames.length) frameIdx = 0;
        const fCur = frames[frameIdx];
        if (Math.abs(curNs - fCur.at) > BEAT_NS * 2) {
            const snapped = typeof thSnapMatchSec === 'function' ? thSnapMatchSec(frames, curSec) : null;
            frameIdx = snapped && snapped.index >= 0 ? snapped.index : 0;
        }
        const cur = frames[frameIdx];
        const nextIdx = (frameIdx + dir + frames.length) % frames.length;
        const nxt = frames[nextIdx];
        const contiguous = dir > 0
            ? (nextIdx > frameIdx && nxt.at - cur.at <= BEAT_NS)
            : (nextIdx < frameIdx && cur.at - nxt.at <= BEAT_NS);
        if (contiguous && mag >= 1 / 16) {
            const moved = curSec + dir * Math.max(0, dtSec) * mag;
            const nxtSec = nxt.at / 1e9;
            if ((dir > 0 && moved < nxtSec) || (dir < 0 && moved > nxtSec)) {
                carry = 0;
                return { sec: moved, frame: cur };
            }
            const extraSteps = Math.max(1, Math.floor(Math.abs(moved - cur.at / 1e9) / BEAT_S));
            const targetIdx = Math.max(0, Math.min(frames.length - 1, frameIdx + dir * extraSteps));
            frameIdx = targetIdx;
            carry = 0;
            renderUi();
            const target = frames[frameIdx];
            return { sec: target.at / 1e9, frame: target };
        }
        carry += Math.max(0, dtSec) * mag;
        if (carry < BEAT_S) return { sec: cur.at / 1e9, frame: cur };
        const steps = Math.max(1, Math.floor(carry / BEAT_S));
        carry = carry % BEAT_S;
        if (!loop) {
            const rawNext = frameIdx + dir * steps;
            if (rawNext >= frames.length || rawNext < 0) {
                frameIdx = rawNext >= frames.length ? frames.length - 1 : 0;
                carry = 0;
                renderUi();
                const edge = frames[frameIdx];
                return { sec: edge.at / 1e9, frame: edge, ended: true };
            }
        }
        frameIdx = (frameIdx + dir * steps + frames.length * steps) % frames.length;
        renderUi();
        const target = frames[frameIdx];
        return { sec: target.at / 1e9, frame: target };
    }

    inputEl.addEventListener('input', () => {
        query = inputEl.value;
        pendingJump = Boolean(thFold(query));
        exact = null;
        if (!pendingJump) { frames = []; onsets = []; frameIdx = 0; }
        send({ key: 'literal' });
        renderUi();
        redraw();
    });
    inputEl.addEventListener('keydown', (e) => {
        if (e.metaKey || e.altKey) return;
        if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); }
        else if (e.key === 'ArrowDown' || (e.key === 'Enter' && !e.shiftKey)) {
            e.preventDefault(); e.stopPropagation(); stepEpisode(1);
        } else if (e.key === 'ArrowUp' || (e.key === 'Enter' && e.shiftKey)) {
            e.preventDefault(); e.stopPropagation(); stepEpisode(-1);
        }
    });
    prevBtn.onclick = () => stepEpisode(-1);
    nextBtn.onclick = () => stepEpisode(1);
    clearBtn.onclick = () => {
        query = '';
        inputEl.value = '';
        frames = [];
        onsets = [];
        frameIdx = 0;
        pendingJump = false;
        exact = null;
        send({ key: 'literal' });
        renderUi();
        redraw();
        inputEl.focus({ preventScroll: true });
    };
    closeBtn.onclick = () => close();

    root.addEventListener('keydown', (e) => {
        if (e.metaKey || e.altKey || e.ctrlKey || e.target !== root) return;
        if (e.key === 'f' || e.key === '/') {
            e.preventDefault();
            e.stopImmediatePropagation();
            begin();
        } else if (open && e.key === 'Escape') {
            e.preventDefault();
            e.stopImmediatePropagation();
            close();
        }
    }, true);

    function action(c) {
        if (c.action === 'search-open') begin();
        else if (c.action === 'search-close') close();
        else if (c.action === 'search-type') {
            query += c.text || '';
            inputEl.value = query;
            pendingJump = Boolean(thFold(query));
            send({ key: 'literal' });
        } else if (c.action === 'search-next') stepEpisode(1);
        else if (c.action === 'search-prev') stepEpisode(-1);
    }

    function show(rec, at, smooth) {
        if (!exact) { rec.show(at, smooth); return rec; }
        if (exact.live) rec.show(at, smooth);
        else rec.show(at, false);
        if (rec?.f?.pinot && typeof thPinotFocusHit === 'function') thPinotFocusHit(rec, exact);
        return rec;
    }

    function onLiveHistory() {
        if (!open || !worker || typeof state().liveSnapshot !== 'function') return;
        const snap = state().liveSnapshot();
        if (!snap) return;
        sessionGen = snap.sessionGen;
        send({ scope: scope(), source: { liveSnapshot: snap } });
    }

    return {
        reset,
        show,
        paint: (s) => s,
        action,
        onLiveHistory,
        exact: () => exact,
        resume: () => { exact = null; },
        isFiltering,
        needle: () => (open ? thFold(query) : ''),
        matchFrames: () => (isFiltering() ? frames : null),
        snapScrub,
        stepFrame,
        paintTrack,
        stepPlay,
    };
}
