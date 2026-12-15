// Scalable 4:3 retro SVG monitor housings and drop-in custom SVG registry for web/player.js.
//
// Custom 4:3 SVG Spec (for drop-in artwork via THPlayer.registerMonitorSvg(profileId, spec)):
//   - Default viewBox: [0, 0, 960, 760]
//   - Default 4:3 screen cutout: [80, 54, 800, 600] (exact 4:3 aspect; transparent center!)
//   - Or pass { viewBox: [0, 0, W, H], screen: [sx, sy, sw, sh], svg: "<svg inner markup>" }
//     where sw / sh === 4 / 3.
(function (g) {
    'use strict';

    let uidSeq = 0;
    const customRegistry = Object.create(null);

    function rrPath(x, y, w, h, r) {
        const rx = Math.max(0, Math.min(r, w / 2, h / 2));
        return `M${x + rx},${y}h${w - 2 * rx}a${rx},${rx} 0 0 1 ${rx},${rx}v${h - 2 * rx}` +
            `a${rx},${rx} 0 0 1 -${rx},${rx}h-${w - 2 * rx}a${rx},${rx} 0 0 1 -${rx},-${rx}` +
            `v-${h - 2 * rx}a${rx},${rx} 0 0 1 ${rx},-${rx}Z`;
    }

    function vents(x0, y, count, step, w, h, fill) {
        let out = '';
        for (let i = 0; i < count; i++) {
            out += `<rect x="${x0 + i * step}" y="${y}" width="${w}" height="${h}" rx="${h / 2}" fill="${fill}"/>`;
        }
        return out;
    }

    const THEMES = {
        'ibm-3278': {
            family: 'mainframe', viewBox: [0, 0, 980, 790], screen: [90, 62, 800, 600],
            shellHi: '#b9b2a2', shellMid: '#9a9383', shellLo: '#706a5d',
            hoodHi: '#23262b', hoodLo: '#101215', well: '#07080a',
            led: '#35ff6a', badge: '3278', stripe: '#2ee660', outerR: 26, innerR: 20,
        },
        'ibm-3279': {
            family: 'mainframe', viewBox: [0, 0, 980, 790], screen: [90, 62, 800, 600],
            shellHi: '#bcb5a5', shellMid: '#9d9686', shellLo: '#726c5f',
            hoodHi: '#23262b', hoodLo: '#101215', well: '#07080a',
            led: '#38f26d', badge: '3279', stripe: 'rgb', outerR: 26, innerR: 20,
        },
        green: {
            family: 'terminal', viewBox: [0, 0, 960, 770], screen: [80, 56, 800, 600],
            shellHi: '#42464d', shellMid: '#303339', shellLo: '#1e2024',
            hoodHi: '#1c1e22', hoodLo: '#0e1013', well: '#060708',
            led: '#33ff66', accent: '#28cc52', outerR: 32, innerR: 22,
        },
        amber: {
            family: 'terminal', viewBox: [0, 0, 960, 770], screen: [80, 56, 800, 600],
            shellHi: '#46423d', shellMid: '#33302c', shellLo: '#201e1b',
            hoodHi: '#1e1c1a', hoodLo: '#100f0d', well: '#070605',
            led: '#ffb024', accent: '#e09214', outerR: 32, innerR: 22,
        },
        white: {
            family: 'terminal', viewBox: [0, 0, 960, 770], screen: [80, 56, 800, 600],
            shellHi: '#4a4e56', shellMid: '#363940', shellLo: '#22242a',
            hoodHi: '#1c1e23', hoodLo: '#0e1014', well: '#060709',
            led: '#d8e8ff', accent: '#9ab4d8', outerR: 32, innerR: 22,
        },
        'rgb-15khz': {
            family: 'broadcast', viewBox: [0, 0, 1020, 756], screen: [110, 52, 800, 600],
            shellHi: '#31363f', shellMid: '#23272e', shellLo: '#15181d',
            hoodHi: '#181b20', hoodLo: '#0c0e11', well: '#050608',
            led: '#2eff78', accent: '#4a88e8', outerR: 12, innerR: 16,
        },
        composite: {
            family: 'video', viewBox: [0, 0, 960, 770], screen: [80, 56, 800, 600],
            shellHi: '#958c7d', shellMid: '#776f62', shellLo: '#544e44',
            hoodHi: '#242528', hoodLo: '#121316', well: '#060708',
            led: '#ff5238', accent: '#c89b3c', outerR: 24, innerR: 22,
        },
        rf: {
            family: 'video', viewBox: [0, 0, 968, 774], screen: [84, 58, 800, 600],
            shellHi: '#634b37', shellMid: '#4a3727', shellLo: '#2f2218',
            hoodHi: '#222120', hoodLo: '#111010', well: '#060606',
            led: '#ff4830', accent: '#b89456', outerR: 22, innerR: 26,
        },
        vga: {
            family: 'workstation', viewBox: [0, 0, 948, 762], screen: [74, 54, 800, 600],
            shellHi: '#8a867c', shellMid: '#6e6a61', shellLo: '#4e4b45',
            hoodHi: '#2a2a28', hoodLo: '#151514', well: '#060708',
            led: '#3aff68', accent: '#3d74c4', outerR: 24, innerR: 16,
        },
        svga: {
            family: 'workstation', viewBox: [0, 0, 932, 748], screen: [66, 48, 800, 600],
            shellHi: '#3e434c', shellMid: '#2c3037', shellLo: '#1c1f24',
            hoodHi: '#1c1f24', hoodLo: '#0f1114', well: '#050608',
            led: '#36f57a', accent: '#5a8dee', outerR: 18, innerR: 9,
        },
        classic: {
            family: 'workstation', viewBox: [0, 0, 948, 762], screen: [74, 54, 800, 600],
            shellHi: '#3d4149', shellMid: '#2b2e35', shellLo: '#1b1d22',
            hoodHi: '#1e2025', hoodLo: '#0f1114', well: '#060708',
            led: '#38ff70', accent: '#6289c8', outerR: 24, innerR: 16,
        },
    };

    function buildBuiltInSvg(id, powered, pfx) {
        const t = THEMES[id] || THEMES.classic;
        const [ , , W, H] = t.viewBox;
        const [sx, sy, sw, sh] = t.screen;
        // Inner aperture overlaps the screen canvas by 2px so no subpixel seam ever appears.
        const ax = sx + 2, ay = sy + 2, aw = sw - 4, ah = sh - 4;
        const pad = t.family === 'broadcast' ? 42 : 8;
        const bodyX = pad, bodyY = 8, bodyW = W - pad * 2, bodyH = H - 16;
        const shroudPad = t.family === 'mainframe' ? 28 : 20;
        const hx = sx - shroudPad, hy = sy - shroudPad + 2, hw = sw + shroudPad * 2, hh = sh + shroudPad * 2 - 2;
        const ledCol = powered ? t.led : '#5a221c';
        const chinY = sy + sh + Math.round((H - (sy + sh)) * 0.48);

        let extras = '';
        if (t.family === 'broadcast') {
            // Cast rack-mount ears + bolt slots + studio control tray
            for (const ex of [8, W - 40]) {
                extras += `<rect x="${ex}" y="28" width="32" height="${H - 56}" rx="5" fill="url(#${pfx}ear)" stroke="#0d0f12" stroke-width="1.5"/>`;
                for (const by of [68, 138, H - 154, H - 84]) {
                    extras += `<rect x="${ex + 8}" y="${by}" width="16" height="10" rx="5" fill="#090a0c" stroke="#3a404a" stroke-width="1"/>`;
                }
            }
            extras += `<rect x="${sx}" y="${sy + sh + 22}" width="${sw}" height="38" rx="5" fill="#121418" stroke="#2f3540" stroke-width="1"/>`;
            for (let i = 0; i < 6; i++) {
                const kx = sx + 240 + i * 64;
                extras += `<circle cx="${kx}" cy="${sy + sh + 41}" r="10" fill="#252a32" stroke="#0b0c0f" stroke-width="1.5"/>` +
                    `<line x1="${kx}" y1="${sy + sh + 32}" x2="${kx}" y2="${sy + sh + 39}" stroke="#8a93a2" stroke-width="1.5"/>`;
            }
            extras += `<rect x="${W / 2 - 44}" y="20" width="88" height="8" rx="4" fill="${powered ? '#1f3a28' : '#1b1d21'}" stroke="#0d0f12"/>`;
        } else if (t.family === 'mainframe') {
            // Heavy industrial two-tone mainframe hood, louvers, badge & rotary brightness dials
            extras += vents(sx + 60, 20, 18, 38, 24, 5, 'rgba(0,0,0,0.38)');
            extras += `<rect x="${sx}" y="${chinY - 12}" width="136" height="28" rx="3" fill="#181a1d" stroke="#57534a" stroke-width="1"/>`;
            if (t.stripe === 'rgb') {
                extras += `<rect x="${sx + 10}" y="${chinY - 3}" width="24" height="4" fill="#e04848"/>` +
                    `<rect x="${sx + 38}" y="${chinY - 3}" width="24" height="4" fill="#38d864"/>` +
                    `<rect x="${sx + 66}" y="${chinY - 3}" width="24" height="4" fill="#4288f0"/>`;
            } else {
                extras += `<rect x="${sx + 10}" y="${chinY - 3}" width="80" height="4" fill="${t.stripe}"/>`;
            }
            for (const dx of [sx + sw - 118, sx + sw - 74]) {
                extras += `<circle cx="${dx}" cy="${chinY + 2}" r="11" fill="#22252a" stroke="#0c0d10" stroke-width="2"/>` +
                    `<circle cx="${dx}" cy="${chinY + 2}" r="6" fill="#383c44"/>`;
            }
        } else if (t.family === 'terminal') {
            extras += vents(sx + 90, 18, 16, 39, 24, 4, 'rgba(0,0,0,0.42)');
            extras += `<line x1="${bodyX + 26}" y1="${chinY - 14}" x2="${bodyX + bodyW - 26}" y2="${chinY - 14}" stroke="rgba(0,0,0,0.45)" stroke-width="2"/>` +
                `<line x1="${bodyX + 26}" y1="${chinY - 12}" x2="${bodyX + bodyW - 26}" y2="${chinY - 12}" stroke="rgba(255,255,255,0.07)" stroke-width="1"/>` +
                `<rect x="${sx + 6}" y="${chinY - 2}" width="68" height="16" rx="2" fill="#17191d" stroke="rgba(255,255,255,0.12)" stroke-width="1"/>` +
                `<rect x="${sx + 14}" y="${chinY + 5}" width="52" height="2.5" rx="1" fill="${t.accent}" opacity="0.85"/>`;
        } else if (t.family === 'video') {
            extras += vents(sx + 20, chinY - 4, 14, 12, 5, 20, 'rgba(0,0,0,0.48)');
            extras += `<rect x="${sx + sw - 170}" y="${chinY - 5}" width="96" height="20" rx="3" fill="rgba(0,0,0,0.35)" stroke="rgba(255,255,255,0.1)"/>`;
        } else {
            // Workstation VGA / SVGA sculpted chin groove + tactile adjustment buttons
            extras += `<path d="M${sx + 8},${chinY - 12}h${sw - 16}" stroke="rgba(0,0,0,0.38)" stroke-width="2"/>` +
                `<path d="M${sx + 8},${chinY - 10}h${sw - 16}" stroke="rgba(255,255,255,0.08)" stroke-width="1"/>`;
            for (let i = 0; i < 4; i++) {
                extras += `<rect x="${sx + sw - 190 + i * 28}" y="${chinY + 1}" width="18" height="8" rx="2.5" fill="rgba(0,0,0,0.36)" stroke="rgba(255,255,255,0.08)" stroke-width="0.8"/>`;
            }
        }

        const ledX = sx + sw - 26, ledY = t.family === 'broadcast' ? sy + sh + 41 : chinY + 5;
        const shellCompound = rrPath(bodyX, bodyY, bodyW, bodyH, t.outerR) + ' ' + rrPath(ax, ay, aw, ah, t.innerR);
        const hoodCompound = rrPath(hx, hy, hw, hh, t.innerR + 6) + ' ' + rrPath(ax, ay, aw, ah, t.innerR);

        return `<defs>
            <linearGradient id="${pfx}shell" x1="0" y1="0" x2="0.18" y2="1">
                <stop offset="0%" stop-color="${t.shellHi}"/>
                <stop offset="48%" stop-color="${t.shellMid}"/>
                <stop offset="100%" stop-color="${t.shellLo}"/>
            </linearGradient>
            <linearGradient id="${pfx}hood" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stop-color="#090a0d"/>
                <stop offset="55%" stop-color="${t.hoodLo}"/>
                <stop offset="100%" stop-color="${t.hoodHi}"/>
            </linearGradient>
            <linearGradient id="${pfx}lip" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stop-color="rgba(0,0,0,0.85)"/>
                <stop offset="60%" stop-color="rgba(0,0,0,0.35)"/>
                <stop offset="100%" stop-color="rgba(255,255,255,0.14)"/>
            </linearGradient>
            <linearGradient id="${pfx}ear" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0%" stop-color="#343a44"/><stop offset="100%" stop-color="#1b1f25"/>
            </linearGradient>
            <radialGradient id="${pfx}led">
                <stop offset="0%" stop-color="#ffffff" stop-opacity="${powered ? 0.9 : 0.2}"/>
                <stop offset="35%" stop-color="${ledCol}"/>
                <stop offset="100%" stop-color="${ledCol}" stop-opacity="0"/>
            </radialGradient>
        </defs>
        <path d="${shellCompound}" fill="url(#${pfx}shell)" fill-rule="evenodd" stroke="rgba(255,255,255,0.13)" stroke-width="1.5"/>
        <path d="${rrPath(bodyX + 3, bodyY + 3, bodyW - 6, bodyH - 6, Math.max(4, t.outerR - 3))}" fill="none" stroke="rgba(0,0,0,0.32)" stroke-width="2"/>
        <path d="${hoodCompound}" fill="url(#${pfx}hood)" fill-rule="evenodd" stroke="rgba(0,0,0,0.65)" stroke-width="1.5"/>
        <path d="${rrPath(ax - 2, ay - 2, aw + 4, ah + 4, t.innerR + 1)}" fill="none" stroke="url(#${pfx}lip)" stroke-width="5"/>
        <path d="${rrPath(ax, ay, aw, ah, t.innerR)}" fill="none" stroke="${t.well}" stroke-width="2.5"/>
        ${extras}
        <rect x="${ledX - 36}" y="${ledY - 7}" width="20" height="14" rx="3" fill="rgba(0,0,0,0.42)" stroke="rgba(255,255,255,0.1)" stroke-width="0.9"/>
        <circle cx="${ledX}" cy="${ledY}" r="11" fill="url(#${pfx}led)"/>
        <circle cx="${ledX}" cy="${ledY}" r="3.6" fill="${ledCol}" stroke="rgba(0,0,0,0.6)" stroke-width="1"/>`;
    }

    function normalizeCustomSpec(spec) {
        if (typeof spec === 'string') {
            const vbMatch = spec.match(/viewBox\s*=\s*["']([^"']+)["']/i);
            const vb = vbMatch ? vbMatch[1].trim().split(/[\s,]+/).map(Number) : [0, 0, 960, 760];
            const inner = spec.replace(/^\s*<svg[^>]*>/i, '').replace(/<\/svg>\s*$/i, '');
            return {viewBox: vb.length === 4 ? vb : [0, 0, 960, 760], screen: [80, 54, 800, 600], svg: inner};
        }
        return {
            viewBox: spec.viewBox || [0, 0, 960, 760],
            screen: spec.screen || [80, 54, 800, 600],
            svg: spec.svg || '',
            render: typeof spec.render === 'function' ? spec.render : null,
        };
    }

    function resolveSpec(profileId) {
        const key = String(profileId || 'classic').toLowerCase();
        if (customRegistry[key]) return {custom: customRegistry[key], theme: null};
        const theme = THEMES[key] || THEMES.classic;
        if (customRegistry[theme.family]) return {custom: customRegistry[theme.family], theme};
        if (customRegistry.default) return {custom: customRegistry.default, theme};
        return {custom: null, theme};
    }

    function create(monitorEl, svgEl, frameEl) {
        const pfx = `thm${++uidSeq}_`;
        let lastKey = '';
        let active = false;

        function hide() {
            if (!active && svgEl.hasAttribute('hidden')) return;
            active = false;
            svgEl.setAttribute('hidden', '');
            monitorEl.removeAttribute('data-monitor-active');
            monitorEl.style.width = '';
            monitorEl.style.height = '';
            frameEl.style.left = '';
            frameEl.style.top = '';
        }

        function layout(stageW, stageH, profileId, power) {
            if (!stageW || !stageH) return null;
            const id = String(profileId || 'classic').toLowerCase();
            const powered = power === undefined || Number(power) > 0.08;
            const {custom, theme} = resolveSpec(id);
            const vb = custom ? custom.viewBox : theme.viewBox;
            const scr = custom ? custom.screen : theme.screen;
            const W = vb[2], H = vb[3];
            const [sx, sy, sw, sh] = scr;

            const availW = Math.max(64, stageW - 16);
            const availH = Math.max(48, stageH - 16);
            const scale = Math.min(availW / W, availH / H);
            const monW = Math.max(1, Math.round(W * scale));
            const monH = Math.max(1, Math.round(H * scale));
            const frameW = Math.max(1, Math.round(sw * scale));
            const frameH = Math.max(1, Math.round(sh * scale));

            active = true;
            svgEl.removeAttribute('hidden');
            monitorEl.setAttribute('data-monitor-active', id);
            monitorEl.style.width = monW + 'px';
            monitorEl.style.height = monH + 'px';
            frameEl.style.left = Math.round(sx * scale) + 'px';
            frameEl.style.top = Math.round(sy * scale) + 'px';

            const renderKey = `${id}:${powered ? 1 : 0}:${custom ? 'c' : 'b'}`;
            if (renderKey !== lastKey) {
                lastKey = renderKey;
                svgEl.setAttribute('viewBox', vb.join(' '));
                svgEl.innerHTML = custom
                    ? (custom.render ? custom.render({profile: id, powered, prefix: pfx}) : custom.svg)
                    : buildBuiltInSvg(id, powered, pfx);
            }
            return [frameW, frameH];
        }

        function viewport(stageW, stageH, aspect, crtOn, bodyOn, profileId) {
            if (aspect === 'fit-browser' || !stageW || !stageH || !crtOn) return [stageW, stageH, Boolean(crtOn), false];
            if (bodyOn) {
                const {custom, theme} = resolveSpec(profileId);
                const src = custom || theme;
                const k = Math.min(Math.max(64, stageW - 16) / src.viewBox[2], Math.max(48, stageH - 16) / src.viewBox[3]);
                return [Math.max(1, Math.round(src.screen[2] * k)), Math.max(1, Math.round(src.screen[3] * k)), true, true];
            }
            const w = Math.min(stageW, stageH * (4 / 3));
            return [w, w * 0.75, true, false];
        }

        function resolveBox(opts) {
            const {sw, sh, aspect, crtOn, bodyOn, profile, power, cols, rows, cellRatio, maxCellH, ratio} = opts;
            const [vw, vh, , useBody] = viewport(sw, sh, aspect, crtOn, bodyOn, profile);
            let boxW, boxH;
            if (useBody) {
                [boxW, boxH] = layout(sw, sh, profile, power) || [vw, vh];
            } else {
                hide();
                if (aspect === 'fit-browser' || crtOn) {
                    boxW = vw; boxH = vh;
                } else {
                    const ch = Number.isFinite(maxCellH) ? maxCellH : Math.min(vh / rows, vw / (cols * cellRatio));
                    if (!ch) return null;
                    boxW = cols * ch * cellRatio; boxH = rows * ch;
                }
            }
            if (!boxW || !boxH) return null;
            const pw = Math.max(1, Math.round(boxW * ratio)), ph = Math.max(1, Math.round(boxH * ratio));
            const isConsole = Number.isFinite(maxCellH);
            let padX = 0, padY = 0, contentW = pw, contentH = ph;
            if (crtOn && aspect === '4:3' && !isConsole) {
                const ch = Math.min(ph / rows, pw / (cols * cellRatio));
                contentW = Math.max(1, Math.min(pw, Math.round(cols * ch * cellRatio)));
                contentH = Math.max(1, Math.min(ph, Math.round(rows * ch)));
                padX = Math.floor((pw - contentW) / 2);
                padY = Math.floor((ph - contentH) / 2);
            }
            return {boxW, boxH, pw, ph, padX, padY, contentW, contentH, useBody};
        }

        return {
            layout,
            viewport,
            resolveBox,
            hide,
            invalidate() { lastKey = ''; },
            isActive: () => active,
        };
    }

    const api = {
        create,
        THEMES,
        register(idOrFamily, spec) {
            if (!idOrFamily) return;
            const key = String(idOrFamily).trim().toLowerCase();
            if (!spec) delete customRegistry[key];
            else customRegistry[key] = normalizeCustomSpec(spec);
        },
        getSpec(profileId) {
            const {custom, theme} = resolveSpec(profileId);
            const src = custom || theme;
            return {viewBox: src.viewBox.slice(), screen: src.screen.slice()};
        },
    };

    g.thMonitorSvg = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
