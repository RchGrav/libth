// One side drawing per case. Project the whole front (including both canvases)
// and the visible side about their shared seam. Dimensions use a 1000-unit face.
const cases = new Map();
function thMonitor(root, stage, frame, resize) {
    const $ = (s) => root.querySelector(s);
    const body = document.createElement('div');
    const shadow = document.createElement('div');
    const glass = document.createElement('div');
    body.dataset.case = shadow.dataset.shadow = glass.dataset.glass = '';
    stage.prepend(shadow, body);
    let model,
        yaw = 0,
        zoom = 0,
        front,
        side,
        foot,
        pose,
        lastKey;
    const names = [...cases.keys()];
    let selected = names[0];
    const id = 'th' + Math.random().toString(36).slice(2);
    const gradient = (name, colors, horizontal = false) =>
        `<linearGradient id="${id + name}" x2="${+horizontal}" y2="${+!horizontal}">` +
        colors
            .split(' ')
            .map((v, i, a) => `<stop offset="${i / (a.length - 1)}" stop-color="#${v}"/>`)
            .join('') +
        '</linearGradient>';
    const paint = (c) => (c.startsWith('#') ? c : `url(#${id + c})`);
    const path = (d, c, stroke = 'none', w = 1) =>
        `<path d="${d}" fill="${c ? paint(c) : 'none'}" stroke="${stroke}" stroke-width="${w}"/>`;
    const rect = (x, y, w, h, r, c, s = 'none', n = 1) =>
        `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="${paint(c)}" stroke="${s}" stroke-width="${n}"/>`;
    const repeat = (n, fn) => Array.from({ length: n }, (_, i) => fn(i)).join('');
    const light = (x, y) =>
        `<circle data-led cx="${x}" cy="${y}" r="4" fill="#cffa72" stroke="#51613b" style="filter:drop-shadow(0 0 5px #c6ff56)"/>`;
    const key = (x, y, w, h, r = 4) =>
        rect(x - 1, y - 1, w + 2, h + 3, r + 1, '#302d2a', '#fff7') + rect(x, y, w, h, r, 'key');
    const vents = (x, y, n, h, step = 10) =>
        repeat(n, (i) => rect(x + i * step, y, step * 0.48, h, 2, '#151619', '#fff3', 1.3));
    const svg = (w, h, s) => `<svg aria-hidden="true" viewBox="0 0 ${w} ${h}" width="100%" height="100%">${s}</svg>`;
    const tools = { path, rect, repeat, light, key, vents };
    function show(name, profile, power) {
        const powered = power > 0.01,
            key = [name, profile, powered].join();
        if (key === lastKey) return;
        lastKey = key;
        pose = null;
        model = cases.get(name);
        const spec = model && thMonitorSvg.lookup(profile);
        if (spec) {
            const [vx, vy, width, height] = spec.viewBox,
                [x, y, w, h] = spec.screen,
                k = 1000 / width;
            model = {
                ...model,
                x: (x - vx) * k,
                y: (y - vy) * k,
                w: w * k,
                h: h * k,
                height: height * k,
                r: 0,
                depth: 0,
            };
        }
        root.toggleAttribute('data-housing', !!model);
        shadow.hidden = body.hidden = !model;
        if (!model) {
            stage.prepend(frame);
            body.replaceChildren();
            return;
        }
        const { height: h, depth: d, x, y, w, h: gh, r, palette: p } = model;
        const defs =
            gradient('shell', p[0]) +
            gradient('wall', p[1], true) +
            gradient('key', p[2]) +
            gradient('rim', model.rim || '393833 726e65 b4b0a5 fbf7ee') +
            gradient('lip', '0c0c0c 212123 353638') +
            gradient('dial', '85847e fbfaf7 99988f 50504c', true);
        // A shallow bow across the long edges of the molded aperture.
        function outline(pad) {
            const l = x - pad,
                t = y - pad,
                b = y + gh + pad,
                a = x + w + pad,
                k = r + pad,
                bend = model.bow;
            return `M${l + k} ${t} Q500 ${t - bend} ${a - k} ${t} Q${a} ${t} ${a} ${t + k}
                Q${a + bend * 0.45} ${t + gh / 2} ${a} ${b - k} Q${a} ${b} ${a - k} ${b}
                Q500 ${b + bend} ${l + k} ${b} Q${l} ${b} ${l} ${b - k}
                Q${l - bend * 0.45} ${t + gh / 2} ${l} ${t + k} Q${l} ${t} ${l + k} ${t}Z`;
        }
        const face = spec
            ? '<svg width="1000" height="' +
              h +
              '" viewBox="' +
              spec.viewBox.join(' ') +
              '">' +
              (spec.render ? spec.render({ profile, powered, prefix: id }) : spec.svg) +
              '</svg>'
            : model.front(tools, profile) +
              path(outline(model.bevel + 2), 'rim', '#fff5', 2) +
              path(outline(model.bevel), 'rim', '#24231f88', 2) +
              path(outline(5), 'lip', '#090a0b', 2) +
              path(outline(1), '#080a0c');
        body.innerHTML =
            '<div>' + svg(1000, h, '<defs>' + defs + '</defs>' + face) + '</div>' + svg(d, h, model.side(tools));
        body.toggleAttribute('data-off', !powered);
        front = body.firstChild;
        side = body.lastChild;
        foot = null;
        if (model.foot && !spec) {
            body.insertAdjacentHTML('beforeend', svg(d, h, model.foot(tools)));
            foot = body.lastChild;
        }
        front.append(glass);
        glass.append(frame);
        Object.assign(glass.style, {
            left: x / 10 + '%',
            top: (100 * y) / h + '%',
            width: w / 10 + '%',
            height: (100 * gh) / h + '%',
            borderRadius: `${(100 * r) / w}% / ${(100 * r) / gh}%`,
        });
        place();
    }
    function place() {
        if (!model) return;
        const signature = [stage.clientWidth, stage.clientHeight, zoom, yaw].join();
        if (pose?.signature === signature) return pose;
        const { height: h, depth: d, w, h: gh, y } = model;
        const a = (Math.abs(yaw) * Math.PI) / 180,
            s = Math.sin(a),
            c = Math.cos(a);
        const dist = 3500,
            near = dist / (dist - 500 * s),
            far = dist / (dist + 500 * s);
        const edge = 500 * c * near,
            back = ((500 * c + d * s) * dist) / (dist + 500 * s + d * c);
        const left = Math.max(edge, back);
        const fit = 0.935 * Math.min(stage.clientWidth / (left + 500 * c * far), stage.clientHeight / (h * near));
        const close = 0.985 * Math.min(stage.clientWidth / (w * c * near), stage.clientHeight / (gh * near));
        const scale = fit + (close - fit) * zoom;
        const dx = Math.sign(yaw) * (left - 500 * c * far) * 0.5 * (1 - zoom);
        const dy = (h / 2 - y - gh / 2) * zoom;
        Object.assign(body.style, {
            width: scale * 1000 + 'px',
            height: scale * h + 'px',
            transform: `translate(-50%,-50%) translate(${dx * scale}px,${dy * scale}px) perspective(${dist * scale}px) rotateY(${yaw}deg)`,
        });
        Object.assign(side.style, { width: d / 10 + '%', left: yaw > 0 ? '0' : '100%', transform: 'rotateY(90deg)' });
        side.style.visibility = back > edge ? 'visible' : 'hidden';
        if (foot)
            Object.assign(foot.style, {
                width: d / 10 + '%',
                left: (yaw > 0 ? model.inset : 100 - model.inset) + '%',
                visibility: side.style.visibility,
                transform: 'rotateY(90deg)',
            });
        Object.assign(shadow.style, {
            width: (left + 500 * c * far) * scale + 'px',
            top: `calc(50% + ${scale * (h * 0.48 + dy)}px)`,
        });
        // Zoom changes magnification, never the line wrapping of the recording.
        return (pose = {
            signature,
            width: w * scale,
            height: gh * scale,
            fitW: w * fit,
            fitH: gh * fit,
            perspective: (Math.sign(yaw) * w * 0.5 * s) / dist,
        });
    }
    let anim;
    function camera(z, a, duration = 0) {
        cancelAnimationFrame(anim);
        anim = 0;
        if (duration > 0 && Number.isFinite(duration) && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
            const start = performance.now(),
                z0 = zoom,
                a0 = yaw;
            const dz = Number.isFinite(z) ? Math.min(1, Math.max(0, z)) - z0 : 0;
            const da = Number.isFinite(a) ? Math.min(42, Math.max(-42, a)) - a0 : 0;
            const step = (now) => {
                const t = Math.min(1, Math.max(0, (now - start) / 1000 / duration)),
                    u = t * t * (3 - 2 * t);
                zoom = z0 + u * dz;
                yaw = a0 + u * da;
                if (t === 1) return camera(zoom, yaw);
                // Reuse the current raster during motion. Allocate once at rest.
                place();
                anim = requestAnimationFrame(step);
            };
            anim = requestAnimationFrame(step);
            return;
        }
        if (Number.isFinite(z)) zoom = Math.max(0, Math.min(1, z));
        if (Number.isFinite(a)) yaw = Math.max(-42, Math.min(42, a));
        $('[data-angle]').value = yaw;
        $('[data-zoom]').value = zoom;
        resize();
    }
    let drag;
    stage.addEventListener('pointerdown', (e) => {
        if (root.dataset.live || !model || e.button || root.hasAttribute('data-search') || !body.contains(e.target))
            return;
        drag = [e.clientX, yaw];
    });
    stage.addEventListener('pointermove', (e) => {
        if (!drag || !(e.buttons & 1)) return;
        if (!stage.hasPointerCapture(e.pointerId)) {
            if (Math.abs(e.clientX - drag[0]) < 5) return;
            stage.setPointerCapture(e.pointerId);
        }
        camera(zoom, drag[1] + (100 * (e.clientX - drag[0])) / stage.clientWidth);
    });
    stage.onpointerup =
        stage.onpointercancel =
        stage.onlostpointercapture =
            () => {
                drag = null;
            };
    $('[data-angle]').oninput = (e) => camera(zoom, +e.target.value);
    $('[data-zoom]').oninput = (e) => camera(+e.target.value, yaw);
    $('[data-home]').onclick = () => camera(0, 0, 0.36);
    $('[data-fit]').onclick = () => camera(1, 0, 0.36);
    function unproject(u, v) {
        const k = pose?.perspective || 0,
            t = (u * (1 - k)) / (1 + k - 2 * k * u);
        return [t, 0.5 + ((v - 0.5) * (1 + k * (2 * t - 1))) / (1 - Math.abs(k))];
    }
    function layout(sw, sh, aspect, on, housing, profile, power = 1) {
        const useBody = on && housing && aspect !== 'fit-browser';
        show(useBody ? selected : null, profile, power);
        if (useBody) {
            const b = place();
            if (anim && b && frame.style.width)
                return { ...b, width: parseFloat(frame.style.width), height: parseFloat(frame.style.height) };
            return b;
        }
        const ratio = aspect === '16:9' ? 16 / 9 : 4 / 3,
            fixed = on && aspect !== 'fit-browser';
        const width = fixed ? Math.min(sw, sh * ratio) : sw,
            height = fixed ? width / ratio : sh;
        return { width, height, fitW: width, fitH: height };
    }
    return {
        camera,
        layout,
        unproject,
        names,
        select(name) {
            if (cases.has(name)) selected = name;
        },
        invalidate() {
            lastKey = null;
        },
        get view() {
            return selected;
        },
        get zoom() {
            return zoom;
        },
        get yaw() {
            return yaw;
        },
    };
}

// Keep the case and the original 2D canvas when WebGL is unavailable.
function thGlass(frame) {
    let params = thCrtProfiles.resolveProfile('classic'),
        on = false;
    return {
        get on() {
            return on;
        },
        getParams: () => ({ ...params }),
        setParams: (p) => {
            params = { ...params, ...p };
        },
        set(v) {
            on = v;
            frame.toggleAttribute('data-fallback', v);
        },
        screenUv: (x, y) => [x, y],
        setExternalHousing() {},
        draw() {},
        needsContinuousRender: () => false,
    };
}
