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
            // Count characters the way the server does, not UTF-16 units: a
            // surrogate pair is one. A browser submits a line break as two
            // characters, but the server turns it back into one.
            var value = field.value;
            var count = 0;
            for (var i = 0; i < value.length; i++) {
                var code = value.charCodeAt(i);
                if (code >= 0xd800 && code <= 0xdbff && i + 1 < value.length) i++;
                count++;
            }
            counter.textContent = template.replace('{count}', count.toLocaleString('en-US'));
            counter.classList.toggle('ai-count--over', count > over);
        }

        field.addEventListener('input', update);
        update();
    });
})();
