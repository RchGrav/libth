// Draws a recording that web/reader.js reads, and gives it controls.
// The page holds the recording beside this script: see src/rec/html.rs.
(() => {
    'use strict';
    const root = document.currentScript.parentElement;
    const selectors = ['figure', '[data-frame]', 'canvas', '[data-cursor]', 'button',
        'select', 'input[type=range]', 'output', '[role=status]', '[data-size] select',
        '[data-agent]', '[data-agent] input', '[data-side]', '[data-side] input'];
    const [stage, frame, canvas, cursor, button, speed, seek, time, status, size,
        agentWrap, agentToggle, sideWrap, sideToggle] =
        selectors.map(selector => root.querySelector(selector));
    const ctx = canvas.getContext('2d');
    const bytes = base64 => Uint8Array.from(atob(base64), character => character.charCodeAt(0));
    const cssColor = rgb => '#' + rgb.toString(16).padStart(6, '0');
    // The page says when the recording starts and ends, in seconds from
    // its first moment, and gives the colors: the default foreground and
    // background, then the 256 of the palette.
    const head = JSON.parse(root.querySelector('[data-th-head]').textContent);
    const theme = bytes(head.theme);
    const rgb = i => cssColor((theme[i] << 16) | (theme[i + 1] << 8) | theme[i + 2]);
    const palette = Array.from({length: 256}, (_, i) => rgb(6 + i * 3));
    const foreground = rgb(0);
    const background = rgb(3);
    root.style.setProperty('--terminal-bg', background);
    const duration = Math.max(0, head.to - head.from);
    // The screens (web/reader.js) and, when the page has them, the lines
    // (web/lines.js); `source` is the one that shows the current moment.
    let recording, lines, source, shown, elapsed = 0, last = null, playing = false;
    let animation = 0, scrub = 0;

    // A color is 0 for the default, 1 to 256 for the palette, and above
    // that a red, green and blue value plus 257.
    const colors = new Map();
    function color(value, defaultColor) {
        if (value === 0) return defaultColor;
        if (value <= 256) return palette[value - 1];
        let css = colors.get(value);
        if (!css) {
            if (colors.size > 4096) colors.clear();
            colors.set(value, css = cssColor(value - 257));
        }
        return css;
    }

    // Fonts on the viewer's system; the export embeds none. Text fonts come
    // first: Segoe UI Emoji also holds Latin letters and digits, so a text
    // font listed after it loses them to it. Characters that no text font
    // has fall through to the symbol and color emoji fonts.
    const fonts = '"Iosevka Term", "DejaVu Sans Mono", "Cascadia Mono", Consolas, Menlo, ' +
        '"Liberation Mono", "Noto Sans Mono", "Symbols Nerd Font Mono", "Noto Sans Symbols 2", ' +
        '"Noto Color Emoji", "Apple Color Emoji", "Segoe UI Emoji", monospace';
    ctx.font = '100px ' + fonts;
    const cellRatio = ctx.measureText('M').width / 120;

    // Box drawing U+2500-257F: four digits per character, the weight of its
    // line up, down, left and right (0 none, 1 light, 2 heavy, 3 double);
    // dashes for the diagonals, which the font draws.
    const boxWeights =
        '0011002211002200001100221100220000110022110022000101010202010202' +
        '0110012002100220100110022001200210101020201020201101110221011201' +
        '2201210212022202111011202110121022102120122022200111012101120122' +
        '0211022102120222101110211012102220112021201220221111112111121122' +
        '2111121122112121211212211212212212222221221222220011002211002200' +
        '0033330001030301030301300310033010033001300310303010303011033301' +
        '3303113033103330013303110333103330113033113333113333010101101010' +
        '1001------------001010000001010000202000000202000012120000212100';

    const fillOn = (c, x0, y0, x1, y1) => c.fillRect(x0, y0, x1 - x0, y1 - y0);
    const fill = (x0, y0, x1, y1) => ctx.fillRect(x0, y0, x1 - x0, y1 - y0);

    // Straight box lines in the cell at (x, y), w by h device pixels; s is
    // the light line's thickness. A light or heavy line ends at a double
    // line across it: at the near line of a double line that runs on, at
    // the far line of one that turns.
    function drawBox(c, weights, x, y, w, h, s) {
        const [up, down, left, right] = Array.from(weights, Number);
        const [U, D, L, R] = [up, down, left, right].map(weight => weight === 3);
        const cx = x + Math.floor((w - s) / 2), cy = y + Math.floor((h - s) / 2);
        const thickness = weight => weight === 2 ? 2 * s : s;
        const midX = weight => x + Math.floor((w - thickness(weight)) / 2);
        const midY = weight => y + Math.floor((h - thickness(weight)) / 2);
        const end = (opposite, a, b, near, far, centre) =>
            opposite || (!a && !b) ? centre : a && b ? near : far;
        if (up === 1 || up === 2)
            fillOn(c, midX(up), y, midX(up) + thickness(up), end(down, L, R, cy, cy + 2 * s, midY(up) + thickness(up)));
        if (down === 1 || down === 2)
            fillOn(c, midX(down), end(up, L, R, cy + s, cy - s, midY(down)), midX(down) + thickness(down), y + h);
        if (left === 1 || left === 2)
            fillOn(c, x, midY(left), end(right, U, D, cx, cx + 2 * s, midX(left) + thickness(left)), midY(left) + thickness(left));
        if (right === 1 || right === 2)
            fillOn(c, end(left, U, D, cx + s, cx - s, midX(right)), midY(right), x + w, midY(right) + thickness(right));
        if (U) {
            fillOn(c, cx - s, y, cx, L ? cy : R ? cy + 2 * s : cy + s);
            fillOn(c, cx + s, y, cx + 2 * s, R ? cy : L ? cy + 2 * s : cy + s);
        }
        if (D) {
            fillOn(c, cx - s, L ? cy + s : R ? cy - s : cy, cx, y + h);
            fillOn(c, cx + s, R ? cy + s : L ? cy - s : cy, cx + 2 * s, y + h);
        }
        if (L) {
            fillOn(c, x, cy - s, U ? cx : D ? cx + 2 * s : cx + s, cy);
            fillOn(c, x, cy + s, D ? cx : U ? cx + 2 * s : cx + s, cy + 2 * s);
        }
        if (R) {
            fillOn(c, U ? cx + s : D ? cx - s : cx, cy - s, x + w, cy);
            fillOn(c, D ? cx + s : U ? cx - s : cx, cy + s, x + w, cy + 2 * s);
        }
    }

    // Rounded corners U+256D-2570: a quarter circle from the middle of one
    // cell edge to the middle of the next, meeting the straight lines.
    function drawArc(c, code, x, y, w, h, s) {
        const right = code === 0x256D || code === 0x2570, down = code === 0x256D || code === 0x256E;
        const cx = x + Math.floor((w - s) / 2) + s / 2, cy = y + Math.floor((h - s) / 2) + s / 2;
        const ex = right ? x + w : x, ey = down ? y + h : y;
        c.beginPath();
        c.moveTo(cx, ey);
        c.arcTo(cx, cy, ex, cy, Math.min(Math.abs(ex - cx), Math.abs(ey - cy)));
        c.lineTo(ex, cy);
        c.lineWidth = s;
        c.strokeStyle = c.fillStyle;
        c.stroke();
    }

    // Block elements U+2580-259F: eighths, halves, shades, and quadrants.
    function drawBlock(c, code, x, y, w, h) {
        const midX = x + Math.round(w / 2), midY = y + Math.round(h / 2);
        if (code === 0x2580) fillOn(c, x, y, x + w, midY);
        else if (code <= 0x2588) fillOn(c, x, y + h - Math.round(h * (code - 0x2580) / 8), x + w, y + h);
        else if (code <= 0x258F) fillOn(c, x, y, x + Math.round(w * (0x2590 - code) / 8), y + h);
        else if (code === 0x2590) fillOn(c, midX, y, x + w, y + h);
        else if (code <= 0x2593) {
            const alpha = c.globalAlpha;
            c.globalAlpha = alpha * (code - 0x2590) / 4;
            fillOn(c, x, y, x + w, y + h);
            c.globalAlpha = alpha;
        } else if (code === 0x2594) fillOn(c, x, y, x + w, y + Math.max(1, Math.round(h / 8)));
        else if (code === 0x2595) fillOn(c, x + w - Math.max(1, Math.round(w / 8)), y, x + w, y + h);
        else {
            // quadrants U+2596-259F: upper left 8, upper right 4, lower left 2, lower right 1
            const quadrants = [2, 1, 8, 11, 9, 14, 13, 4, 6, 7][code - 0x2596];
            if (quadrants & 8) fillOn(c, x, y, midX, midY);
            if (quadrants & 4) fillOn(c, midX, y, x + w, midY);
            if (quadrants & 2) fillOn(c, x, midY, midX, y + h);
            if (quadrants & 1) fillOn(c, midX, midY, x + w, y + h);
        }
    }

    // Braille U+2800-28FF: dots 1-3 down the left, 4-6 down the right, then
    // 7 and 8 below them, each centred in a quarter of the cell's height.
    function drawBraille(c, dots, x, y, w, h) {
        const column = [0, 0, 0, 1, 1, 1, 0, 1], row = [0, 1, 2, 0, 1, 2, 3, 3];
        const radius = Math.max(0.75, w / 8);
        c.beginPath();
        for (let dot = 0; dot < 8; dot++) {
            if (!(dots & 1 << dot)) continue;
            const cx = x + (column[dot] + 0.5) * w / 2, cy = y + (row[dot] + 0.5) * h / 4;
            c.moveTo(cx + radius, cy);
            c.arc(cx, cy, radius, 0, 2 * Math.PI);
        }
        c.fill();
    }

    // Draws text as a shape filling its cells when it is one box-drawing,
    // block, or Braille character, so that lines and blocks in neighbouring
    // cells join: a font's glyphs stop short of the cell edges. False for
    // anything else, which the font draws.
    function drawShape(c, text, x, y, w, h, s) {
        if (text.length !== 1) return false;
        const code = text.charCodeAt(0);
        if (code >= 0x256D && code <= 0x2570) drawArc(c, code, x, y, w, h, s);
        else if (code >= 0x2500 && code <= 0x257F && boxWeights[(code - 0x2500) * 4] !== '-')
            drawBox(c, boxWeights.substr((code - 0x2500) * 4, 4), x, y, w, h, s);
        else if (code >= 0x2580 && code <= 0x259F) drawBlock(c, code, x, y, w, h);
        else if (code >= 0x2800 && code <= 0x28FF) drawBraille(c, code - 0x2800, x, y, w, h);
        else return false;
        return true;
    }

    // Color emoji are drawn with one fill color, the default foreground.
    // Their colors are the font's, not the cell's, and Chrome draws a color
    // emoji again for each new fill color: a screen of emoji in as many
    // colors took most of a second a frame. On a system without a color
    // emoji font they are drawn in the default foreground.
    const colorEmoji = /\p{Emoji_Presentation}|\uFE0F/u;

    // Draws the rows that changed since the last call, or every row.
    function draw(everything) {
        const f = source && source.f;
        if (!f) return;
        const {cols, rows} = f, layers = f.s[f.active], glyphs = source.glyphs;
        // Lines are drawn at the font size chosen; a screen scales to fit.
        const height = source === lines ? cellHeight() :
            Math.min(stage.clientHeight / rows, stage.clientWidth / (cols * cellRatio));
        if (!height) return;
        const width = height * cellRatio;
        const ratio = window.devicePixelRatio || 1;
        frame.style.width = cols * width + 'px';
        frame.style.height = rows * height + 'px';
        const pixelsWide = Math.max(1, Math.round(cols * width * ratio));
        const pixelsHigh = Math.max(1, Math.round(rows * height * ratio));
        let all = everything === true || source.all || shown !== f;
        if (canvas.width !== pixelsWide || canvas.height !== pixelsHigh) {
            canvas.width = pixelsWide;
            canvas.height = pixelsHigh;
            all = true;
        }
        shown = f;
        // Drawn in device pixels with every cell edge on a whole pixel, so
        // that neighbouring cells meet without a seam.
        const edgeX = column => Math.round(column * pixelsWide / cols);
        const edgeY = row => Math.round(row * pixelsHigh / rows);
        const line = Math.max(1, Math.round(pixelsHigh / rows / 16));
        const fontSize = pixelsHigh / rows / 1.2;
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.textBaseline = 'middle';
        ctx.textAlign = 'center';
        let font = '';
        for (let row = 0; row < rows; row++) {
            if (!all && !source.rows[row]) continue;
            source.rows[row] = 0;
            const y = edgeY(row), h = edgeY(row + 1) - y, first = row * cols;
            ctx.fillStyle = background;
            ctx.fillRect(0, y, pixelsWide, h);
            // Paint the row's backgrounds before its glyphs so a wide glyph
            // can draw across the cell after it.
            for (let column = 0; column < cols;) {
                const i = first + column, reverse = layers[3][i] & 16;
                const bg = reverse ? color(layers[1][i], foreground) : color(layers[2][i], background);
                let end = column + 1;
                while (end < cols && layers[2][first + end] === layers[2][i] && layers[1][first + end] === layers[1][i] &&
                    (layers[3][first + end] & 16) === reverse) end++;
                if (bg !== background) {
                    ctx.fillStyle = bg;
                    fill(edgeX(column), y, edgeX(end), y + h);
                }
                column = end;
            }
            for (let column = 0; column < cols; column++) {
                const i = first + column, attr = layers[3][i], flags = attr & 255, underline = attr >> 8 & 7;
                const text = glyphs[layers[0][i]];
                if (flags & 32 || (!text && !underline && !(flags & 192))) continue;
                const columns = Math.min(attr >> 12 & 3 || 1, cols - column);
                const x = edgeX(column), w = edgeX(column + columns) - x;
                const fg = flags & 16 ? color(layers[2][i], background) : color(layers[1][i], foreground);
                ctx.fillStyle = fg;
                ctx.globalAlpha = flags & 2 ? 0.6 : 1;
                if (text && text !== ' ' && !drawShape(ctx, text, x, y, w, h, line)) {
                    const next = `${flags & 4 ? 'italic ' : ''}${flags & 1 ? 'bold ' : ''}${fontSize}px ${fonts}`;
                    if (next !== font) ctx.font = font = next;
                    // Centred in its cells. An ASCII character is as wide as a
                    // cell (cellRatio); other text is squeezed to fit when wider.
                    // Why not squeeze all: a width limit makes every call
                    // measure its text first.
                    if (text.length === 1 && text < '\x7f') ctx.fillText(text, x + w / 2, y + h / 2);
                    else {
                        if (colorEmoji.test(text)) ctx.fillStyle = foreground;
                        ctx.fillText(text, x + w / 2, y + h / 2, w);
                        ctx.fillStyle = fg; // for the lines below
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
        ctx.globalAlpha = 1;
        source.all = false;
    }

    // The cursor's flags: 1 shown, 2 blinks, and in the next two bits its
    // shape: 0 a block, 1 an underline, 2 a bar.
    function drawCursor() {
        const {cols, rows, col, row, flags} = source.f, shape = flags >> 2;
        cursor.hidden = !(flags & 1) || col >= cols || row >= rows || (flags & 2 && elapsed % 1 >= 0.5);
        Object.assign(cursor.style, {
            left: 100 * col / cols + '%',
            top: (row + (shape === 1 ? 0.85 : 0)) * 100 / rows + '%',
            width: (shape === 2 ? 15 : 100) / cols + '%',
            height: (shape === 1 ? 15 : 100) / rows + '%',
        });
    }

    // Agent / split-screen mode state (web/agent.js + web/agent_view.js).
    const agent = typeof thAgent === 'function' ? thAgent() : null;
    const agentView = agent && typeof thAgentView === 'function'
        ? new (thAgentView())(root, {color, foreground, background, fonts, cellRatio, drawShape, colorEmoji})
        : null;
    const agentHist = agent ? new agent.AgentHistory() : null;
    const agentSplit = agent ? new agent.SplitTracker() : null;
    let agentUserSet = false, catchUpRaf = 0;

    function cancelCatchUp() {
        if (catchUpRaf) {
            cancelAnimationFrame(catchUpRaf);
            catchUpRaf = 0;
        }
        if (agentHist) agentHist.cancelCatchUp();
    }

    // While it plays, a beat's moves are spread across the beat's time, in
    // the order they were recorded. Paused, the screen is the whole beat.
    // A moment the archive holds as lines of text shows the lines. In Agent
    // mode, a screen with a detected chat-bar split shows reflowable
    // scrollback above an edge-to-edge scaled pinned footer.
    function update() {
        const place = lines ? lines.place(head.from + elapsed, recording ? recording.starts : []) :
            {lines: false, at: head.from + elapsed};
        source = place.lines ? lines : recording;
        const wantAgent = Boolean(agentHist && source === recording && (agentToggle.checked || !agentUserSet));
        if (wantAgent) {
            if (place.at < agentHist.lastTime) {
                cancelCatchUp();
                agentHist.capturing = false;
                source.show(place.at, playing);
                agentHist.trimToPos(source.cursorPos());
                agentHist.capturing = true;
            } else if (agentHist.catchingUp || agentHist.needsCatchUp(source, place.at)) {
                const res = agentHist.catchUpStep(source, place.at, 20, playing);
                if (!res.done) {
                    if (!catchUpRaf) catchUpRaf = requestAnimationFrame(() => {
                        catchUpRaf = 0;
                        try { update(); } catch (error) { fail(error); }
                    });
                    seek.value = elapsed;
                    time.value = elapsed.toFixed(2) + ' / ' + duration.toFixed(2) + ' s';
                    return;
                }
                source.show(place.at, playing);
            } else {
                agentHist.capturing = true;
                source.show(place.at, playing);
            }
        } else {
            cancelCatchUp();
            if (agentHist) agentHist.capturing = false;
            source.show(place.at, playing);
        }
        const layout = agentSplit && source === recording
            ? agentSplit.update(source.f, source.glyphs, place.at)
            : {active: false, topHeader: 0, splitY: 0, splitX: 0};
        if (layout.active && !agentUserSet && agentWrap.hidden) {
            agentToggle.checked = true;
        }
        if (layout.active) agentWrap.hidden = false;
        const useAgent = Boolean(agentView && layout.active && agentToggle.checked);
        sideWrap.hidden = !(useAgent && layout.splitX > 0);
        size.disabled = source !== lines && !useAgent;
        frame.hidden = useAgent;
        if (agentView) agentView.el.hidden = !useAgent;
        if (useAgent) {
            const visible = agentHist.update(place.at, source.f, source.glyphs, layout, source.cursorPos());
            agentView.render(source.f, source.glyphs, layout, agentHist, visible,
                sideToggle.checked, size.value, elapsed, agent.extractRow);
        } else {
            draw();
            drawCursor();
        }
        seek.value = elapsed;
        time.value = elapsed.toFixed(2) + ' / ' + duration.toFixed(2) + ' s';
    }

    function stop() {
        playing = false;
        cancelAnimationFrame(animation);
        button.textContent = 'Play';
    }

    function fail(error) {
        stop();
        seek.disabled = speed.disabled = button.disabled = size.disabled = true;
        status.hidden = false;
        status.textContent = 'Could not play this recording.';
        console.error(error);
    }

    function tick(now) {
        try {
            // A frame's time is when the frame began, which can be earlier
            // than the click that started playback, so the first frame sets
            // the clock.
            const rate = Number(speed.value);
            elapsed = Math.max(0, Math.min(duration, elapsed + (now - (last ?? now)) / 1000 * rate));
            last = now;
            update();
            if (rate > 0 ? elapsed === duration : elapsed === 0) {
                stop();
                update(); // the whole of the last beat
            }
            if (playing) animation = requestAnimationFrame(tick);
        } catch (error) {
            fail(error);
        }
    }

    button.onclick = () => {
        if (playing) {
            stop();
            return;
        }
        if (elapsed === duration && Number(speed.value) > 0) elapsed = 0;
        if (elapsed === 0 && Number(speed.value) < 0) elapsed = duration;
        last = null;
        playing = true;
        button.textContent = 'Pause';
        animation = requestAnimationFrame(tick);
    };
    // One seek a display frame, to where the slider is then: a drag sends
    // input events faster than a frame of a busy recording can be drawn.
    seek.oninput = () => {
        stop();
        elapsed = Number(seek.value);
        if (!scrub) scrub = requestAnimationFrame(() => {
            scrub = 0;
            try { update(); } catch (error) { fail(error); }
        });
    };
    // Lines fill the player edge to edge: as many columns and rows of the
    // font size chosen as fit, laid out again when the player or the font
    // size changes. Screens keep their own size. The font size is read
    // from the menu, which a browser may restore when the page reloads.
    function cellHeight() {
        return (Number(size.value) || 14) * 1.2;
    }
    function resize() {
        if (!lines) return;
        const height = cellHeight(), width = height * cellRatio;
        const cols = Math.max(1, Math.floor(stage.clientWidth / width));
        const rows = Math.max(1, Math.floor(stage.clientHeight / height));
        if (lines.cols !== cols || lines.height !== rows) lines.resize(cols, rows);
    }
    size.onchange = () => {
        resize();
        try { update(); } catch (error) { fail(error); }
    };
    agentToggle.onchange = () => {
        agentUserSet = true;
        cancelCatchUp();
        if (agentToggle.checked) {
            if (agentHist) agentHist.reset();
            if (agentView) agentView.reset();
        } else if (agentView) {
            draw(true);
        }
        try { update(); } catch (error) { fail(error); }
    };
    sideToggle.onchange = () => {
        try { update(); } catch (error) { fail(error); }
    };
    new ResizeObserver(() => {
        if (!lines) {
            try { update(); } catch (error) { fail(error); }
            return;
        }
        resize();
        try { update(); } catch (error) { fail(error); }
    }).observe(stage);
    root.tabIndex = 0;
    root.onkeydown = event => {
        if (event.target !== root && event.target !== document.body) return;
        const step = {ArrowLeft: -0.0625, ArrowRight: 0.0625}[event.key];
        if (event.key === ' ') button.click();
        else if (step) {
            stop();
            elapsed = Math.max(0, Math.min(duration, (Math.round(elapsed / 0.0625) * 0.0625) + step));
            try { update(); } catch (error) { fail(error); }
        } else return;
        event.preventDefault();
    };

    try {
        // One block of the page for each chunk, read when it is played.
        const blocks = new Map();
        for (const block of root.querySelectorAll('[data-th-chunk]')) blocks.set(Number(block.dataset.thChunk), block);
        const Recording = thRecording(fzstd.decompress);
        if (blocks.size) {
            recording = new Recording([...blocks.keys()].sort((a, b) => a - b), start => bytes(blocks.get(start).textContent));
            if (agentHist) agentHist.attach(recording);
        }
        const block = root.querySelector('[data-th-lines]');
        if (block) {
            const raw = bytes(block.textContent);
            lines = new (thLines())(block.dataset.thLines === 'zstd' ? fzstd.decompress(raw) : raw);
            resize();
        }
        if (!recording && !lines) throw new Error('the page holds no recording');
        seek.max = duration;
        update();
        status.hidden = true;
        seek.disabled = speed.disabled = button.disabled = duration === 0;
    } catch (error) {
        fail(error);
    }
})();
