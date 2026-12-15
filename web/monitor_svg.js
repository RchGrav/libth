// Registry for trusted, host-supplied SVG artwork. Built-ins are separate
// modules so only the selected front and side drawings reach the page.
(function (g) {
    const custom = new Map();
    const families = {
        'ibm-3278': 'mainframe',
        'ibm-3279': 'mainframe',
        green: 'terminal',
        amber: 'terminal',
        white: 'terminal',
        'rgb-15khz': 'broadcast',
        composite: 'video',
        rf: 'video',
        vga: 'workstation',
        svga: 'workstation',
    };
    function register(id, spec) {
        id = String(id).toLowerCase();
        if (!spec) return custom.delete(id);
        if (typeof spec === 'string') {
            const vb = spec.match(/viewBox\s*=\s*["']([^"']+)["']/i);
            spec = {
                svg: spec.replace(/^\s*<svg[^>]*>/i, '').replace(/<\/svg>\s*$/i, ''),
                viewBox: vb?.[1]
                    .trim()
                    .split(/[\s,]+/)
                    .map(Number),
            };
        }
        custom.set(id, {
            ...spec,
            viewBox: spec.viewBox || [0, 0, 960, 760],
            screen: spec.screen || [80, 54, 800, 600],
        });
    }
    const lookup = (id) => custom.get(id) || custom.get(families[id]) || custom.get('default');
    function getSpec(id) {
        const spec = lookup(id);
        if (spec) return { viewBox: spec.viewBox.slice(), screen: spec.screen.slice() };
        const model = typeof cases !== 'undefined' && (cases.get(id) || cases.values().next().value);
        return model
            ? { viewBox: [0, 0, 1000, model.height], screen: [model.x, model.y, model.w, model.h] }
            : { viewBox: [0, 0, 1000, 886], screen: [80, 68, 840, 630] };
    }
    g.thMonitorSvg = { register, getSpec, lookup };
    if (typeof module !== 'undefined') module.exports = g.thMonitorSvg;
})(globalThis);
