// Era-specific CRT & mainframe display profiles, aspect modes, parameter schema,
// and smooth interpolation for web/crt.js.
(function (root) {
    'use strict';

    const DEFAULTS = {
        enabled: true,
        // Phosphor afterglow (elapsed seconds), excitation, and per-channel decay
        persistence: 0.06,
        excitation: 1.04,
        decayR: 1.0,
        decayG: 1.0,
        decayB: 1.0,
        // Phosphor halo bloom and raster scanlines
        bloom: 0.16,
        scanlines: 0.24,
        // Tube geometry & physical monitor bezel housing
        curvatureX: 0.065,
        curvatureY: 0.065,
        cornerRadius: 0.035,
        vignette: 0.28,
        bezel: 0.38,
        bezelR: 0.14,
        bezelG: 0.14,
        bezelB: 0.15,
        // Color grading & monochrome phosphor tint
        brightness: 1.04,
        contrast: 1.04,
        saturation: 1.0,
        monochrome: 0.0,
        tintR: 1.0,
        tintG: 1.0,
        tintB: 1.0,
        // Analog signal, NTSC chroma bleed, & sync stability
        chromaBleed: 0.0,
        noise: 0.012,
        hsyncJitter: 0.0,
        vsyncDrift: 0.0,
        // Optics: chromatic aberration, RGB convergence, shadow mask / aperture grille
        chromaticAberration: 0.12,
        convergenceX: 0.0,
        convergenceY: 0.0,
        maskType: 0, // 0=none, 1=aperture grille, 2=shadow mask, 3=slot mask
        maskStrength: 0.0,
        // Temporal & physical glass
        flicker: 0.008,
        refreshSweep: 0.015,
        burnIn: 0.02,
        glassReflection: 0.06,
        // Power-on / power-off tube state: 0=off, 0..0.35=horiz line, 0.35..1=vert expand
        power: 1.0,
    };

    const PROFILES = [
        {
            id: 'modern',
            label: 'Modern Flat (Off)',
            params: {
                enabled: false,
                persistence: 0.0, excitation: 1.0, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.0, scanlines: 0.0, curvatureX: 0.0, curvatureY: 0.0,
                cornerRadius: 0.0, vignette: 0.0, bezel: 0.0, bezelR: 0.12, bezelG: 0.12, bezelB: 0.13,
                brightness: 1.0, contrast: 1.0, saturation: 1.0, monochrome: 0.0,
                tintR: 1.0, tintG: 1.0, tintB: 1.0, chromaBleed: 0.0, noise: 0.0,
                hsyncJitter: 0.0, vsyncDrift: 0.0, chromaticAberration: 0.0,
                convergenceX: 0.0, convergenceY: 0.0, maskType: 0, maskStrength: 0.0,
                flicker: 0.0, refreshSweep: 0.0, burnIn: 0.0, glassReflection: 0.0, power: 1.0,
            },
        },
        {
            id: 'classic',
            label: 'Classic CRT',
            params: {
                persistence: 0.05, excitation: 1.03, bloom: 0.16, scanlines: 0.22,
                curvatureX: 0.065, curvatureY: 0.065, cornerRadius: 0.035, vignette: 0.28,
                bezel: 0.36, bezelR: 0.14, bezelG: 0.14, bezelB: 0.15,
                brightness: 1.05, contrast: 1.03, chromaticAberration: 0.12,
                noise: 0.012, flicker: 0.008, refreshSweep: 0.015, burnIn: 0.02, glassReflection: 0.05,
            },
        },
        {
            id: 'ibm-3278',
            label: 'IBM 3278 Mainframe',
            params: {
                persistence: 0.12, excitation: 1.08, decayR: 0.65, decayG: 1.30, decayB: 0.55,
                bloom: 0.17, scanlines: 0.30, curvatureX: 0.06, curvatureY: 0.07,
                cornerRadius: 0.04, vignette: 0.30, bezel: 0.56, bezelR: 0.17, bezelG: 0.17, bezelB: 0.16,
                brightness: 1.07, contrast: 1.14, saturation: 0.1, monochrome: 1.0,
                tintR: 0.22, tintG: 1.0, tintB: 0.36, chromaBleed: 0.0, noise: 0.014,
                chromaticAberration: 0.03, flicker: 0.01, refreshSweep: 0.025, burnIn: 0.04, glassReflection: 0.07,
            },
        },
        {
            id: 'ibm-3279',
            label: 'IBM 3279 Mainframe Color',
            params: {
                persistence: 0.08, excitation: 1.06, bloom: 0.17, scanlines: 0.28,
                curvatureX: 0.065, curvatureY: 0.07, cornerRadius: 0.04, vignette: 0.30,
                bezel: 0.56, bezelR: 0.17, bezelG: 0.17, bezelB: 0.16,
                brightness: 1.06, contrast: 1.12, saturation: 1.14, monochrome: 0.0,
                chromaticAberration: 0.12, convergenceX: 0.05, convergenceY: 0.02,
                maskType: 2, maskStrength: 0.16, noise: 0.015, flicker: 0.01, refreshSweep: 0.025,
                burnIn: 0.03, glassReflection: 0.07,
            },
        },
        {
            id: 'green',
            label: 'P1 Green Terminal',
            params: {
                persistence: 0.08, excitation: 1.07, decayR: 0.7, decayG: 1.2, decayB: 0.6,
                bloom: 0.18, scanlines: 0.26, curvatureX: 0.085, curvatureY: 0.085,
                cornerRadius: 0.048, vignette: 0.34, bezel: 0.48, bezelR: 0.13, bezelG: 0.14, bezelB: 0.13,
                brightness: 1.07, contrast: 1.10, saturation: 0.15, monochrome: 1.0,
                tintR: 0.22, tintG: 1.0, tintB: 0.32, noise: 0.018, hsyncJitter: 0.004,
                chromaticAberration: 0.04, flicker: 0.014, refreshSweep: 0.03, burnIn: 0.035, glassReflection: 0.08,
            },
        },
        {
            id: 'amber',
            label: 'P3 Amber Terminal',
            params: {
                persistence: 0.07, excitation: 1.06, decayR: 1.15, decayG: 0.95, decayB: 0.5,
                bloom: 0.17, scanlines: 0.25, curvatureX: 0.085, curvatureY: 0.085,
                cornerRadius: 0.048, vignette: 0.34, bezel: 0.48, bezelR: 0.16, bezelG: 0.14, bezelB: 0.12,
                brightness: 1.07, contrast: 1.09, saturation: 0.15, monochrome: 1.0,
                tintR: 1.0, tintG: 0.68, tintB: 0.14, noise: 0.016, hsyncJitter: 0.004,
                chromaticAberration: 0.04, flicker: 0.012, refreshSweep: 0.028, burnIn: 0.03, glassReflection: 0.08,
            },
        },
        {
            id: 'white',
            label: 'P4 White Terminal',
            params: {
                persistence: 0.06, excitation: 1.04, decayR: 0.95, decayG: 1.0, decayB: 1.1,
                bloom: 0.15, scanlines: 0.24, curvatureX: 0.075, curvatureY: 0.075,
                cornerRadius: 0.042, vignette: 0.30, bezel: 0.45, bezelR: 0.16, bezelG: 0.16, bezelB: 0.17,
                brightness: 1.06, contrast: 1.10, saturation: 0.1, monochrome: 1.0,
                tintR: 0.91, tintG: 0.95, tintB: 1.0, noise: 0.014,
                chromaticAberration: 0.05, flicker: 0.01, refreshSweep: 0.02, burnIn: 0.025, glassReflection: 0.07,
            },
        },
        {
            id: 'rgb-15khz',
            label: '15 kHz RGB Monitor',
            params: {
                persistence: 0.05, excitation: 1.05, bloom: 0.18, scanlines: 0.40,
                curvatureX: 0.075, curvatureY: 0.07, cornerRadius: 0.042, vignette: 0.32,
                bezel: 0.50, bezelR: 0.13, bezelG: 0.14, bezelB: 0.15,
                brightness: 1.07, contrast: 1.10, saturation: 1.12, monochrome: 0.0,
                chromaBleed: 0.04, noise: 0.014, chromaticAberration: 0.14,
                convergenceX: 0.05, convergenceY: 0.02, maskType: 1, maskStrength: 0.22,
                flicker: 0.014, refreshSweep: 0.035, burnIn: 0.02, glassReflection: 0.08,
            },
        },
        {
            id: 'composite',
            label: 'Composite Video',
            params: {
                persistence: 0.06, excitation: 1.05, bloom: 0.20, scanlines: 0.34,
                curvatureX: 0.095, curvatureY: 0.095, cornerRadius: 0.052, vignette: 0.36,
                bezel: 0.52, bezelR: 0.15, bezelG: 0.14, bezelB: 0.13,
                brightness: 1.06, contrast: 1.08, saturation: 1.14, monochrome: 0.0,
                chromaBleed: 0.46, noise: 0.024, hsyncJitter: 0.008,
                chromaticAberration: 0.24, convergenceX: 0.10, convergenceY: 0.03,
                maskType: 3, maskStrength: 0.20, flicker: 0.018, refreshSweep: 0.045,
                burnIn: 0.025, glassReflection: 0.09,
            },
        },
        {
            id: 'rf',
            label: 'RF Modulator',
            params: {
                persistence: 0.07, excitation: 1.06, bloom: 0.22, scanlines: 0.36,
                curvatureX: 0.11, curvatureY: 0.11, cornerRadius: 0.06, vignette: 0.40,
                bezel: 0.60, bezelR: 0.14, bezelG: 0.13, bezelB: 0.12,
                brightness: 1.05, contrast: 1.06, saturation: 1.10, monochrome: 0.0,
                chromaBleed: 0.68, noise: 0.055, hsyncJitter: 0.022, vsyncDrift: 0.0,
                chromaticAberration: 0.32, convergenceX: 0.14, convergenceY: 0.05,
                maskType: 3, maskStrength: 0.24, flicker: 0.025, refreshSweep: 0.06,
                burnIn: 0.025, glassReflection: 0.11,
            },
        },
        {
            id: 'vga',
            label: 'VGA (31 kHz)',
            params: {
                persistence: 0.04, excitation: 1.03, bloom: 0.14, scanlines: 0.18,
                curvatureX: 0.06, curvatureY: 0.06, cornerRadius: 0.035, vignette: 0.24,
                bezel: 0.44, bezelR: 0.18, bezelG: 0.17, bezelB: 0.16,
                brightness: 1.05, contrast: 1.05, saturation: 1.05, monochrome: 0.0,
                chromaBleed: 0.0, noise: 0.01, chromaticAberration: 0.10,
                convergenceX: 0.03, convergenceY: 0.01, maskType: 2, maskStrength: 0.14,
                flicker: 0.008, refreshSweep: 0.018, burnIn: 0.02, glassReflection: 0.06,
            },
        },
        {
            id: 'svga',
            label: 'SVGA Multisync',
            params: {
                persistence: 0.03, excitation: 1.02, bloom: 0.10, scanlines: 0.10,
                curvatureX: 0.015, curvatureY: 0.035, cornerRadius: 0.018, vignette: 0.16,
                bezel: 0.30, bezelR: 0.17, bezelG: 0.17, bezelB: 0.17,
                brightness: 1.03, contrast: 1.04, saturation: 1.03, monochrome: 0.0,
                chromaBleed: 0.0, noise: 0.006, chromaticAberration: 0.05,
                convergenceX: 0.01, convergenceY: 0.0, maskType: 1, maskStrength: 0.10,
                flicker: 0.004, refreshSweep: 0.008, burnIn: 0.01, glassReflection: 0.04,
            },
        },
    ];

    const ALIASES = {
        '15khz': 'rgb-15khz',
        'rgb': 'rgb-15khz',
        'rf-modulator': 'rf',
        'ibm-mono': 'ibm-3278',
        '3278': 'ibm-3278',
        '3279': 'ibm-3279',
        'long-persistence': 'ibm-3278',
        'oscilloscope': 'green',
        'broadcast': 'rgb-15khz',
        'cga': 'rgb-15khz',
        'ega': 'vga',
    };

    const BY_ID = Object.create(null);
    for (const p of PROFILES) BY_ID[p.id] = p;

    const ASPECT_MODES = [
        {id: 'fit-video', label: 'Fit video'},
        {id: '4:3', label: '4:3'},
        {id: '16:9', label: '16:9'},
        {id: 'fit-browser', label: 'Fit browser'},
    ];

    function normalizeAspect(mode) {
        const s = String(mode || '').trim().toLowerCase().replace(/_/g, '-').replace(/\s+/g, '-');
        if (s === '4:3' || s === '4x3') return '4:3';
        if (s === '16:9' || s === '16x9') return '16:9';
        if (s === 'fit-browser' || s === 'browser' || s === 'fill') return 'fit-browser';
        return 'fit-video';
    }

    // Concise, high-impact tuning controls (underlying 29 parameters remain scriptable via setParams).
    const SLIDERS = [
        {key: 'persistence', label: 'Phosphor afterglow', min: 0, max: 0.60, step: 0.01},
        {key: 'bloom', label: 'Phosphor bloom', min: 0, max: 0.45, step: 0.01},
        {
            key: 'curve',
            label: 'Tube curvature',
            min: 0,
            max: 0.22,
            step: 0.005,
            read: (p) => Math.max(p.curvatureX || 0, p.curvatureY || 0),
            apply: (v, p) => {
                const top = Math.max(p.curvatureX || 0, p.curvatureY || 0);
                const rx = top > 1e-4 ? p.curvatureX / top : 1;
                const ry = top > 1e-4 ? p.curvatureY / top : 1;
                return {
                    curvatureX: v * rx,
                    curvatureY: v * ry,
                    cornerRadius: v <= 0.001 ? 0.004 : Math.min(0.12, 0.014 + v * 0.36),
                };
            },
        },
        {key: 'bezel', label: 'Monitor bezel', min: 0, max: 1.0, step: 0.02},
        {key: 'scanlines', label: 'Scanlines', min: 0, max: 0.65, step: 0.01},
        {
            key: 'signal',
            label: 'Analog / chroma',
            min: 0,
            max: 0.80,
            step: 0.01,
            read: (p) => Math.max(p.chromaBleed || 0, (p.noise || 0) * 6),
            apply: (v) => ({
                chromaBleed: v,
                noise: Math.min(0.16, v * 0.085),
                chromaticAberration: Math.min(0.45, 0.06 + v * 0.36),
            }),
        },
    ];

    function canonicalId(id) {
        const key = typeof id === 'string' ? id.toLowerCase().trim() : 'classic';
        return BY_ID[key] ? key : (ALIASES[key] || null);
    }

    function mergeParams(base, overrides) {
        const out = Object.assign({}, DEFAULTS, base || {});
        if (overrides && typeof overrides === 'object') {
            for (const k of Object.keys(overrides)) {
                if (k in DEFAULTS && overrides[k] !== undefined && overrides[k] !== null) {
                    out[k] = k === 'enabled' ? Boolean(overrides[k]) : Number(overrides[k]);
                }
            }
        }
        return out;
    }

    function resolveProfile(id, overrides) {
        const cid = canonicalId(id) || 'classic';
        return mergeParams(BY_ID[cid].params, overrides);
    }

    function lerpParams(a, b, t) {
        const u = Math.max(0, Math.min(1, Number(t) || 0));
        const pa = mergeParams(a);
        const pb = mergeParams(b);
        const out = {};
        for (const k of Object.keys(DEFAULTS)) {
            if (k === 'enabled') {
                out[k] = u >= 1 ? pb.enabled : (pa.enabled || pb.enabled);
            } else if (k === 'maskType') {
                out[k] = u < 0.5 ? pa.maskType : pb.maskType;
            } else {
                out[k] = pa[k] + (pb[k] - pa[k]) * u;
            }
        }
        return out;
    }

    const api = {
        DEFAULTS,
        PROFILES,
        ALIASES,
        ASPECT_MODES,
        SLIDERS,
        canonicalId,
        normalizeAspect,
        resolveProfile,
        mergeParams,
        lerpParams,
        hasProfile: (id) => canonicalId(id) !== null,
    };

    root.thCrtProfiles = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
