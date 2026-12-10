// The reader's colour scheme (docs/design/themes.md, "Light and dark (part (d))").
//
// Loaded in <head> without defer, so a stored choice is on <html> as
// data-scheme before first paint. Kept in localStorage, never a cookie, so
// pages stay cacheable. The footer control ships hidden and is shown here.
(function () {
    'use strict';

    var root = document.documentElement;
    var KEY = 'trovato-scheme';
    var stored = null;
    try {
        stored = localStorage.getItem(KEY);
    } catch (e) {}
    if (stored === 'light' || stored === 'dark' || stored === 'device') {
        root.setAttribute('data-scheme', stored);
    } else {
        stored = null;
    }

    document.addEventListener('DOMContentLoaded', function () {
        var control = document.querySelector('.scheme-choice');
        if (!control) {
            return;
        }
        var shown = stored || root.getAttribute('data-scheme-default');
        control.querySelectorAll('input').forEach(function (radio) {
            radio.checked = radio.value === shown;
        });
        control.addEventListener('change', function (event) {
            root.setAttribute('data-scheme', event.target.value);
            try {
                localStorage.setItem(KEY, event.target.value);
            } catch (e) {}
        });
        control.hidden = false;
    });
})();
