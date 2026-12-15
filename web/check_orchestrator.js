// Verifies web/orchestrator.js: presentation-clock independence, control visibility,
// CRT interpolation, aspect-ratio cues, viewer handoff, and multi-segment sequencing.
'use strict';
const assert = require('assert');
const crtProfiles = require('./crt_profiles.js');
const thOrchestrator = require('./orchestrator.js');

function makeHost() {
    const log = [];
    let params = crtProfiles.resolveProfile('classic');
    let crtOn = false;
    let aspect = '4:3';
    let controlsVisible = true;
    let showBtn = false;
    let playing = false;
    let rate = 1;
    let recTime = 0;
    let segIdx = 0;
    return {
        log,
        getState: () => ({params, crtOn, aspect, controlsVisible, showBtn, playing, rate, recTime, segIdx}),
        play() { playing = true; log.push(['play']); },
        pause() { playing = false; log.push(['pause']); },
        setSpeed(r) { rate = r; log.push(['speed', r]); },
        setJog(r) { rate = r; log.push(['jog', r]); },
        seekSec(s) { recTime = s; log.push(['seek', s]); },
        setAspect(m) { aspect = crtProfiles.normalizeAspect(m); log.push(['aspect', aspect]); },
        setControlsVisible(v) { controlsVisible = v; log.push(['controls', v]); },
        setShowControlsButton(v) { showBtn = v; log.push(['showBtn', v]); },
        isCrtEnabled: () => crtOn,
        setCrtEnabled(v) { crtOn = v; params.enabled = v; log.push(['crt', v]); },
        getCrtParams: () => Object.assign({}, params),
        setCrtParams(p) { params = crtProfiles.mergeParams(params, p); },
        setCrtProfile(id, p) { params = Object.assign({}, p); crtOn = p.enabled; log.push(['profile', id]); },
        loadSegment(i, seg) { segIdx = i; log.push(['segment', i, seg.id || i]); },
    };
}

// 1. Presentation-clock independence across recording rewind/seek + CRT interpolation + aspect + handoff
{
    const host = makeHost();
    const orch = thOrchestrator({
        controlVisibility: 'on-complete',
        actions: [
            {at: 0.0, action: 'crt-power-on', profile: 'ibm-3278', duration: 2.0},
            {at: 0.0, action: 'aspect', mode: '4x3'},
            {at: 1.0, action: 'jog', rate: -4.0},
            {at: 1.5, action: 'seek', time: 0.0},
            {at: 2.0, action: 'crt-profile', profile: 'amber', duration: 1.0},
            {at: 2.0, action: 'aspect', mode: 'fit-browser'},
            {at: 3.5, action: 'handoff'},
        ],
    }, host, crtProfiles);

    orch.start();
    assert.strictEqual(host.getState().controlsVisible, false);
    assert.strictEqual(host.getState().crtOn, true);
    assert.strictEqual(host.getState().aspect, '4:3');
    assert(host.getState().params.power < 0.05);

    orch.tick(1.0);
    assert(host.getState().params.power > 0.4 && host.getState().params.power < 0.6);
    assert.strictEqual(host.getState().rate, -4);

    // Seek back to 0 at presTime = 1.5 must NOT re-trigger t=0 or t=1 cues
    orch.tick(0.5);
    assert.strictEqual(host.getState().recTime, 0);
    assert.strictEqual(host.log.filter((e) => e[0] === 'jog').length, 1);

    // Midway through ibm-3278 -> amber interpolation (presTime = 2.5)
    orch.tick(1.0);
    assert.strictEqual(host.getState().aspect, 'fit-browser');
    assert(host.getState().params.tintR > 0.5 && host.getState().params.tintR < 0.7);

    // Complete handoff at presTime = 3.5 reveals controls
    orch.tick(1.0);
    assert.strictEqual(orch.isCompleted(), true);
    assert.strictEqual(host.getState().controlsVisible, true);
}

// 2. 'button' visibility mode + viewer takeover
{
    const host = makeHost();
    const orch = thOrchestrator({controlVisibility: 'button'}, host, crtProfiles);
    orch.start();
    assert.strictEqual(host.getState().controlsVisible, false);
    assert.strictEqual(host.getState().showBtn, true);
    orch.takeControl();
    assert.strictEqual(orch.isActive(), false);
    assert.strictEqual(orch.hasViewerControl(), true);
    assert.strictEqual(host.getState().controlsVisible, true);
    assert.strictEqual(host.getState().showBtn, false);
}

// 3. Multi-segment sequencing with per-segment CRT profiles, aspect ratios, and transitions
{
    const host = makeHost();
    const orch = thOrchestrator({
        controlVisibility: 'hidden',
        segments: [
            {id: 'mainframe', startSec: 0, endSec: 5, speed: 1, crtProfile: 'ibm-3278', aspect: '4:3'},
            {id: 'workstation', startSec: 2, endSec: 10, speed: 2, crtProfile: 'svga', aspect: 'fit-browser', transition: {type: 'static', durationSec: 0.4}},
        ],
    }, host, crtProfiles);
    orch.start();
    assert.strictEqual(orch.currentSegment(), 0);
    assert.strictEqual(host.getState().aspect, '4:3');
    assert.strictEqual(orch.onSegmentEnded(), true);
    assert.strictEqual(orch.currentSegment(), 1);
    assert.strictEqual(host.getState().aspect, 'fit-browser');
    assert.strictEqual(host.getState().rate, 2);
    assert.strictEqual(host.getState().recTime, 2);
    orch.tick(0.5);
    assert.strictEqual(orch.onSegmentEnded(), false);
    assert.strictEqual(orch.isCompleted(), true);
    assert.strictEqual(host.getState().controlsVisible, false);
}

console.log('check_orchestrator: PASS');
