// The site navigation's Menu button, below 768px.
//
// The button ships `hidden`, so with JavaScript off it never shows and the
// links stay open. Here it is shown on narrow screens, starts closed, and
// toggles what it names in `aria-controls`, keeping `aria-expanded` true to
// what is on screen. A page has one: the header's, which then folds the
// navigation bar a tile draws too, or on a page whose header has none, each
// bar's own. No inline handler: the Content-Security-Policy forbids them.
(function () {
    'use strict';

    var narrow = window.matchMedia('(max-width: 768px)');
    var bars = Array.prototype.slice.call(document.querySelectorAll('.main-nav[id]'));

    function fold(toggle, parts) {
        function setOpen(open) {
            toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
            parts.forEach(function (part) {
                part.classList.toggle(
                    part.classList.contains('main-nav') ? 'main-nav--closed' : 'site-nav--closed',
                    !open
                );
            });
        }

        function fit() {
            toggle.hidden = !narrow.matches;
            setOpen(!narrow.matches);
        }

        toggle.setAttribute('aria-controls', parts.map(function (part) {
            return part.id;
        }).join(' '));
        toggle.addEventListener('click', function () {
            setOpen(toggle.getAttribute('aria-expanded') !== 'true');
        });
        narrow.addEventListener('change', fit);
        fit();
    }

    // The links under a link of a bar open on hover and on focus; Escape shuts
    // them until the pointer and the focus have left.
    bars.forEach(function (bar) {
        function shut(item) {
            item.classList.add('main-nav__item--shut');
        }

        function reopen(event) {
            var item = event.currentTarget;
            if (event.type === 'focusout' && item.contains(event.relatedTarget)) {
                return;
            }
            item.classList.remove('main-nav__item--shut');
        }

        var parents = bar.querySelectorAll('.main-nav__list > .main-nav__item--parent');
        Array.prototype.forEach.call(parents, function (item) {
            item.addEventListener('mouseleave', reopen);
            item.addEventListener('focusout', reopen);
            // A finger cannot hover: its first tap opens the links under a
            // link, and the next one follows it.
            var link = item.querySelector('a');
            var under = item.querySelector('ul');
            var opens = false;
            link.addEventListener('pointerdown', function (event) {
                opens = event.pointerType === 'touch' && getComputedStyle(under).display === 'none';
            });
            link.addEventListener('click', function (event) {
                if (opens) {
                    event.preventDefault();
                    link.focus();
                }
                opens = false;
            });
        });
        document.addEventListener('keydown', function (event) {
            if (event.key !== 'Escape' || narrow.matches) {
                return;
            }
            Array.prototype.forEach.call(parents, function (item) {
                if (item.matches(':hover') || item.contains(document.activeElement)) {
                    if (item.querySelector('ul').contains(document.activeElement)) {
                        item.querySelector('a').focus();
                    }
                    shut(item);
                }
            });
        });
    });

    var toggle = document.querySelector('.site-nav__toggle');
    var nav = toggle && document.getElementById(toggle.getAttribute('aria-controls'));
    if (nav) {
        fold(toggle, [nav].concat(bars));
        return;
    }
    bars.forEach(function (bar) {
        var own = document.querySelector('.main-nav__toggle[aria-controls="' + bar.id + '"]');
        if (own) {
            fold(own, [bar]);
        }
    });
})();
