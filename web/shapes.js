// Draws box-drawing, block-element, and Braille characters as crisp vector
// shapes so neighbouring cells meet without font gaps.
function thShapes(ctx) {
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
    return function drawShape(text, x, y, w, h, s) {
        if (text.length !== 1) return false;
        const code = text.charCodeAt(0);
        if (code >= 0x256D && code <= 0x2570) drawArc(code, x, y, w, h, s);
        else if (code >= 0x2500 && code <= 0x257F && boxWeights[(code - 0x2500) * 4] !== '-')
            drawBox(boxWeights.substr((code - 0x2500) * 4, 4), x, y, w, h, s);
        else if (code >= 0x2580 && code <= 0x259F) drawBlock(code, x, y, w, h);
        else if (code >= 0x2800 && code <= 0x28FF) drawBraille(code - 0x2800, x, y, w, h);
        else return false;
        return true;
    };
}
