// Multi-pass WebGL CRT display renderer for the HTML recording player.
// Pass 1 maintains elapsed-time per-channel phosphor persistence and slow burn-in
// in ping-pong framebuffers. Pass 2 renders curvature, corner rounding, bloom,
// scanlines, shadow mask/aperture grille, chromatic aberration, RGB convergence,
// monochrome tint, analog noise, sync distortion, flicker, refresh sweep,
// vignette, glass reflection, and power-on/power-off beam animation.
function thCrt(frame, source) {
    const canvas = document.createElement('canvas');
    canvas.dataset.crt = '';
    canvas.hidden = true;
    const gl = canvas.getContext('webgl', {alpha: false, premultipliedAlpha: false, antialias: false});
    if (!gl) return null;
    frame.append(canvas);

    const VERT = `attribute vec2 p; varying vec2 vUv;
        void main() { vUv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }`;

    const PERSIST_FRAG = `precision mediump float;
        uniform sampler2D uSrc;
        uniform sampler2D uPrev;
        uniform float uDt;
        uniform float uPersistence;
        uniform float uExcitation;
        uniform vec3 uDecay;
        uniform float uReset;
        varying vec2 vUv;
        void main() {
            vec2 srcUv = vec2(vUv.x, 1.0 - vUv.y);
            vec3 curr = texture2D(uSrc, srcUv).rgb;
            if (uReset > 0.5) {
                float luma0 = dot(curr, vec3(0.299, 0.587, 0.114));
                gl_FragColor = vec4(curr, luma0 * 0.15);
                return;
            }
            vec4 prev = texture2D(uPrev, vUv);
            vec3 tau = max(vec3(0.001), uPersistence * max(vec3(0.05), uDecay));
            vec3 factor = uPersistence <= 0.001 ? vec3(0.0) : exp(-vec3(uDt) / tau);
            vec3 decayed = prev.rgb * factor;
            vec3 delta = max(vec3(0.0), curr - prev.rgb);
            vec3 excited = curr + delta * max(0.0, uExcitation - 1.0);
            vec3 nextCol = min(vec3(1.0), max(excited, decayed));
            float luma = dot(curr, vec3(0.299, 0.587, 0.114));
            float burnRate = 1.0 - exp(-uDt * 0.12);
            float nextBurn = mix(prev.a, luma, burnRate);
            gl_FragColor = vec4(nextCol, nextBurn);
        }`;

    const TUBE_FRAG = `precision mediump float;
        uniform sampler2D uTex;
        uniform vec2 uSize;
        uniform float uTime;
        uniform vec2 uCurv;
        uniform float uCorner;
        uniform float uBloom;
        uniform float uScanlines;
        uniform float uVignette;
        uniform vec3 uGrade;      // brightness, contrast, saturation
        uniform float uMono;
        uniform vec3 uTint;
        uniform vec3 uAnalog;     // noise, hsyncJitter, vsyncPhase
        uniform float uVsyncAmt;
        uniform vec3 uOptics;     // chromaticAberration, convX, convY
        uniform vec2 uMask;       // maskType, maskStrength
        uniform vec4 uTemporal;   // flicker, refreshSweep, burnIn, glassReflection
        uniform float uPower;
        varying vec2 vUv;

        float hash(vec2 p) {
            return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
        }

        float roundedBoxMask(vec2 uv, float radius) {
            vec2 q = abs(uv - 0.5) - (0.5 - radius);
            float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
            return 1.0 - smoothstep(-0.003, 0.003, d);
        }

        vec3 sampleMask(vec2 fragCoord, float mType) {
            if (mType < 0.5) return vec3(1.0);
            if (mType < 1.5) {
                // Aperture grille: vertical RGB triads
                float m = mod(floor(fragCoord.x), 3.0);
                return m < 0.5 ? vec3(1.2, 0.75, 0.75) : (m < 1.5 ? vec3(0.75, 1.2, 0.75) : vec3(0.75, 0.75, 1.2));
            }
            if (mType < 2.5) {
                // Shadow mask: staggered RGB dots
                float rowOff = mod(floor(fragCoord.y), 2.0) * 1.5;
                float m = mod(floor(fragCoord.x + rowOff), 3.0);
                float dim = 0.85 + 0.15 * sin(fragCoord.y * 3.14159);
                vec3 rgb = m < 0.5 ? vec3(1.2, 0.7, 0.7) : (m < 1.5 ? vec3(0.7, 1.2, 0.7) : vec3(0.7, 0.7, 1.2));
                return rgb * dim;
            }
            // Slot mask
            float slot = mod(floor(fragCoord.y * 0.5), 2.0);
            float m = mod(floor(fragCoord.x + slot * 1.5), 3.0);
            float bar = smoothstep(0.0, 0.3, abs(fract(fragCoord.y * 0.25) - 0.5));
            vec3 rgb = m < 0.5 ? vec3(1.2, 0.72, 0.72) : (m < 1.5 ? vec3(0.72, 1.2, 0.72) : vec3(0.72, 0.72, 1.2));
            return rgb * mix(0.7, 1.05, bar);
        }

        void main() {
            if (uPower <= 0.001) { gl_FragColor = vec4(0.0, 0.0, 0.0, 1.0); return; }

            // Barrel curvature (independent horizontal & vertical)
            vec2 c = vUv * 2.0 - 1.0;
            vec2 curved = c * (1.0 + vec2(uCurv.x * c.y * c.y, uCurv.y * c.x * c.x));
            vec2 uv = curved * 0.5 + 0.5;

            float cornerMask = roundedBoxMask(uv, max(0.002, uCorner));
            if (cornerMask <= 0.001) { gl_FragColor = vec4(0.02, 0.02, 0.025, 1.0); return; }

            // Power-on / power-off CRT beam expansion
            float powerFlash = 0.0;
            if (uPower < 0.999) {
                if (uPower < 0.35) {
                    float w = max(0.01, uPower / 0.35);
                    float dx = abs(uv.x - 0.5) / w;
                    float dy = abs(uv.y - 0.5) * 140.0;
                    float line = exp(-dy * dy) * smoothstep(1.0, 0.85, dx);
                    vec3 beam = mix(vec3(1.0), uTint, 0.35) * line * 1.4;
                    gl_FragColor = vec4(beam * cornerMask, 1.0);
                    return;
                }
                float expand = smoothstep(0.35, 1.0, uPower);
                float yScale = max(0.015, expand);
                float sy = (uv.y - 0.5) / yScale + 0.5;
                if (sy < 0.0 || sy > 1.0) {
                    float edgeGlow = exp(-abs(uv.y - 0.5) * 28.0) * (1.0 - expand);
                    gl_FragColor = vec4(mix(vec3(1.0), uTint, 0.4) * edgeGlow, 1.0);
                    return;
                }
                uv.y = sy;
                powerFlash = (1.0 - expand) * 0.55;
            }

            // H-sync jitter and V-sync drift
            float jitter = 0.0;
            if (uAnalog.y > 0.001) {
                float rowBand = floor(uv.y * 120.0);
                float n = hash(vec2(rowBand, floor(uTime * 30.0))) - 0.5;
                float tear = sin(uv.y * 19.0 + uTime * 23.0) * 0.35 + n;
                jitter = tear * uAnalog.y * 0.06;
            }
            vec2 sampleUv = vec2(clamp(uv.x + jitter, 0.0, 1.0), uv.y);
            float blankBar = 1.0;
            if (uVsyncAmt > 0.001) {
                float rolled = fract(sampleUv.y + uAnalog.z);
                blankBar = smoothstep(0.0, 0.03, rolled) * smoothstep(1.0, 0.97, rolled);
                sampleUv.y = rolled;
            }

            // Chromatic aberration + RGB convergence offsets
            vec2 px = 1.0 / max(vec2(1.0), uSize);
            vec2 ca = (sampleUv - 0.5) * uOptics.x * 0.014;
            vec2 conv = vec2(uOptics.y, uOptics.z) * 0.006;
            vec4 sG = texture2D(uTex, sampleUv);
            float r = texture2D(uTex, clamp(sampleUv + ca + conv, 0.0, 1.0)).r;
            float g = sG.g;
            float b = texture2D(uTex, clamp(sampleUv - ca - conv, 0.0, 1.0)).b;
            vec3 col = vec3(r, g, b);

            // 8-tap radial phosphor bloom
            if (uBloom > 0.001) {
                vec2 step1 = px * 2.2;
                vec2 step2 = px * 4.8;
                vec3 blur = (
                    texture2D(uTex, clamp(sampleUv + vec2(step1.x, 0.0), 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv - vec2(step1.x, 0.0), 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv + vec2(0.0, step1.y), 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv - vec2(0.0, step1.y), 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv + step2, 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv - step2, 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv + vec2(step2.x, -step2.y), 0.0, 1.0)).rgb +
                    texture2D(uTex, clamp(sampleUv + vec2(-step2.x, step2.y), 0.0, 1.0)).rgb
                ) * 0.125;
                col += blur * uBloom;
            }

            // Burn-in ghosting
            if (uTemporal.z > 0.001) {
                col += vec3(sG.a) * uTemporal.z * 0.35;
            }

            // Contrast, brightness, saturation, and monochrome phosphor tint
            col = (col - 0.5) * uGrade.y + 0.5;
            col *= uGrade.x;
            float luma = dot(max(vec3(0.0), col), vec3(0.299, 0.587, 0.114));
            col = mix(vec3(luma), col, uGrade.z);
            if (uMono > 0.001) {
                col = mix(col, vec3(luma) * uTint, uMono);
            } else {
                col *= uTint;
            }

            // Scanlines
            if (uScanlines > 0.001) {
                float sl = 0.5 + 0.5 * sin(uv.y * uSize.y * 3.14159);
                col *= mix(1.0, 1.0 - uScanlines * (0.45 + 0.55 * sl), 1.0);
            }

            // Shadow mask / aperture grille / slot mask
            if (uMask.y > 0.001 && uMask.x > 0.5) {
                vec3 mask = sampleMask(gl_FragCoord.xy, uMask.x);
                col *= mix(vec3(1.0), mask, uMask.y);
            }

            // Refresh sweep band & flicker
            if (uTemporal.y > 0.001) {
                float sweepPos = fract(uTime * 0.35);
                float band = exp(-pow((uv.y - sweepPos) * 14.0, 2.0));
                col += col * band * uTemporal.y * 0.7;
            }
            if (uTemporal.x > 0.001) {
                float flk = 1.0 + sin(uTime * 57.0) * 0.5 * uTemporal.x + (hash(vec2(uTime, 1.3)) - 0.5) * uTemporal.x;
                col *= flk;
            }

            // Static & analog noise
            if (uAnalog.x > 0.001) {
                float n = (hash(uv * uSize + vec2(uTime * 97.3, uTime * 41.7)) - 0.5) * 2.0;
                vec3 grain = mix(vec3(n), vec3(n) * uTint, uMono);
                col += grain * uAnalog.x;
            }

            // Vignette & subtle glass reflection
            float vig = 1.0 - dot(c, c) * (0.35 * uVignette);
            col *= max(0.0, vig) * blankBar;
            if (uTemporal.w > 0.001) {
                vec2 g = uv - vec2(0.32, 0.22);
                float spec = exp(-dot(g * vec2(1.4, 2.2), g * vec2(1.4, 2.2)) * 4.5);
                col += vec3(0.85, 0.92, 1.0) * spec * uTemporal.w * 0.22;
            }
            col += vec3(powerFlash);
            gl_FragColor = vec4(clamp(col, 0.0, 1.0) * cornerMask, 1.0);
        }`;

    function compile(type, src) {
        const s = gl.createShader(type);
        gl.shaderSource(s, src);
        gl.compileShader(s);
        if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) return null;
        return s;
    }
    function makeProgram(fragSrc) {
        const vs = compile(gl.VERTEX_SHADER, VERT);
        const fs = compile(gl.FRAGMENT_SHADER, fragSrc);
        if (!vs || !fs) return null;
        const p = gl.createProgram();
        gl.attachShader(p, vs);
        gl.attachShader(p, fs);
        gl.linkProgram(p);
        if (!gl.getProgramParameter(p, gl.LINK_STATUS)) return null;
        return p;
    }

    const persistProg = makeProgram(PERSIST_FRAG);
    const tubeProg = makeProgram(TUBE_FRAG);
    if (!persistProg || !tubeProg) return null;

    const quad = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, quad);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);

    function makeTex() {
        const t = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, t);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
        return t;
    }

    const srcTex = makeTex();
    const fboTex = [makeTex(), makeTex()];
    const fbos = [gl.createFramebuffer(), gl.createFramebuffer()];
    let fboW = 0, fboH = 0, ping = 0, needReset = true;

    function ensureFbos(w, h) {
        if (fboW === w && fboH === h) return;
        fboW = w;
        fboH = h;
        for (let i = 0; i < 2; i++) {
            gl.bindTexture(gl.TEXTURE_2D, fboTex[i]);
            gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
            gl.bindFramebuffer(gl.FRAMEBUFFER, fbos[i]);
            gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, fboTex[i], 0);
        }
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        needReset = true;
    }

    const pLoc = {
        pos: gl.getAttribLocation(persistProg, 'p'),
        uSrc: gl.getUniformLocation(persistProg, 'uSrc'),
        uPrev: gl.getUniformLocation(persistProg, 'uPrev'),
        uDt: gl.getUniformLocation(persistProg, 'uDt'),
        uPersistence: gl.getUniformLocation(persistProg, 'uPersistence'),
        uExcitation: gl.getUniformLocation(persistProg, 'uExcitation'),
        uDecay: gl.getUniformLocation(persistProg, 'uDecay'),
        uReset: gl.getUniformLocation(persistProg, 'uReset'),
    };
    const tLoc = {
        pos: gl.getAttribLocation(tubeProg, 'p'),
        uTex: gl.getUniformLocation(tubeProg, 'uTex'),
        uSize: gl.getUniformLocation(tubeProg, 'uSize'),
        uTime: gl.getUniformLocation(tubeProg, 'uTime'),
        uCurv: gl.getUniformLocation(tubeProg, 'uCurv'),
        uCorner: gl.getUniformLocation(tubeProg, 'uCorner'),
        uBloom: gl.getUniformLocation(tubeProg, 'uBloom'),
        uScanlines: gl.getUniformLocation(tubeProg, 'uScanlines'),
        uVignette: gl.getUniformLocation(tubeProg, 'uVignette'),
        uGrade: gl.getUniformLocation(tubeProg, 'uGrade'),
        uMono: gl.getUniformLocation(tubeProg, 'uMono'),
        uTint: gl.getUniformLocation(tubeProg, 'uTint'),
        uAnalog: gl.getUniformLocation(tubeProg, 'uAnalog'),
        uVsyncAmt: gl.getUniformLocation(tubeProg, 'uVsyncAmt'),
        uOptics: gl.getUniformLocation(tubeProg, 'uOptics'),
        uMask: gl.getUniformLocation(tubeProg, 'uMask'),
        uTemporal: gl.getUniformLocation(tubeProg, 'uTemporal'),
        uPower: gl.getUniformLocation(tubeProg, 'uPower'),
    };

    const scratch = document.createElement('canvas');
    const sctx = scratch.getContext('2d');
    const profiles = typeof thCrtProfiles !== 'undefined' ? thCrtProfiles : null;
    let params = profiles ? profiles.resolveProfile('classic') : {
        enabled: true, persistence: 0.08, excitation: 1.0, decayR: 1, decayG: 1, decayB: 1,
        bloom: 0.25, scanlines: 0.25, curvatureX: 0.075, curvatureY: 0.075, cornerRadius: 0.035,
        vignette: 0.35, brightness: 1.06, contrast: 1.02, saturation: 1.0, monochrome: 0.0,
        tintR: 1, tintG: 1, tintB: 1, noise: 0.015, hsyncJitter: 0, vsyncDrift: 0,
        chromaticAberration: 0.16, convergenceX: 0, convergenceY: 0, maskType: 0, maskStrength: 0,
        flicker: 0.01, refreshSweep: 0.02, burnIn: 0.03, glassReflection: 0.06, power: 1.0,
    };
    let on = false;
    let elapsed = 0;
    let vsyncPhase = 0;

    return {
        get on() { return on; },
        getParams() { return Object.assign({}, params); },
        setParams(next) {
            params = profiles ? profiles.mergeParams(params, next) : Object.assign(params, next);
        },
        resetPhosphor() { needReset = true; },
        set(v) {
            const next = Boolean(v);
            if (next && !on) needReset = true;
            on = next;
            canvas.hidden = !on;
            frame.toggleAttribute('data-crt-on', on);
        },
        needsContinuousRender() {
            if (!on) return false;
            return params.persistence > 0.001 || params.noise > 0.001 || params.flicker > 0.001 ||
                params.refreshSweep > 0.001 || params.hsyncJitter > 0.001 ||
                params.vsyncDrift > 0.001 || params.power < 0.999;
        },
        draw(cursor, cursorShown, dtSec) {
            if (!on || !source.width || !source.height) return;
            const dt = Math.max(0, Math.min(0.25, Number(dtSec) || 0.016));
            elapsed += dt;
            if (params.vsyncDrift > 0.001) {
                vsyncPhase = (vsyncPhase + dt * params.vsyncDrift * 1.4) % 1.0;
            } else {
                vsyncPhase = 0;
            }
            const w = source.width, h = source.height;
            if (canvas.width !== w || canvas.height !== h) {
                canvas.width = w;
                canvas.height = h;
            }
            ensureFbos(w, h);

            let input = source;
            if (cursor && cursorShown) {
                if (scratch.width !== w || scratch.height !== h) {
                    scratch.width = w;
                    scratch.height = h;
                }
                sctx.drawImage(source, 0, 0);
                sctx.save();
                sctx.globalCompositeOperation = 'difference';
                sctx.fillStyle = '#fff';
                if (Array.isArray(cursor)) {
                    sctx.fillRect(cursor[0] * w, cursor[1] * h, (cursor[2] - cursor[0]) * w, (cursor[3] - cursor[1]) * h);
                } else {
                    sctx.fillRect(cursor.x, cursor.y, cursor.w, cursor.h);
                }
                sctx.restore();
                input = scratch;
            }

            gl.bindBuffer(gl.ARRAY_BUFFER, quad);
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, srcTex);
            gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, input);

            // Pass 1: Phosphor persistence & burn-in update into fbos[1 - ping]
            const dst = 1 - ping;
            gl.bindFramebuffer(gl.FRAMEBUFFER, fbos[dst]);
            gl.viewport(0, 0, w, h);
            gl.useProgram(persistProg);
            gl.enableVertexAttribArray(pLoc.pos);
            gl.vertexAttribPointer(pLoc.pos, 2, gl.FLOAT, false, 0, 0);
            gl.activeTexture(gl.TEXTURE1);
            gl.bindTexture(gl.TEXTURE_2D, fboTex[ping]);
            gl.uniform1i(pLoc.uSrc, 0);
            gl.uniform1i(pLoc.uPrev, 1);
            gl.uniform1f(pLoc.uDt, dt);
            gl.uniform1f(pLoc.uPersistence, params.persistence);
            gl.uniform1f(pLoc.uExcitation, params.excitation);
            gl.uniform3f(pLoc.uDecay, params.decayR, params.decayG, params.decayB);
            gl.uniform1f(pLoc.uReset, needReset ? 1.0 : 0.0);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
            needReset = false;
            ping = dst;

            // Pass 2: CRT tube shader to screen
            gl.bindFramebuffer(gl.FRAMEBUFFER, null);
            gl.viewport(0, 0, w, h);
            gl.useProgram(tubeProg);
            gl.enableVertexAttribArray(tLoc.pos);
            gl.vertexAttribPointer(tLoc.pos, 2, gl.FLOAT, false, 0, 0);
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, fboTex[ping]);
            gl.uniform1i(tLoc.uTex, 0);
            gl.uniform2f(tLoc.uSize, w, h);
            gl.uniform1f(tLoc.uTime, elapsed);
            gl.uniform2f(tLoc.uCurv, params.curvatureX, params.curvatureY);
            gl.uniform1f(tLoc.uCorner, params.cornerRadius);
            gl.uniform1f(tLoc.uBloom, params.bloom);
            gl.uniform1f(tLoc.uScanlines, params.scanlines);
            gl.uniform1f(tLoc.uVignette, params.vignette);
            gl.uniform3f(tLoc.uGrade, params.brightness, params.contrast, params.saturation);
            gl.uniform1f(tLoc.uMono, params.monochrome);
            gl.uniform3f(tLoc.uTint, params.tintR, params.tintG, params.tintB);
            gl.uniform3f(tLoc.uAnalog, params.noise, params.hsyncJitter, vsyncPhase);
            gl.uniform1f(tLoc.uVsyncAmt, params.vsyncDrift);
            gl.uniform3f(tLoc.uOptics, params.chromaticAberration, params.convergenceX, params.convergenceY);
            gl.uniform2f(tLoc.uMask, params.maskType, params.maskStrength);
            gl.uniform4f(tLoc.uTemporal, params.flicker, params.refreshSweep, params.burnIn, params.glassReflection);
            gl.uniform1f(tLoc.uPower, params.power);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        },
    };
}
