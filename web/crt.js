// The CRT look for web/player.js: the player's canvas drawn again through
// WebGL, as a curved tube with scanlines, a soft glow, colour fringes and
// dark corners. The player still draws every frame on its own canvas; this
// one copies it, so the recording and its reader are not involved.
// thCrt(frame, source) returns null when the browser has no WebGL.
function thCrt(frame, source) {
    'use strict';
    const canvas = document.createElement('canvas');
    canvas.dataset.crt = '';
    const gl = canvas.getContext('webgl', {alpha: false, antialias: false});
    if (!gl) return null;

    const vertexShader = `
        attribute vec2 corner;
        varying vec2 at;
        void main() {
            at = corner * 0.5 + 0.5;
            gl_Position = vec4(corner, 0.0, 1.0);
        }`;
    // at: the place on the tube, 0 to 1, top left at (0, 1). bend() finds
    // the place on the flat screen that shows there: the farther from the
    // middle, the farther out, so the picture bulges toward the viewer.
    const fragmentShader = `
        precision mediump float;
        uniform sampler2D screen;
        uniform vec2 size;
        uniform vec4 cursor;
        uniform float cursorShown;
        varying vec2 at;
        vec2 bend(vec2 p) {
            p = p * 2.0 - 1.0;
            vec2 pull = abs(p.yx) / vec2(6.0, 4.5);
            p += p * pull * pull;
            return p * 0.5 + 0.5;
        }
        vec3 pixel(vec2 p) {
            vec2 onScreen = vec2(p.x, 1.0 - p.y);
            vec3 c = texture2D(screen, onScreen).rgb;
            bool on = onScreen.x >= cursor.x && onScreen.x < cursor.z && onScreen.y >= cursor.y && onScreen.y < cursor.w;
            return on && cursorShown > 0.5 ? 1.0 - c : c;
        }
        void main() {
            // A black margin inside the tube, as a real one has.
            vec2 p = (bend(at) - 0.5) * 1.06 + 0.5;
            if (p.x < 0.0 || p.x > 1.0 || p.y < 0.0 || p.y > 1.0) {
                gl_FragColor = vec4(0.0, 0.0, 0.0, 1.0);
                return;
            }
            vec2 step = 1.0 / size;
            vec3 c = vec3(pixel(p + vec2(step.x, 0.0)).r, pixel(p).g, pixel(p - vec2(step.x, 0.0)).b);
            vec3 glow = (pixel(p + vec2(2.0 * step.x, 0.0)) + pixel(p - vec2(2.0 * step.x, 0.0)) +
                         pixel(p + vec2(0.0, 2.0 * step.y)) + pixel(p - vec2(0.0, 2.0 * step.y))) * 0.25;
            c += glow * 0.3;
            float scan = 0.82 + 0.18 * sin(gl_FragCoord.y * 2.0944);
            float edge = 16.0 * at.x * at.y * (1.0 - at.x) * (1.0 - at.y);
            c *= scan * pow(edge, 0.22) * 1.12;
            gl_FragColor = vec4(c, 1.0);
        }`;
    const program = gl.createProgram();
    for (const [type, text] of [[gl.VERTEX_SHADER, vertexShader], [gl.FRAGMENT_SHADER, fragmentShader]]) {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, text);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) return null;
        gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
    gl.useProgram(program);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const corner = gl.getAttribLocation(program, 'corner');
    gl.enableVertexAttribArray(corner);
    gl.vertexAttribPointer(corner, 2, gl.FLOAT, false, 0, 0);
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    const where = name => gl.getUniformLocation(program, name);
    const size = where('size'), cursor = where('cursor'), cursorShown = where('cursorShown');

    let on = false;
    return {
        set(value) {
            on = value;
            if (on) frame.append(canvas);
            else canvas.remove();
            frame.toggleAttribute('data-crt-on', on);
        },
        // Draws the player's canvas through the tube. cursor: its cell as
        // fractions of the screen, [left, top, right, bottom], and shown.
        draw(box, shown) {
            if (!on) return;
            if (canvas.width !== source.width || canvas.height !== source.height) {
                canvas.width = source.width;
                canvas.height = source.height;
                gl.viewport(0, 0, canvas.width, canvas.height);
            }
            gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, source);
            gl.uniform2f(size, canvas.width, canvas.height);
            gl.uniform4f(cursor, box[0], box[1], box[2], box[3]);
            gl.uniform1f(cursorShown, shown ? 1 : 0);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        },
    };
}
