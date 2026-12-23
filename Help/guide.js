'use strict';
// Keep the active topic in view without moving the article or its bookmark.
const sidebar = document.getElementById('topics');
const currentLink = sidebar.querySelector('[aria-current="page"]');
function revealTopic() {
    const active = currentLink.getBoundingClientRect();
    const bounds = sidebar.getBoundingClientRect();
    if (active.top < bounds.top || active.bottom > bounds.bottom) {
        sidebar.scrollTop += active.top - bounds.top - (bounds.height - active.height) / 2;
    }
}
revealTopic();
window.addEventListener('resize', revealTopic);
