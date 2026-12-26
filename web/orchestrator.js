// Presentation-clock orchestrator and multi-segment composition engine for the HTML player.
// Presentation time advances independently of recording playback time so seeks, rewinds,
// and direction changes never re-trigger presentation actions.
(function (root) {
    'use strict';

    function easeInOut(t) {
        const u = Math.max(0, Math.min(1, t));
        return u * u * (3 - 2 * u);
    }

    function thOrchestrator(config, host, crtProfiles) {
        const cfg = config && typeof config === 'object' ? config : {};
        const segments = Array.isArray(cfg.segments) && cfg.segments.length ? cfg.segments : null;
        const baseVisibility = cfg.controlVisibility || 'always';
        const loopPresentation = Boolean(cfg.loop);
        let visibility = baseVisibility;
        let presTime = 0;
        let active = true;
        let completed = false;
        let viewerControl = false;
        let segmentIndex = 0;
        let cueQueue = [];
        let nextCue = 0;
        let tweens = [];
        let bursts = [];

        function normalizeCues(list, offsetSec) {
            if (!Array.isArray(list)) return [];
            return list.map((c, idx) => ({
                at: Math.max(0, (Number(c.at) || 0) + offsetSec),
                order: idx,
                raw: c,
            }));
        }

        function sortQueue() {
            cueQueue.sort((a, b) => (a.at - b.at) || (a.order - b.order));
        }

        function applyVisibility(mode) {
            visibility = mode || 'always';
            if (visibility === 'always') {
                host.setControlsVisible(true);
                host.setShowControlsButton(false);
            } else if (visibility === 'button') {
                host.setControlsVisible(viewerControl);
                host.setShowControlsButton(!viewerControl);
            } else if (visibility === 'on-complete') {
                host.setControlsVisible(completed || viewerControl);
                host.setShowControlsButton(false);
            } else if (visibility === 'hidden') {
                host.setControlsVisible(false);
                host.setShowControlsButton(false);
            }
        }

        function scheduleTween(fromParams, toParams, durationSec, onFinish, startAt) {
            const dur = Math.max(0, Number(durationSec) || 0);
            if (dur <= 1e-4) {
                host.setCrtParams(toParams);
                if (onFinish) onFinish();
                return;
            }
            const t0 = startAt !== undefined ? startAt : presTime;
            tweens.push({
                start: t0,
                end: t0 + dur,
                from: Object.assign({}, fromParams),
                to: Object.assign({}, toParams),
                onFinish: onFinish || null,
            });
        }

        function scheduleBurst(deltaParams, durationSec, startAt) {
            const dur = Math.max(0.05, Number(durationSec) || 0.35);
            const saved = host.getCrtParams();
            const restore = {};
            for (const k of Object.keys(deltaParams)) restore[k] = saved[k];
            const t0 = startAt !== undefined ? startAt : presTime;
            bursts.push({
                start: t0,
                end: t0 + dur,
                peak: deltaParams,
                restore,
            });
            host.setCrtEnabled(true);
        }

        function activateSegment(idx, withTransition) {
            if (!segments || idx < 0 || idx >= segments.length) return false;
            segmentIndex = idx;
            const seg = segments[idx];
            host.loadSegment(idx, seg);
            if (seg.controlVisibility) applyVisibility(seg.controlVisibility);
            if (seg.aspect && host.setAspect) host.setAspect(seg.aspect);
            if (seg.crtProfile && crtProfiles) {
                const p = crtProfiles.resolveProfile(seg.crtProfile, seg.crtParams);
                host.setCrtProfile(seg.crtProfile, p);
            } else if (seg.crt !== undefined) {
                host.setCrtEnabled(Boolean(seg.crt));
                if (seg.crtParams) host.setCrtParams(seg.crtParams);
            }
            if (seg.speed !== undefined) host.setSpeed(Number(seg.speed));
            if (seg.startSec !== undefined && seg.startSec !== null) host.seekSec(Number(seg.startSec));
            if (withTransition && seg.transition) {
                const tr = seg.transition;
                const dur = Number(tr.durationSec || tr.duration) || 0.4;
                if (tr.type === 'static') {
                    scheduleBurst({noise: 0.42, hsyncJitter: 0.14}, dur);
                } else if (tr.type === 'sync-glitch') {
                    scheduleBurst({hsyncJitter: 0.38, vsyncDrift: 0.85, chromaticAberration: 0.7}, dur);
                } else if (tr.type === 'power-cycle') {
                    const target = host.getCrtParams();
                    host.setCrtEnabled(true);
                    host.setCrtParams({power: 0.02});
                    scheduleTween(Object.assign({}, target, {power: 0.02}), Object.assign({}, target, {power: 1.0}), dur);
                }
            }
            if (Array.isArray(seg.actions) && seg.actions.length) {
                cueQueue = cueQueue.slice(nextCue).concat(normalizeCues(seg.actions, presTime));
                nextCue = 0;
                sortQueue();
            }
            return true;
        }

        function executeCue(c, cueAt) {
            const act = String(c.action || '').toLowerCase();
            if (act.startsWith('search-')) host.search(c);
            else if (act === 'play') {
                host.play();
            } else if (act === 'pause') {
                host.pause();
            } else if (act === 'speed') {
                host.setSpeed(Number(c.rate !== undefined ? c.rate : c.speed));
            } else if (act === 'jog') {
                host.setJog(Number(c.rate !== undefined ? c.rate : c.speed));
            } else if (act === 'seek') {
                host.seekSec(Number(c.time !== undefined ? c.time : c.sec) || 0);
            } else if (act === 'controls') {
                if (c.mode) applyVisibility(c.mode);
                else host.setControlsVisible(Boolean(c.visible));
            } else if (act === 'aspect') {
                if (host.setAspect) host.setAspect(c.mode || c.aspect || '4:3');
            } else if (act === 'chapter') {
                host.chapter?.(Number(c.index));
            } else if (act === 'ai-view' || act === 'agent-view') {
                host.setAgentView?.(c.enabled !== false);
            } else if (act === 'scene') {
                host.setScene(c);
            } else if (act === 'crt') {
                host.setCrtEnabled(Boolean(c.enabled));
            } else if (act === 'crt-profile' && crtProfiles) {
                const target = crtProfiles.resolveProfile(c.profile || 'classic', c.params);
                const dur = Number(c.duration) || 0;
                if (dur > 0) {
                    const from = host.getCrtParams();
                    if (!host.isCrtEnabled() && target.enabled) {
                        host.setCrtEnabled(true);
                        const modern = crtProfiles.resolveProfile('modern');
                        modern.enabled = true;
                        scheduleTween(modern, target, dur, () => host.setCrtProfile(c.profile, target), cueAt);
                    } else {
                        scheduleTween(from, target, dur, () => host.setCrtProfile(c.profile, target), cueAt);
                    }
                } else {
                    host.setCrtProfile(c.profile, target);
                }
            } else if (act === 'crt-params') {
                const from = host.getCrtParams();
                const to = crtProfiles ? crtProfiles.mergeParams(from, c.params) : Object.assign({}, from, c.params);
                if (to.enabled && !host.isCrtEnabled()) host.setCrtEnabled(true);
                scheduleTween(from, to, Number(c.duration) || 0, null, cueAt);
            } else if (act === 'crt-power-on') {
                const base = (c.profile && crtProfiles)
                    ? crtProfiles.resolveProfile(c.profile, c.params)
                    : host.getCrtParams();
                base.enabled = true;
                base.power = 1.0;
                const start = Object.assign({}, base, {power: 0.01});
                host.setCrtEnabled(true);
                if (c.profile) host.setCrtProfile(c.profile, start);
                else host.setCrtParams(start);
                scheduleTween(start, base, Number(c.duration) || 2.0, null, cueAt);
            } else if (act === 'crt-power-off') {
                const from = host.getCrtParams();
                const to = Object.assign({}, from, {power: 0.0});
                host.setCrtEnabled(true);
                scheduleTween(from, to, Number(c.duration) || 0.8, null, cueAt);
            } else if (act === 'glitch' || act === 'sync-distortion') {
                scheduleBurst({
                    hsyncJitter: c.hsyncJitter !== undefined ? c.hsyncJitter : 0.35,
                    vsyncDrift: c.vsyncDrift !== undefined ? c.vsyncDrift : 0.4,
                    chromaticAberration: c.chromaticAberration !== undefined ? c.chromaticAberration : 0.65,
                    noise: c.noise !== undefined ? c.noise : 0.16,
                }, Number(c.duration) || 0.45, cueAt);
            } else if (act === 'static' || act === 'signal-loss') {
                scheduleBurst({
                    noise: c.noise !== undefined ? c.noise : 0.48,
                    hsyncJitter: c.hsyncJitter !== undefined ? c.hsyncJitter : 0.18,
                    brightness: c.brightness !== undefined ? c.brightness : 0.72,
                }, Number(c.duration) || 0.6, cueAt);
            } else if (act === 'segment' && segments) {
                let targetIdx = Number.isInteger(c.index) ? c.index : -1;
                if (targetIdx < 0 && c.id) targetIdx = segments.findIndex((s) => s.id === c.id);
                if (targetIdx >= 0) activateSegment(targetIdx, Boolean(c.transition));
            } else if (act === 'handoff') {
                complete(true);
            }
        }

        function complete(explicitHandoff) {
            completed = true;
            active = false;
            if (explicitHandoff || visibility === 'on-complete' || visibility === 'button') {
                viewerControl = true;
            }
            if (visibility !== 'hidden') {
                host.setControlsVisible(true);
                host.setShowControlsButton(false);
            }
        }

        function start() {
            presTime = 0;
            active = true;
            completed = false;
            viewerControl = false;
            tweens = [];
            bursts = [];
            cueQueue = normalizeCues(cfg.actions || [], 0);
            nextCue = 0;
            sortQueue();
            applyVisibility(baseVisibility);
            if (segments) activateSegment(0, false);
            // Fire t=0 actions immediately before the first paint.
            tick(0);
            if (cfg.autoplay !== false) host.play();
        }

        function tick(dtSec) {
            if (!active) return false;
            const dt = Math.max(0, Number(dtSec) || 0);
            presTime += dt;

            while (nextCue < cueQueue.length && cueQueue[nextCue].at <= presTime + 1e-6) {
                const item = cueQueue[nextCue++];
                executeCue(item.raw, item.at);
            }

            if (tweens.length && crtProfiles) {
                const remain = [];
                for (const tw of tweens) {
                    const u = easeInOut((presTime - tw.start) / Math.max(1e-5, tw.end - tw.start));
                    const p = crtProfiles.lerpParams(tw.from, tw.to, u);
                    host.setCrtParams(p);
                    if (presTime >= tw.end) {
                        if (tw.onFinish) tw.onFinish();
                        if (!tw.to.enabled) host.setCrtEnabled(false);
                    } else {
                        remain.push(tw);
                    }
                }
                tweens = remain;
            }

            if (bursts.length) {
                const remain = [];
                for (const b of bursts) {
                    if (presTime >= b.end) {
                        host.setCrtParams(b.restore);
                    } else {
                        const u = (presTime - b.start) / Math.max(1e-5, b.end - b.start);
                        const env = Math.sin(Math.min(1, Math.max(0, u)) * Math.PI);
                        const patch = {};
                        for (const k of Object.keys(b.peak)) {
                            patch[k] = b.restore[k] + (b.peak[k] - b.restore[k]) * env;
                        }
                        host.setCrtParams(patch);
                        remain.push(b);
                    }
                }
                bursts = remain;
            }

            return active || tweens.length > 0 || bursts.length > 0;
        }

        function onSegmentEnded() {
            if (!active) return false;
            if (segments) {
                const seg = segments[segmentIndex];
                if (seg && seg.loop) {
                    host.seekSec(Number(seg.startSec) || 0);
                    return true;
                }
                if (segmentIndex + 1 < segments.length) {
                    activateSegment(segmentIndex + 1, true);
                    host.play();
                    return true;
                }
            }
            if (nextCue < cueQueue.length || tweens.length > 0 || bursts.length > 0) {
                // Keep presentation clock running until remaining cues/tweens finish.
                return false;
            }
            if (loopPresentation) {
                start();
                return true;
            }
            complete(false);
            return false;
        }

        function takeControl() {
            viewerControl = true;
            active = false;
            tweens = [];
            bursts = [];
            host.setControlsVisible(true);
            host.setShowControlsButton(false);
        }

        return {
            start,
            tick,
            onSegmentEnded,
            takeControl,
            getTime: () => presTime,
            isActive: () => active,
            isCompleted: () => completed,
            hasViewerControl: () => viewerControl,
            currentSegment: () => segmentIndex,
        };
    }

    root.thOrchestrator = thOrchestrator;
    if (typeof module !== 'undefined') module.exports = thOrchestrator;
})(typeof globalThis !== 'undefined' ? globalThis : window);
