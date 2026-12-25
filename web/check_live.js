// Verifies web/live.js hidden <textarea> IME bridge, ● LIVE playhead split,
// 3D/lens/CRT (col, row, subcellQ4) raycasting, 10B UP_MOUSE (0x30) framing,
// and terminal-owned mouse/wheel non-interception when !mouseReporting().
'use strict';
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

function makeEl(tag) {
    const listeners = new Map(), attrs = new Map(), children = [];
    return {
        tag, dataset: {}, style: {}, value: '', textContent: '', children,
        setAttribute: (k, v) => attrs.set(k, v),
        getAttribute: (k) => attrs.get(k),
        getBoundingClientRect: () => ({ left: 0, top: 0, width: 800, height: 480 }),
        appendChild: (c) => children.push(c),
        remove: () => {},
        focus: () => {},
        addEventListener: (ev, fn) => {
            if (!listeners.has(ev)) listeners.set(ev, []);
            listeners.get(ev).push(fn);
        },
        removeEventListener: (ev, fn) => {
            const list = listeners.get(ev);
            if (!list) return;
            const i = list.indexOf(fn);
            if (i >= 0) list.splice(i, 1);
        },
        dispatch: (ev, obj) => {
            for (const fn of (listeners.get(ev) || [])) fn(obj || {});
        },
    };
}

let rendered = 0, snapped = 0, mouseModeOn = false;
const liveSource = { f: { rows: 24, cols: 80, active: 0, s: [[], []], extra: [0,0,0,0,0,0], mouseMode: 0 } };
const inputs = [];
const sandbox = {
    fzstd: { decompress: (b) => b },
    thStream: {
        createClient: () => ({
            source: liveSource,
            mouseReporting: () => mouseModeOn,
            feed: () => [],
        }),
        createMouseLink: () => ({
            hasPending: () => false,
            flushPacket: () => null,
            push: () => false,
        }),
        encodeClientHello: () => new Uint8Array([1]),
        encodeKeyInput: (k) => ({ kind: 'key', k }),
        encodePasteInput: (t) => ({ kind: 'paste', t }),
        encodeResizeInput: (r, c) => ({ kind: 'resize', r, c }),
        encodeRawInput: (raw) => ({ kind: 'raw', raw }),
    },
    document: { body: makeEl('body'), createElement: makeEl },
    window: makeEl('window'),
    requestAnimationFrame: (fn) => { fn(); return 1; },
    cancelAnimationFrame: () => {},
    setTimeout,
    clearTimeout,
};
vm.createContext(sandbox);
vm.runInContext(fs.readFileSync(__dirname + '/live.js', 'utf8'), sandbox);

const root = makeEl('div');
const frame = makeEl('div');
const crt = { on: true, screenUv: (nx, ny) => [nx, ny] };
const session = sandbox.thLive(
    {
        root, frame, crt,
        hooks: {
            currentFrame: () => ({ rows: 24, cols: 80 }),
            setLiveSource: () => {},
            renderLive: () => { rendered += 1; },
        },
    },
    {
        protocol: 'pinot',
        onInput: (pkt, meta) => inputs.push({ pkt, meta }),
        onLiveSnap: () => { snapped += 1; },
    },
    () => {}
);

assert(session.ime && session.ime.dataset.pinotIme === '1', 'hidden textarea IME missing');
assert(session.liveButton && session.liveButton.dataset.liveState === 'live', 'live button missing');
assert.strictEqual(session.liveButton.hidden, true, 'live indicator must be hidden while live');

session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1);

// Verify subcellQ4 raycasting (nx=0.125 -> col 10.0, ny=0.25 -> row 6.0; mid-cell offset -> non-zero q4).
const pos = session.cellFromPointer({ clientX: 105, clientY: 130 });
assert.strictEqual(pos.col, 10);
assert.strictEqual(pos.row, 6);
assert.strictEqual(pos.subcellQ4, (8 << 4) | 8);

// Terminal-owned default when !mouseReporting(): wheel MUST NOT call preventDefault() or emit packet.
let prevented = false;
const preCount = inputs.length;
frame.dispatch('wheel', { clientX: 105, clientY: 130, deltaY: -10, preventDefault: () => { prevented = true; }, stopImmediatePropagation: () => {} });
assert.strictEqual(prevented, false, 'wheel stolen while !mouseReporting()');
assert.strictEqual(inputs.length, preCount, 'wheel leaked to PTY while !mouseReporting()');

// When ?1006h ONLY is active (mouseMode = 0x08), reporting is still OFF: must NOT steal mousedown or wheel.
liveSource.f.mouseMode = 0x08;
mouseModeOn = true; // even if fallback flag were set, pinot mouseMode & 0x07 === 0 gates reporting
let sgrPrevented = false;
const sgrPre = inputs.length;
frame.dispatch('wheel', { clientX: 105, clientY: 130, deltaY: -10, preventDefault: () => { sgrPrevented = true; }, stopImmediatePropagation: () => {} });
frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 0, preventDefault: () => { sgrPrevented = true; } });
assert.strictEqual(sgrPrevented, false, '?1006h-only must not steal wheel or mousedown');
assert.strictEqual(inputs.length, sgrPre, '?1006h-only must not emit mouse packets');

// Local selection drag retains ownership even if child enables ?1002h + ?1006h mid-drag.
liveSource.f.mouseMode = 0x0a;
liveSource.f.extra[5] = 2 << 3;
sandbox.window.dispatch('mousemove', { clientX: 125, clientY: 130 });
frame.dispatch('wheel', { clientX: 125, clientY: 130, deltaY: 10, preventDefault: () => { sgrPrevented = true; }, stopImmediatePropagation: () => {} });
sandbox.window.dispatch('mouseup', { clientX: 125, clientY: 130, button: 0 });
assert.strictEqual(sgrPrevented, false, 'local drag must keep wheel local when child enables mouse mid-drag');
assert.strictEqual(inputs.length, sgrPre, 'local drag must not leak move/release to child');

// When mouseReporting() IS active (?1000h | ?1006h = 0x09), UP_MOUSE encodes exact deployed wire layout:
// [0x30, 8, kind(0=Move,1=Press,2=Release), button(0=L,1=M,2=R,3=None), mods, subcellQ4, col:u16LE, row:u16LE].
liveSource.f.mouseMode = 0x09;
liveSource.f.extra[5] = 1 << 3;
frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 0, preventDefault: () => {} });
const pkt = inputs[inputs.length - 1].pkt;
assert.deepStrictEqual(
    Array.from(pkt),
    [0x30, 0x08, 0x01, 0x00, 0x00, 0x88, 0x0a, 0x00, 0x06, 0x00],
    'exact left-press UP_MOUSE vector mismatch'
);

// Child disables reporting mid-drag: paired Release MUST still be emitted!
liveSource.f.mouseMode = 0x00;
mouseModeOn = false;
sandbox.window.dispatch('mouseup', { clientX: 125, clientY: 130, button: 0 });
const rel = inputs[inputs.length - 1].pkt;
assert.strictEqual(rel[2], 2, 'Release kind must be 2');
assert.strictEqual(rel[3], 0, 'Left release button must be 0');

// Free move encodes kind=0, button=3 (None).
liveSource.f.mouseMode = 0x0c; // ?1003h | ?1006h
liveSource.f.extra[5] = 2 << 3;
sandbox.window.dispatch('mousemove', { clientX: 105, clientY: 130 });
const mov = inputs[inputs.length - 1].pkt;
assert.strictEqual(mov[2], 0, 'Move kind must be 0');
assert.strictEqual(mov[3], 3, 'Unpressed Move button must be 3 (None)');

// Asymmetric subcell Q4 (high nibble = X, low nibble = Y), middle/right buttons, drag, and 4 wheel directions.
liveSource.f.mouseMode = 0x0a; // ?1002h | ?1006h
liveSource.f.extra[5] = 1 << 3;
frame.dispatch('mousedown', { clientX: 109, clientY: 122, button: 1, preventDefault: () => {} });
const midPress = Array.from(inputs[inputs.length - 1].pkt);
assert.strictEqual(midPress[2], 1, 'Middle press kind');
assert.strictEqual(midPress[3], 1, 'Middle button');
assert.strictEqual(midPress[5], 0xe1, 'Asymmetric Q4 must pack fx=14 high, fy=1 low');
sandbox.window.dispatch('mousemove', { clientX: 119, clientY: 122 });
const dragPkt = Array.from(inputs[inputs.length - 1].pkt);
assert.strictEqual(dragPkt[2], 0, 'Drag kind must be 0 (Move)');
assert.strictEqual(dragPkt[3], 1, 'Drag must carry held middle button=1');
sandbox.window.dispatch('mouseup', { clientX: 119, clientY: 122, button: 1 });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 2, 'Middle release kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 1, 'Middle release button');

frame.dispatch('mousedown', { clientX: 105, clientY: 130, button: 2, preventDefault: () => {} });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 1, 'Right press kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 2, 'Right button');
sandbox.window.dispatch('mouseup', { clientX: 105, clientY: 130, button: 2 });
assert.strictEqual(inputs[inputs.length - 1].pkt[2], 2, 'Right release kind');
assert.strictEqual(inputs[inputs.length - 1].pkt[3], 2, 'Right release button');

const wheels = [
    [{ deltaY: -10 }, 3],
    [{ deltaY: 10 }, 4],
    [{ deltaX: -10 }, 5],
    [{ deltaX: 10 }, 6],
];
for (const [ev, wantKind] of wheels) {
    frame.dispatch('wheel', { clientX: 105, clientY: 130, ...ev, preventDefault: () => {}, stopImmediatePropagation: () => {} });
    const wp = inputs[inputs.length - 1].pkt;
    assert.strictEqual(wp[2], wantKind, `wheel kind ${wantKind}`);
    assert.strictEqual(wp[3], 3, 'wheel button must be 3 (None)');
}

// Coordinates > 255 encode as little-endian u16 (col=300=0x012c, row=270=0x010e).
const wideRoot = makeEl('div');
const wideFrame = makeEl('div');
wideFrame.getBoundingClientRect = () => ({ left: 0, top: 0, width: 4000, height: 3000 });
const wideSource = { f: { rows: 300, cols: 400, active: 0, s: [[], []], extra: [0,0,0,0,0,0], mouseMode: 0x09 } };
const wideInputs = [];
sandbox.thStream.createClient = () => ({ source: wideSource, mouseReporting: () => true, feed: () => [] });
const wideSession = sandbox.thLive(
    {
        root: wideRoot, frame: wideFrame, crt: { on: false },
        hooks: { currentFrame: () => ({ rows: 300, cols: 400 }), setLiveSource: () => {}, renderLive: () => {} },
    },
    { protocol: 'pinot', onInput: (p) => wideInputs.push(p) },
    () => {}
);
wideFrame.dispatch('mousedown', { clientX: 3005, clientY: 2705, button: 0, preventDefault: () => {} });
assert.deepStrictEqual(
    Array.from(wideInputs[wideInputs.length - 1].slice(6, 10)),
    [0x2c, 0x01, 0x0e, 0x01],
    'col/row > 255 must encode as LE u16'
);
wideSession.detach();

session.detachLive();
assert.strictEqual(session.isLive(), false);
assert.strictEqual(session.liveButton.hidden, false, 'live indicator must show when detached');
session.feed(new Uint8Array([0]));
assert.strictEqual(rendered, 1);
session.ime.dispatch('compositionend', { data: '日本語' });
assert.strictEqual(session.isLive(), true);
assert.strictEqual(session.liveButton.hidden, true, 'live indicator must hide after returning to live');
assert.strictEqual(snapped, 1);
assert.strictEqual(inputs[inputs.length - 1].meta.text, '日本語');

session.detach();

// === Wave 10 Unified Pinot Live Player Tests ===
const codecMod = require('./pinot_codec.js');
const wireMod = require('./pinot_wire.js');
const pinotMod = require('./pinot_reader.js');
const { encodeTimedFrame, encodeUpPaste, encodeCtrlLive, encodeCtrlSeek, encodeCtrlResize, createDecoder, TIMED_KIND, TAG, MAX_REASSEMBLED } = wireMod;

// 1) DN_FRAG (0x07) multi-fragment reassembly + interleaved DN_EVENT + >32 MiB reject.
{
    const dec = createDecoder();
    const full = new Uint8Array([0, 1, 2, 3, 4, 5, 6, 7]);
    const mkFrag = (origTag, tid, total, off, slice) => {
        const p = new Uint8Array(13 + slice.length);
        const dv = new DataView(p.buffer);
        p[0] = origTag;
        dv.setUint32(1, tid, true);
        dv.setUint32(5, total, true);
        dv.setUint32(9, off, true);
        p.set(slice, 13);
        return wireMod.packEnv(TAG.DN_FRAG, p);
    };
    const f0 = mkFrag(TAG.DN_FRAME, 9, 8, 0, full.subarray(0, 4));
    const bell = wireMod.packEnv(TAG.DN_EVENT, new Uint8Array([0]));
    const f1 = mkFrag(TAG.DN_FRAME, 9, 8, 4, full.subarray(4, 8));
    const m1 = dec.feed(f0);
    assert.strictEqual(m1.length, 0);
    assert.strictEqual(dec.hasPendingFrag(), true);
    const m2 = dec.feed(bell);
    assert.strictEqual(m2.length, 1);
    assert.strictEqual(m2[0].type, 'event');
    assert.strictEqual(m2[0].event, 'bell');
    const m3 = dec.feed(f1);
    assert.strictEqual(m3.length, 1);
    assert.strictEqual(m3[0].type, 'frame');
    assert.deepStrictEqual(Array.from(m3[0].bytes), [0, 1, 2, 3, 4, 5, 6, 7]);
    assert.strictEqual(dec.hasPendingFrag(), false);

    // Oversized >32 MiB fragment header MUST throw.
    const bad = mkFrag(TAG.DN_TIMED_FRAME, 10, MAX_REASSEMBLED + 1, 0, new Uint8Array([1]));
    assert.throws(() => dec.feed(bad), /32 MiB/);
}

// 2) DN_TIMED_FRAME Live, SeekPreview isolation, LiveResync atomic restore, silent gap abs_tick, lineCreatedBeat.
function makeKfBytes(lineText, lh = 1) {
    const t = new TextEncoder().encode(lineText);
    const hdr = [0x01, lh, t.length, 0x00, 0x00, 0x04, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    const ops = [0x00, t.length, 0x01, 0x01, 0x01, (t.length << 3) | 0x01, ...t];
    return Uint8Array.from([...hdr, ...ops]);
}
function makeAppendBeatBytes(lineText) {
    const t = new TextEncoder().encode(lineText);
    return Uint8Array.from([0, 1, t.length, 0x01, 0x01, 0x01, (t.length << 3) | 0x01, ...t]);
}
{
    const psandbox = {
        fzstd: { decompress: (b) => b },
        thPinotCodec: codecMod,
        thPinotWire: wireMod,
        thPinotRecording: pinotMod,
        thStream: sandbox.thStream,
        document: { body: makeEl('body'), createElement: makeEl },
        window: makeEl('window'),
        requestAnimationFrame: (fn) => { fn(); return 1; },
        cancelAnimationFrame: () => {},
        setTimeout, clearTimeout,
    };
    vm.createContext(psandbox);
    vm.runInContext(fs.readFileSync(__dirname + '/live.js', 'utf8'), psandbox);

    const pRoot = makeEl('div'), pFrame = makeEl('div');
    const sent = [], renderedSrcs = [], timelineEnds = [];
    const ps = psandbox.thLive(
        {
            root: pRoot, frame: pFrame, crt: { on: false },
            hooks: {
                currentFrame: () => ps.pinot.displaySource().f,
                setLiveSource: () => {},
                renderLive: (src) => renderedSrcs.push(src),
                onLiveTimeline: (endSec) => timelineEnds.push(endSec),
            },
        },
        { protocol: 'pinot', resizeOwner: false, rows: 4, cols: 20, onInput: (p, m) => sent.push({ p: Array.from(p), m }) },
        () => {}
    );

    // Resync at beat 0 with "INIT".
    ps.feed(encodeTimedFrame(TIMED_KIND.LIVE_RESYNC, 0, 1, new Uint8Array(0), makeKfBytes('INIT', 1)));
    assert.strictEqual(ps.pinot.getLine(0).text, 'INIT');
    assert.strictEqual(ps.pinot.lineCreatedBeat.get(0), 0);

    // Live beat after 10s silent gap (beat 160 -> tick 10240).
    ps.feed(encodeTimedFrame(TIMED_KIND.LIVE, 160 * 64, 1, new Uint8Array(0), makeAppendBeatBytes('AFTER_GAP')));
    assert.strictEqual(ps.pinot.getLine(1).text, 'AFTER_GAP');
    assert.strictEqual(ps.pinot.lineCreatedBeat.get(1), 160);
    assert(ps.pinot.endNs >= 161 * codecMod.BEAT_NS);

    sent.length=0;
    ps.seek(0);
    assert.strictEqual(sent.length,0,'a received target must not issue CTRL_SEEK');
    assert.strictEqual(ps.pinot.displaySource().logicalHead,1);
    assert.strictEqual(ps.pinot.displaySource().getLine(0).text,'INIT');
    assert.strictEqual(ps.pinot.logicalHead,2);
    ps.snapLive();

    // SeekPreview must stay isolated & NOT mutate live baseline or endNs.
    const endBefore = ps.pinot.endNs;
    ps.feed(encodeTimedFrame(TIMED_KIND.SEEK_PREVIEW, 0, 1, new Uint8Array(0), makeKfBytes('OLD_PREVIEW', 1)));
    assert.strictEqual(ps.isLive(), false);
    assert.strictEqual(ps.pinot.displaySource().getLine(0).text, 'OLD_PREVIEW');
    assert.strictEqual(ps.pinot.getLine(0).text, 'INIT', 'SeekPreview mutated live baseline');
    assert.strictEqual(ps.pinot.getLine(1).text, 'AFTER_GAP', 'SeekPreview erased live line');
    assert.strictEqual(ps.pinot.endNs, endBefore);

    // Live beat while detached still advances live baseline + timeline!
    ps.feed(encodeTimedFrame(TIMED_KIND.LIVE, 200 * 64, 1, new Uint8Array(0), makeAppendBeatBytes('WHILE_DETACHED')));
    assert.strictEqual(ps.pinot.getLine(2).text, 'WHILE_DETACHED');
    assert.strictEqual(ps.pinot.lineCreatedBeat.get(2), 200);
    assert(timelineEnds[timelineEnds.length - 1] >= (201 * codecMod.BEAT_NS) / 1e9);

    // Detached-to-LIVE single-forward rule: typing IME text emits CTRL_LIVE + EXACTLY 1x UP_TEXT.
    sent.length = 0;
    ps.ime.dispatch('compositionend', { data: 'hi' });
    assert.strictEqual(ps.isLive(), true);
    assert.strictEqual(sent.length, 2, 'detached IME must emit CTRL_LIVE + 1x UP_TEXT only');
    assert.deepStrictEqual(sent[0].p, Array.from(encodeCtrlLive()));
    assert.strictEqual(sent[1].p[0], TAG.UP_TEXT);

    // ?2004h paste sanitization strips embedded ESC[201~.
    const pPkt = encodeUpPaste('ok\x1b[201~evil');
    assert.strictEqual(new TextDecoder().decode(pPkt.subarray(2)), 'okevil');

    // >1 MiB UP_PASTE fragments cleanly via DN_FRAG and round-trips via createDecoder();
    // >MAX_PASTE_BYTES is rejected explicitly before sending.
    const bigN = wireMod.MAX_WIRE_PAYLOAD + 1;
    const bigPkts = wireMod.encodeUpPastePackets('a'.repeat(bigN));
    assert(Array.isArray(bigPkts) && bigPkts.length === 2, '1 MiB+1 paste must split into 2 DN_FRAG packets');
    const bigCat = wireMod.encodeUpPaste('a'.repeat(bigN));
    const pasteDec = wireMod.createDecoder();
    const gotBig = pasteDec.feed(bigCat);
    assert.strictEqual(gotBig.length, 1);
    assert.strictEqual(gotBig[0].type, 'paste');
    assert.strictEqual(gotBig[0].bytes.length, bigN);
    assert.strictEqual(wireMod.encodeUpPaste('a'.repeat(wireMod.MAX_PASTE_BYTES + 1)), null);
    assert.strictEqual(wireMod.encodeUpPastePackets('a'.repeat(wireMod.MAX_PASTE_BYTES + 1)), null);
    // Live UI rejects oversized paste without emitting, keeping next key working.
    sent.length = 0;
    const bigStr = 'b'.repeat(wireMod.MAX_PASTE_BYTES + 1);
    const rootEl = ps.root || null;
    void rootEl;
    const pTestEl = makeEl('div');
    const ps2 = psandbox.thLive(
        { root: pTestEl, frame: makeEl('div'), crt: { on: false }, hooks: { currentFrame: () => ps2.pinot.displaySource().f, setLiveSource: () => {}, renderLive: () => {} } },
        { protocol: 'pinot', rows: 24, cols: 80, onInput: (p) => sent.push(p) },
        () => {}
    );
    pTestEl.dispatch('paste', { clipboardData: { getData: () => bigStr }, preventDefault() {} });
    assert.strictEqual(sent.length, 0, 'oversized paste must not emit');
    ps2.ime.dispatch('compositionend', { data: '!' });
    assert.strictEqual(sent.length, 1);
    assert.strictEqual(sent[0][0], TAG.UP_TEXT);
    assert.strictEqual(sent[0][2], '!'.charCodeAt(0));
    ps2.detach();

    // resizeOwner gating: false emits NOTHING; true emits CTRL_RESIZE when live, blocks when detached.
    sent.length = 0;
    ps.sendResize(30, 100);
    assert.strictEqual(sent.length, 0, 'resizeOwner=false must never emit CTRL_RESIZE');
    ps.detach();

    const rSent = [];
    const rs = psandbox.thLive(
        { root: makeEl('div'), frame: makeEl('div'), crt: { on: false }, hooks: { currentFrame: () => rs.pinot.displaySource().f, setLiveSource: () => {}, renderLive: () => {} } },
        { protocol: 'pinot', resizeOwner: true, rows: 24, cols: 80, onInput: (p) => rSent.push(Array.from(p)) },
        () => {}
    );
    rs.sendResize(30, 100);
    assert.strictEqual(rSent.length, 1);
    assert.deepStrictEqual(rSent[0], Array.from(encodeCtrlResize(30, 100)));
    rs.sendResize(30, 100);
    assert.strictEqual(rSent.length, 1, 'duplicate resize must be suppressed');
    rs.seek(1.0);
    assert.deepStrictEqual(rSent[1], Array.from(encodeCtrlSeek(1024)));
    rs.sendResize(40, 120);
    assert.strictEqual(rSent.length, 2, 'detached client must not emit CTRL_RESIZE');
    rs.detach();

    // Live search snapshot carries lineCreatedBeat timestamps & sessionGen increments on live frames.
    const snap = ps.pinot.exportSearchSnapshot();
    assert.strictEqual(snap.lines.find(l => l.text === 'AFTER_GAP').at, 160 * codecMod.BEAT_NS);
    assert.strictEqual(snap.lines.find(l => l.text === 'WHILE_DETACHED').at, 200 * codecMod.BEAT_NS);
    assert(snap.sessionGen >= 4);

    // Search worker (sessionGen, queryGen) cancellation test.
    const swSrc = ['mouse', 'chunk', 'reader', 'pinot_cells', 'pinot_codec', 'pinot_step', 'search_dedup', 'pinot_reader', 'history', 'search_worker']
        .map(n => fs.readFileSync(__dirname + '/' + n + '.js', 'utf8')).join('\n');
    const swSelf = {}, posted = [];
    let swChan;
    class TestChan extends require('node:worker_threads').MessageChannel { constructor() { super(); swChan = this; } }
    vm.runInNewContext(swSrc + '\nthSearchWorker()', {
        self: swSelf, TextDecoder, TextEncoder, atob, MessageChannel: TestChan,
        fzstd: require('./fzstd.js'), postMessage: (v) => posted.push(v),
    });
    swSelf.onmessage({ data: { generation: 7, sessionGen: snap.sessionGen, height: 10, query: 'aftergap', scope: { start: 0, end: snap.endNs, center: 0 }, source: { liveSnapshot: snap } } });
    swChan.port1.close(); swChan.port2.close();
    const last = posted[posted.length - 1];
    assert.strictEqual(last.generation, 7);
    assert.strictEqual(last.sessionGen, snap.sessionGen);
    assert.strictEqual(last.count, 1);
    assert.strictEqual(last.rows[0].at, 160 * codecMod.BEAT_NS);

    // Live timecode readout formats elapsed/duration instead of literal 'LIVE'.
    const liveUi = {seek: {max: 0, value: 0, disabled: false, style: {setProperty() {}}}, jog: {setDisabled() {}}, time: {value: ''}};
    psandbox.thFormatTimePair = (a, b) => `${Math.floor(a)}s/${Math.floor(b)}s`;
    const syncRes = psandbox.thSyncLiveTimeline(liveUi, 12.5, true, 0, 10, 1);
    assert.strictEqual(syncRes.duration, 12.5);
    assert.strictEqual(liveUi.time.value, '12s/12s');

    // Live history backfill: LIVE_RESYNC with lh=100, 1 inline line -> emits CTRL_HISTORY(beforeLine=99).
    const hSent = [];
    const hs = psandbox.thLive(
        {root: makeEl('div'), frame: makeEl('div'), crt: {on: false}, hooks: {currentFrame: () => hs.pinot.displaySource().f, setLiveSource: () => {}, renderLive: () => {}}},
        {protocol: 'pinot', resizeOwner: false, rows: 4, cols: 20, onInput: (p) => hSent.push(Array.from(p))},
        () => {}
    );
    hs.feed(encodeTimedFrame(TIMED_KIND.LIVE_RESYNC, 640, 1, new Uint8Array(0), makeKfBytes('TAIL', 100)));
    assert.strictEqual(hs.pinot.minLoadedLine, 99);
    assert.strictEqual(hSent.length, 1, 'initial LIVE_RESYNC with missing history must emit CTRL_HISTORY');
    assert.strictEqual(hSent[0][0], TAG.CTRL_HISTORY);
    hs.detach();

    // Verify thControls flat-terminal lock + reset & thSurface wheel no longer hijacks zoom.
    const lensMod = require('./lens.js');
    const cPort = {style: {}, getBoundingClientRect: () => ({left: 0, top: 0, width: 1000, height: 600}), addEventListener() {}};
    const cRoot = makeEl('div');
    cRoot.dataset = {views: '1', viewMode: 'terminal'};
    cRoot.hasAttribute = () => false;
    cRoot.querySelector = (s) => (s === '[data-zoom]' ? {value: '0', setAttribute() {}} : s === '[data-fit-toggle]' ? {title: '', setAttribute() {}} : null);
    const cLens = lensMod(cRoot, {parentElement: cPort, style: {}}, () => {});
    cLens.set(1.2, 0);
    assert.strictEqual(cLens.zoom, 0, 'flat terminal mode must stay locked at 1x');
    cRoot.dataset.viewMode = 'monitor';
    cLens.pose(0.6, 0.1, -0.05, 0);
    assert(Math.abs(cLens.zoom - 0.6) < 1e-9 && Math.abs(cLens.x - 0.1) < 1e-9);
    cRoot.dataset.viewMode = 'terminal';
    cLens.pose(0.6, 0.1, -0.05, 0);
    assert.strictEqual(cLens.zoom, 0);
    assert.strictEqual(cLens.x, 0);
    assert.strictEqual(cLens.y, 0);
}

console.log('check_live: PASS');
