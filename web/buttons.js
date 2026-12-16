// A key repeat should never toggle the power repeatedly.
function thButtonKey(e, press) {
    if (e.key !== 'Enter' && e.key !== ' ') return;
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat) return;
    const el = e.target;
    el.dataset.down = '';
    el.onkeyup = el.onblur = () => delete el.dataset.down;
    press(el);
}
