// Display profiles, parameter schema, and smooth interpolation for web/crt.js.
// Twelve selectable profiles spanning modern digital terminals through vintage CRTs
// and oscilloscopes, with independent control of all 20 display effects.
(function (root) {
    'use strict';

    const DEFAULTS = {
        enabled: true,
        // Phosphor persistence, excitation, and per-channel decay (elapsed display seconds)
        persistence: 0.14,
        excitation: 1.0,
        decayR: 1.0,
        decayG: 1.0,
        decayB: 1.0,
        // Glow / bloom and scanlines
        bloom: 0.30,
        scanlines: 0.28,
        // Geometry: H/V curvature, corner rounding, vignette
        curvatureX: 0.08,
        curvatureY: 0.08,
        cornerRadius: 0.04,
        vignette: 0.35,
        // Color grading & monochrome phosphor tint
        brightness: 1.06,
        contrast: 1.04,
        saturation: 1.0,
        monochrome: 0.0,
        tintR: 1.0,
        tintG: 1.0,
        tintB: 1.0,
        // Analog interference & sync
        noise: 0.03,
        hsyncJitter: 0.0,
        vsyncDrift: 0.0,
        // Optics: chromatic aberration, RGB convergence, shadow mask / aperture grille
        chromaticAberration: 0.18,
        convergenceX: 0.0,
        convergenceY: 0.0,
        maskType: 0, // 0=none, 1=aperture grille, 2=shadow mask, 3=slot mask
        maskStrength: 0.0,
        // Temporal & physical glass
        flicker: 0.02,
        refreshSweep: 0.04,
        burnIn: 0.06,
        glassReflection: 0.08,
        // Power-on / power-off tube state: 0=off, 0..0.35=horiz line, 0.35..1=vert expand
        power: 1.0,
    };

    const PROFILES = [
        {
            id: 'modern',
            label: 'Modern digital terminal',
            params: {
                enabled: false,
                persistence: 0.0, excitation: 1.0, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.0, scanlines: 0.0, curvatureX: 0.0, curvatureY: 0.0,
                cornerRadius: 0.0, vignette: 0.0, brightness: 1.0, contrast: 1.0,
                saturation: 1.0, monochrome: 0.0, tintR: 1.0, tintG: 1.0, tintB: 1.0,
                noise: 0.0, hsyncJitter: 0.0, vsyncDrift: 0.0,
                chromaticAberration: 0.0, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.0, refreshSweep: 0.0,
                burnIn: 0.0, glassReflection: 0.0, power: 1.0,
            },
        },
        {
            id: 'classic',
            label: 'Classic Backmux CRT',
            params: {
                persistence: 0.08, excitation: 1.0, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.25, scanlines: 0.25, curvatureX: 0.075, curvatureY: 0.075,
                cornerRadius: 0.035, vignette: 0.35, brightness: 1.06, contrast: 1.02,
                saturation: 1.0, monochrome: 0.0, tintR: 1.0, tintG: 1.0, tintB: 1.0,
                noise: 0.015, hsyncJitter: 0.0, vsyncDrift: 0.0,
                chromaticAberration: 0.16, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.01, refreshSweep: 0.02,
                burnIn: 0.03, glassReflection: 0.06, power: 1.0,
            },
        },
        {
            id: 'green',
            label: 'Green phosphor',
            params: {
                persistence: 0.26, excitation: 1.15, decayR: 0.7, decayG: 1.25, decayB: 0.6,
                bloom: 0.42, scanlines: 0.34, curvatureX: 0.10, curvatureY: 0.10,
                cornerRadius: 0.055, vignette: 0.42, brightness: 1.10, contrast: 1.12,
                saturation: 0.2, monochrome: 1.0, tintR: 0.22, tintG: 1.0, tintB: 0.34,
                noise: 0.04, hsyncJitter: 0.02, vsyncDrift: 0.0,
                chromaticAberration: 0.06, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.03, refreshSweep: 0.08,
                burnIn: 0.14, glassReflection: 0.12, power: 1.0,
            },
        },
        {
            id: 'amber',
            label: 'Amber phosphor',
            params: {
                persistence: 0.22, excitation: 1.12, decayR: 1.2, decayG: 0.95, decayB: 0.5,
                bloom: 0.40, scanlines: 0.32, curvatureX: 0.10, curvatureY: 0.10,
                cornerRadius: 0.055, vignette: 0.40, brightness: 1.10, contrast: 1.10,
                saturation: 0.2, monochrome: 1.0, tintR: 1.0, tintG: 0.68, tintB: 0.14,
                noise: 0.035, hsyncJitter: 0.015, vsyncDrift: 0.0,
                chromaticAberration: 0.05, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.025, refreshSweep: 0.07,
                burnIn: 0.12, glassReflection: 0.12, power: 1.0,
            },
        },
        {
            id: 'white',
            label: 'White phosphor',
            params: {
                persistence: 0.16, excitation: 1.08, decayR: 0.95, decayG: 1.0, decayB: 1.15,
                bloom: 0.32, scanlines: 0.28, curvatureX: 0.08, curvatureY: 0.08,
                cornerRadius: 0.045, vignette: 0.34, brightness: 1.08, contrast: 1.12,
                saturation: 0.1, monochrome: 1.0, tintR: 0.90, tintG: 0.95, tintB: 1.0,
                noise: 0.025, hsyncJitter: 0.01, vsyncDrift: 0.0,
                chromaticAberration: 0.08, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.02, refreshSweep: 0.05,
                burnIn: 0.08, glassReflection: 0.10, power: 1.0,
            },
        },
        {
            id: 'long-persistence',
            label: 'Long-persistence phosphor',
            params: {
                persistence: 0.72, excitation: 1.25, decayR: 0.65, decayG: 1.6, decayB: 0.55,
                bloom: 0.52, scanlines: 0.36, curvatureX: 0.11, curvatureY: 0.11,
                cornerRadius: 0.06, vignette: 0.46, brightness: 1.12, contrast: 1.15,
                saturation: 0.15, monochrome: 1.0, tintR: 0.18, tintG: 1.0, tintB: 0.42,
                noise: 0.045, hsyncJitter: 0.02, vsyncDrift: 0.0,
                chromaticAberration: 0.05, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.02, refreshSweep: 0.12,
                burnIn: 0.24, glassReflection: 0.14, power: 1.0,
            },
        },
        {
            id: 'ibm-mono',
            label: 'IBM-style monochrome',
            params: {
                persistence: 0.48, excitation: 1.15, decayR: 0.6, decayG: 1.45, decayB: 0.5,
                bloom: 0.34, scanlines: 0.40, curvatureX: 0.06, curvatureY: 0.07,
                cornerRadius: 0.04, vignette: 0.32, brightness: 1.08, contrast: 1.18,
                saturation: 0.1, monochrome: 1.0, tintR: 0.28, tintG: 1.0, tintB: 0.38,
                noise: 0.02, hsyncJitter: 0.008, vsyncDrift: 0.0,
                chromaticAberration: 0.03, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.015, refreshSweep: 0.05,
                burnIn: 0.16, glassReflection: 0.10, power: 1.0,
            },
        },
        {
            id: 'cga',
            label: 'CGA',
            params: {
                persistence: 0.12, excitation: 1.08, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.28, scanlines: 0.48, curvatureX: 0.09, curvatureY: 0.09,
                cornerRadius: 0.05, vignette: 0.36, brightness: 1.08, contrast: 1.16,
                saturation: 1.28, monochrome: 0.0, tintR: 1.0, tintG: 1.0, tintB: 1.0,
                noise: 0.04, hsyncJitter: 0.02, vsyncDrift: 0.0,
                chromaticAberration: 0.28, convergenceX: 0.16, convergenceY: 0.06,
                maskType: 2, maskStrength: 0.28, flicker: 0.03, refreshSweep: 0.06,
                burnIn: 0.07, glassReflection: 0.10, power: 1.0,
            },
        },
        {
            id: 'ega',
            label: 'EGA',
            params: {
                persistence: 0.11, excitation: 1.05, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.26, scanlines: 0.38, curvatureX: 0.08, curvatureY: 0.08,
                cornerRadius: 0.045, vignette: 0.32, brightness: 1.06, contrast: 1.10,
                saturation: 1.16, monochrome: 0.0, tintR: 1.0, tintG: 1.0, tintB: 1.0,
                noise: 0.025, hsyncJitter: 0.012, vsyncDrift: 0.0,
                chromaticAberration: 0.20, convergenceX: 0.10, convergenceY: 0.04,
                maskType: 2, maskStrength: 0.22, flicker: 0.02, refreshSweep: 0.04,
                burnIn: 0.05, glassReflection: 0.09, power: 1.0,
            },
        },
        {
            id: 'vga',
            label: 'VGA color CRT',
            params: {
                persistence: 0.10, excitation: 1.04, decayR: 1.0, decayG: 1.0, decayB: 1.0,
                bloom: 0.24, scanlines: 0.24, curvatureX: 0.07, curvatureY: 0.07,
                cornerRadius: 0.04, vignette: 0.28, brightness: 1.06, contrast: 1.06,
                saturation: 1.08, monochrome: 0.0, tintR: 1.0, tintG: 1.0, tintB: 1.0,
                noise: 0.015, hsyncJitter: 0.005, vsyncDrift: 0.0,
                chromaticAberration: 0.14, convergenceX: 0.06, convergenceY: 0.02,
                maskType: 1, maskStrength: 0.18, flicker: 0.015, refreshSweep: 0.03,
                burnIn: 0.04, glassReflection: 0.08, power: 1.0,
            },
        },
        {
            id: 'broadcast',
            label: 'Vintage broadcast monitor',
            params: {
                persistence: 0.16, excitation: 1.10, decayR: 1.05, decayG: 1.0, decayB: 0.92,
                bloom: 0.36, scanlines: 0.44, curvatureX: 0.11, curvatureY: 0.10,
                cornerRadius: 0.065, vignette: 0.44, brightness: 1.08, contrast: 1.12,
                saturation: 1.18, monochrome: 0.0, tintR: 1.0, tintG: 0.99, tintB: 0.97,
                noise: 0.055, hsyncJitter: 0.035, vsyncDrift: 0.0,
                chromaticAberration: 0.30, convergenceX: 0.18, convergenceY: 0.08,
                maskType: 3, maskStrength: 0.30, flicker: 0.035, refreshSweep: 0.09,
                burnIn: 0.08, glassReflection: 0.14, power: 1.0,
            },
        },
        {
            id: 'oscilloscope',
            label: 'Oscilloscope',
            params: {
                persistence: 0.58, excitation: 1.35, decayR: 0.4, decayG: 1.5, decayB: 1.2,
                bloom: 0.62, scanlines: 0.12, curvatureX: 0.14, curvatureY: 0.14,
                cornerRadius: 0.12, vignette: 0.54, brightness: 1.18, contrast: 1.24,
                saturation: 0.3, monochrome: 1.0, tintR: 0.18, tintG: 1.0, tintB: 0.82,
                noise: 0.05, hsyncJitter: 0.025, vsyncDrift: 0.0,
                chromaticAberration: 0.08, convergenceX: 0.0, convergenceY: 0.0,
                maskType: 0, maskStrength: 0.0, flicker: 0.03, refreshSweep: 0.15,
                burnIn: 0.18, glassReflection: 0.18, power: 1.0,
            },
        },
    ];

    const BY_ID = Object.create(null);
    for (const p of PROFILES) BY_ID[p.id] = p;

    const SLIDERS = [
        {key: 'persistence', label: 'Phosphor persistence', min: 0, max: 1.2, step: 0.01},
        {key: 'excitation', label: 'Phosphor excitation', min: 0.5, max: 2.0, step: 0.02},
        {key: 'bloom', label: 'Phosphor bloom', min: 0, max: 1.0, step: 0.01},
        {key: 'scanlines', label: 'Scanline intensity', min: 0, max: 1.0, step: 0.01},
        {key: 'curvatureX', label: 'Horizontal curvature', min: 0, max: 0.3, step: 0.005},
        {key: 'curvatureY', label: 'Vertical curvature', min: 0, max: 0.3, step: 0.005},
        {key: 'cornerRadius', label: 'Corner rounding', min: 0, max: 0.2, step: 0.005},
        {key: 'vignette', label: 'Vignette', min: 0, max: 1.0, step: 0.01},
        {key: 'brightness', label: 'Brightness', min: 0.5, max: 1.6, step: 0.01},
        {key: 'contrast', label: 'Contrast', min: 0.5, max: 1.6, step: 0.01},
        {key: 'saturation', label: 'Color saturation', min: 0, max: 2.0, step: 0.02},
        {key: 'monochrome', label: 'Monochrome tint mix', min: 0, max: 1.0, step: 0.01},
        {key: 'noise', label: 'Static & noise', min: 0, max: 0.5, step: 0.005},
        {key: 'hsyncJitter', label: 'H-sync jitter', min: 0, max: 0.5, step: 0.005},
        {key: 'vsyncDrift', label: 'V-sync drift', min: 0, max: 1.0, step: 0.01},
        {key: 'chromaticAberration', label: 'Chromatic aberration', min: 0, max: 1.0, step: 0.01},
        {key: 'convergenceX', label: 'RGB convergence X', min: -0.5, max: 0.5, step: 0.01},
        {key: 'convergenceY', label: 'RGB convergence Y', min: -0.5, max: 0.5, step: 0.01},
        {key: 'maskStrength', label: 'Mask / grille', min: 0, max: 0.6, step: 0.01},
        {key: 'flicker', label: 'Screen flicker', min: 0, max: 0.2, step: 0.005},
        {key: 'refreshSweep', label: 'Refresh sweep', min: 0, max: 0.4, step: 0.005},
        {key: 'burnIn', label: 'Burn-in simulation', min: 0, max: 0.5, step: 0.01},
        {key: 'glassReflection', label: 'Glass reflection', min: 0, max: 0.4, step: 0.01},
    ];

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
        const key = typeof id === 'string' ? id.toLowerCase().trim() : 'classic';
        const prof = BY_ID[key] || BY_ID.classic;
        return mergeParams(prof.params, overrides);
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
        SLIDERS,
        resolveProfile,
        mergeParams,
        lerpParams,
        hasProfile: (id) => Boolean(BY_ID[String(id || '').toLowerCase().trim()]),
    };

    root.thCrtProfiles = api;
    if (typeof module !== 'undefined') module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : window);
