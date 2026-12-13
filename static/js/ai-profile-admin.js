/**
 * AI profile admin pages: the live character count under a capped text field.
 *
 * Every count is already right when the page loads; this only keeps it
 * current as the person types. The words come from the element's own
 * `data-count-template` attribute, which the server translated, with
 * `{count}` where the number goes: none of it is a literal here.
 */
(function () {
    'use strict';

    document.querySelectorAll('[data-count-for]').forEach(function (counter) {
        var field = document.getElementById(counter.getAttribute('data-count-for'));
        var template = counter.getAttribute('data-count-template');
        if (!field || !template) return;
        var over = parseInt(counter.getAttribute('data-count-max'), 10);

        function update() {
            // Count characters the way the server does, not UTF-16 units.
            var count = Array.from(field.value).length;
            counter.textContent = template.replace('{count}', count.toLocaleString('en-US'));
            counter.classList.toggle('ai-count--over', count > over);
        }

        field.addEventListener('input', update);
        update();
    });
})();
