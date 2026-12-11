// Draws a recording that web/reader.js reads, and gives it controls.
// The page holds the recording beside this script: see src/rec/html.rs.
(() => {
    'use strict';
    const root = document.currentScript.parentElement;
    const selectors = ['figure', '[data-frame]', 'canvas', '[data-cursor]', '[data-playback]',
        '[data-speed] select', '[data-scrub]', '[data-time]', '[role=status]', '[data-size] select',
        '[data-crt] input', '[data-jog]', '[data-jog-speed]'];
    const [stage, frame, canvas, cursor, button, speed, seek, time, status, size, crtBox, jogSlider, jogSpeed] =
        selectors.map(selector => root.querySelector(selector));
    const ctx = canvas.getContext('2d');
    // The CRT look (web/crt.js), when the browser has WebGL. A browser may
    // restore the box's tick when the page reloads.
    const crt = thCrt(frame, canvas);
    crtBox.disabled = !crt;
    if (!crt) crtBox.checked = false;
    if (crt) crtBox.onchange = () => {
        crt.set(crtBox.checked);
        if (source) drawCursor();
    };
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
    const loopPlayback = Boolean(head.loop);
    const autoplay = Boolean(head.autoplay);
    const mouseReporting = root.dataset.bmxMouseReporting === 'on';
    const agentHarness = root.dataset.bmxAgentHarness === 'yes';
    stage.addEventListener('wheel', event => {
        if (mouseReporting || source !== lines || !duration) return;
        const delta = Math.sign(event.deltaY) * (agentHarness ? 0.125 : 0.0625);
        if (!delta) return;
        stop();
        elapsed = Math.max(0, Math.min(duration, elapsed + delta));
        try { update(); } catch (error) { fail(error); }
        event.preventDefault();
    }, {passive: false});
    // The screens (web/reader.js) and, when the page has them, the lines
    // (web/lines.js); `source` is the one that shows the current moment.
    let recording, lines, source, shown, elapsed = 0, last = null, playing = false;
    let animation = 0, scrub = 0, lastFitCols = 0;
    const jog = thJog(jogSlider, jogSpeed, speed, (rate, fromJog) => {
        if (rate === 0) {
            if (playing) stop();
            return;
        }
        if (fromJog && !playing && duration > 0) start();
    });
    const initialSpeed = typeof head.speed === 'number' && Number.isFinite(head.speed) ? head.speed : 1;
    jog.setRate(initialSpeed, false);
    if (head.font === 0 || head.font === 'fit') {
        size.value = 'fit';
    } else if (typeof head.font === 'number' && head.font >= 8 && head.font <= 128) {
        const key = String(Math.round(head.font));
        if (![...size.options].some(o => o.value === key)) {
            const opt = document.createElement('option');
            opt.value = key;
            opt.textContent = key;
            size.appendChild(opt);
        }
        size.value = key;
    }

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

    const fill = (x0, y0, x1, y1) => ctx.fillRect(x0, y0, x1 - x0, y1 - y0);

    // Straight box lines in the cell at (x, y), w by h device pixels; s is
    // the light line's thickness. A light or heavy line ends at a double
    // line across it: at the near line of a double line that runs on, at
    // the far line of one that turns.
    function drawBox(weights, x, y, w, h, s) {
        const [up, down, left, right] = Array.from(weights, Number);
        const [U, D, L, R] = [up, down, left, right].map(weight => weight === 3);
        const cx = x + Math.floor((w - s) / 2), cy = y + Math.floor((h - s) / 2);
        const thickness = weight => weight === 2 ? 2 * s : s;
        const midX = weight => x + Math.floor((w - thickness(weight)) / 2);
        const midY = weight => y + Math.floor((h - thickness(weight)) / 2);
        const end = (opposite, a, b, near, far, centre) =>
            opposite || (!a && !b) ? centre : a && b ? near : far;
        if (up === 1 || up === 2)
            fill(midX(up), y, midX(up) + thickness(up), end(down, L, R, cy, cy + 2 * s, midY(up) + thickness(up)));
        if (down === 1 || down === 2)
            fill(midX(down), end(up, L, R, cy + s, cy - s, midY(down)), midX(down) + thickness(down), y + h);
        if (left === 1 || left === 2)
            fill(x, midY(left), end(right, U, D, cx, cx + 2 * s, midX(left) + thickness(left)), midY(left) + thickness(left));
        if (right === 1 || right === 2)
            fill(end(left, U, D, cx + s, cx - s, midX(right)), midY(right), x + w, midY(right) + thickness(right));
        if (U) {
            fill(cx - s, y, cx, L ? cy : R ? cy + 2 * s : cy + s);
            fill(cx + s, y, cx + 2 * s, R ? cy : L ? cy + 2 * s : cy + s);
        }
        if (D) {
            fill(cx - s, L ? cy + s : R ? cy - s : cy, cx, y + h);
            fill(cx + s, R ? cy + s : L ? cy - s : cy, cx + 2 * s, y + h);
        }
        if (L) {
            fill(x, cy - s, U ? cx : D ? cx + 2 * s : cx + s, cy);
            fill(x, cy + s, D ? cx : U ? cx + 2 * s : cx + s, cy + 2 * s);
        }
        if (R) {
            fill(U ? cx + s : D ? cx - s : cx, cy - s, x + w, cy);
            fill(D ? cx + s : U ? cx - s : cx, cy + s, x + w, cy + 2 * s);
        }
    }

    // Rounded corners U+256D-2570: a quarter circle from the middle of one
    // cell edge to the middle of the next, meeting the straight lines.
    function drawArc(code, x, y, w, h, s) {
        const right = code === 0x256D || code === 0x2570, down = code === 0x256D || code === 0x256E;
        const cx = x + Math.floor((w - s) / 2) + s / 2, cy = y + Math.floor((h - s) / 2) + s / 2;
        const ex = right ? x + w : x, ey = down ? y + h : y;
        ctx.beginPath();
        ctx.moveTo(cx, ey);
        ctx.arcTo(cx, cy, ex, cy, Math.min(Math.abs(ex - cx), Math.abs(ey - cy)));
        ctx.lineTo(ex, cy);
        ctx.lineWidth = s;
        ctx.strokeStyle = ctx.fillStyle;
        ctx.stroke();
    }

    // Block elements U+2580-259F: eighths, halves, shades, and quadrants.
    function drawBlock(code, x, y, w, h) {
        const midX = x + Math.round(w / 2), midY = y + Math.round(h / 2);
        if (code === 0x2580) fill(x, y, x + w, midY);
        else if (code <= 0x2588) fill(x, y + h - Math.round(h * (code - 0x2580) / 8), x + w, y + h);
        else if (code <= 0x258F) fill(x, y, x + Math.round(w * (0x2590 - code) / 8), y + h);
        else if (code === 0x2590) fill(midX, y, x + w, y + h);
        else if (code <= 0x2593) {
            const alpha = ctx.globalAlpha;
            ctx.globalAlpha = alpha * (code - 0x2590) / 4;
            fill(x, y, x + w, y + h);
            ctx.globalAlpha = alpha;
        } else if (code === 0x2594) fill(x, y, x + w, y + Math.max(1, Math.round(h / 8)));
        else if (code === 0x2595) fill(x + w - Math.max(1, Math.round(w / 8)), y, x + w, y + h);
        else {
            // quadrants U+2596-259F: upper left 8, upper right 4, lower left 2, lower right 1
            const quadrants = [2, 1, 8, 11, 9, 14, 13, 4, 6, 7][code - 0x2596];
            if (quadrants & 8) fill(x, y, midX, midY);
            if (quadrants & 4) fill(midX, y, x + w, midY);
            if (quadrants & 2) fill(x, midY, midX, y + h);
            if (quadrants & 1) fill(midX, midY, x + w, y + h);
        }
    }

    // Braille U+2800-28FF: dots 1-3 down the left, 4-6 down the right, then
    // 7 and 8 below them, each centred in a quarter of the cell's height.
    function drawBraille(dots, x, y, w, h) {
        const column = [0, 0, 0, 1, 1, 1, 0, 1], row = [0, 1, 2, 0, 1, 2, 3, 3];
        const radius = Math.max(0.75, w / 8);
        ctx.beginPath();
        for (let dot = 0; dot < 8; dot++) {
            if (!(dots & 1 << dot)) continue;
            const cx = x + (column[dot] + 0.5) * w / 2, cy = y + (row[dot] + 0.5) * h / 4;
            ctx.moveTo(cx + radius, cy);
            ctx.arc(cx, cy, radius, 0, 2 * Math.PI);
        }
        ctx.fill();
    }

    // Draws text as a shape filling its cells when it is one box-drawing,
    // block, or Braille character, so that lines and blocks in neighbouring
    // cells join: a font's glyphs stop short of the cell edges. False for
    // anything else, which the font draws.
    function drawShape(text, x, y, w, h, s) {
        if (text.length !== 1) return false;
        const code = text.charCodeAt(0);
        if (code >= 0x256D && code <= 0x2570) drawArc(code, x, y, w, h, s);
        else if (code >= 0x2500 && code <= 0x257F && boxWeights[(code - 0x2500) * 4] !== '-')
            drawBox(boxWeights.substr((code - 0x2500) * 4, 4), x, y, w, h, s);
        else if (code >= 0x2580 && code <= 0x259F) drawBlock(code, x, y, w, h);
        else if (code >= 0x2800 && code <= 0x28FF) drawBraille(code - 0x2800, x, y, w, h);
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
            // Opaque, whatever the last glyph drawn: a faint glyph's alpha
            // left here would paint this row over the old one at 0.6, and
            // the old text would show through it.
            ctx.globalAlpha = 1;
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
                if (text && text !== ' ' && !drawShape(text, x, y, w, h, line)) {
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
        if (!source || !source.f) return;
        const {cols, rows, col, row, flags} = source.f, shape = flags >> 2;
        cursor.hidden = !(flags & 1) || col >= cols || row >= rows || (flags & 2 && elapsed % 1 >= 0.5);
        const left = col / cols, top = (row + (shape === 1 ? 0.85 : 0)) / rows;
        const width = (shape === 2 ? 0.15 : 1) / cols, height = (shape === 1 ? 0.15 : 1) / rows;
        Object.assign(cursor.style, {
            left: 100 * left + '%', top: 100 * top + '%', width: 100 * width + '%', height: 100 * height + '%',
        });
        // With the CRT look the tube draws the cursor, so that it bends with the text.
        if (crt) crt.draw([left, top, left + width, top + height], !cursor.hidden);
    }

    // While it plays, a beat's moves are spread across the beat's time, in
    // the order they were recorded. Paused, the screen is the whole beat.
    // A moment the archive holds as lines of text shows the lines. The
    // font size applies to lines only: on a screen, which keeps its own
    // terminal size and scales to fit, it is greyed out and keeps its choice.
    function update() {
        const place = lines ? lines.place(head.from + elapsed, recording ? recording.starts : []) :
            {lines: false, at: head.from + elapsed};
        source = place.lines ? lines : recording;
        size.disabled = source !== lines;
        if (source === lines && size.value === 'fit' && fitCols() !== lastFitCols) resize();
        source.show(place.at, playing);
        draw();
        drawCursor();
        seek.value = elapsed;
        time.value = elapsed.toFixed(2) + ' / ' + duration.toFixed(2) + ' s';
    }

    function start() {
        const rate = jog.rate();
        if (rate === 0 || duration === 0) return;
        if (elapsed === duration && rate > 0) elapsed = 0;
        if (elapsed === 0 && rate < 0) elapsed = duration;
        last = null;
        playing = true;
        button.textContent = 'Pause';
        animation = requestAnimationFrame(tick);
    }

    function stop() {
        playing = false;
        cancelAnimationFrame(animation);
        button.textContent = 'Play';
    }

    function fail(error) {
        stop();
        seek.disabled = speed.disabled = button.disabled = size.disabled = true;
        jog.setDisabled(true);
        status.hidden = false;
        status.textContent = 'Could not play this recording.';
        console.error(error);
    }

    function tick(now) {
        try {
            // A frame's time is when the frame began, which can be earlier
            // than the click that started playback, so the first frame sets
            // the clock.
            const rate = jog.rate();
            if (rate === 0) {
                stop();
                return;
            }
            elapsed = Math.max(0, Math.min(duration, elapsed + (now - (last ?? now)) / 1000 * rate));
            last = now;
            update();
            if (rate > 0 ? elapsed === duration : elapsed === 0) {
                if (loopPlayback && duration > 0) {
                    elapsed = rate > 0 ? 0 : duration;
                    last = now;
                } else {
                    stop();
                    update(); // the whole of the last beat
                }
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
        if (jog.rate() === 0) jog.setRate(1, false);
        start();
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
    // Columns for Fit at the current playback time: the page's width table
    // first, else the screen chunks' width without seeking, else widest line.
    function fitCols() {
        const at = head.from + elapsed;
        if (head.widths && head.widths.length) {
            let w = head.widths[0][1];
            for (const [t, cols] of head.widths) if (t <= at) w = cols;
            if (w > 0) return w;
        }
        const w = recording ? recording.width(at) : 0;
        return w > 0 ? w : (lines ? lines.maxWidth() : 80);
    }
    // Lines fill the player edge to edge: as many columns and rows of the
    // font size chosen as fit, laid out again when the player or the font
    // size changes. Screens keep their own size. The font size is read
    // from the menu, which a browser may restore when the page reloads.
    // Fixed sizes stay fixed; Fit fits the recording's width within 8..128 px.
    function cellHeight() {
        if (size.value !== 'fit') return Number(size.value) * 1.2;
        const cols = fitCols();
        const fit = stage.clientWidth ? stage.clientWidth / (cols * cellRatio) : 14 * 1.2;
        return Math.max(8 * 1.2, Math.min(128 * 1.2, fit, stage.clientHeight || fit));
    }
    function resize() {
        const fit = size.value === 'fit' ? fitCols() : 0;
        lastFitCols = fit;
        const height = cellHeight(), width = height * cellRatio;
        const cols = fit
            ? Math.max(1, Math.min(fit, Math.floor(stage.clientWidth / width + 1e-6)))
            : Math.max(1, Math.floor(stage.clientWidth / width));
        const rows = Math.max(1, Math.floor(stage.clientHeight / height));
        if (lines.cols !== cols || lines.height !== rows) lines.resize(cols, rows);
    }
    size.onchange = () => {
        resize();
        try { update(); } catch (error) { fail(error); }
    };
    new ResizeObserver(() => {
        if (!lines) {
            draw(true);
            drawCursor();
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
        if (blocks.size) recording = new Recording([...blocks.keys()].sort((a, b) => a - b), start => bytes(blocks.get(start).textContent));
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
        jog.setDisabled(duration === 0);
        if (crt && crtBox.checked) crtBox.onchange();
        if (autoplay && duration > 0 && jog.rate() !== 0) start();
    } catch (error) {
        fail(error);
    }
})();
