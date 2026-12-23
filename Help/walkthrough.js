'use strict';
const byId = id => document.getElementById(id);
const picker = byId('step');
const steps = picker.options;
const frame = byId('frame');
const image = byId('image');
const flip = byId('flip');
let current = 0;
function zoom(on) {
    frame.classList.toggle('actual', on);
    frame.scrollTop = frame.scrollLeft = 0;
    byId('zoom').textContent = on ? 'Fit window' : 'Actual size';
    byId('zoom').setAttribute('aria-pressed', String(on));
}
function bookmarkStep() {
    // A browser may prohibit history changes on local files. Navigation still works.
    try { history.replaceState(history.state, '', '#' + (current + 1)); } catch {}
}
function show(index) {
    current = (index + steps.length) % steps.length;
    picker.selectedIndex = current;
    const step = steps[current];
    const data = step.dataset;
    byId('caption').textContent = data.caption;
    image.alt = step.text + ' — ' + data.caption;
    image.src = byId('save').href = data.file;
    byId('print-step').textContent = step.text;
    byId('position').textContent = (current + 1) + ' of ' + steps.length + '  ·  ' + data.size;
    flip.hidden = data.pair === undefined;
    if (!flip.hidden) flip.textContent = 'Compare with ' + String(Number(data.pair) + 1).padStart(2, '0') + ' · ' + data.compare;
    zoom(false);
    bookmarkStep();
}
function openAtBookmark() {
    // The page's own skip and top links must leave the chosen screenshot intact.
    if (image.hasAttribute('src') && (location.hash === '#top' || location.hash === '#main')) {
        bookmarkStep();
        return;
    }
    const start = Number(location.hash.slice(1));
    show(Number.isInteger(start) && start > 0 && start <= steps.length ? start - 1 : 0);
}
picker.addEventListener('change', () => show(picker.selectedIndex));
byId('left').onclick = () => show(current - 1);
byId('right').onclick = () => show(current + 1);
flip.onclick = () => show(Number(steps[current].dataset.pair));
byId('zoom').onclick = image.onclick = () => zoom(!frame.classList.contains('actual'));
window.addEventListener('hashchange', openAtBookmark);
openAtBookmark();
for (const control of [frame, document.querySelector('.toolbar'), byId('meta')]) control.hidden = false;
