/**
 * Search page initialization.
 *
 * Reads Scolta configuration from a <script type="application/json"> element
 * with id="scolta-config", then initializes Scolta. The server renders this
 * script only when Pagefind serves the request (B284). When Pagefind is
 * unavailable, or hangs past Scolta's init timeout, the page is replaced with
 * the server's results through one URL flag, `engine=server`.
 */
(function(root) {
    'use strict';

    /**
     * The address of the same search served by the server: the current URL
     * with `engine=server` set once, every other parameter kept.
     */
    function serverSearchUrl(href) {
        var url = new URL(href, 'http://localhost');
        url.searchParams.set('engine', 'server');
        return url.pathname + url.search + url.hash;
    }

    if (typeof module !== 'undefined' && module.exports) {
        module.exports = { serverSearchUrl: serverSearchUrl };
    }
    if (typeof document === 'undefined') {
        return;
    }

    var configEl = document.getElementById('scolta-config');
    if (configEl) {
        try {
            root.scolta = JSON.parse(configEl.textContent);
        } catch(e) {
            // A parse failure leaves Scolta to its defaults; a default bundle that fails to start still ends in the redirect below.
        }
    }

    function useServerResults() {
        root.location.replace(serverSearchUrl(root.location.href));
    }

    document.addEventListener('DOMContentLoaded', function() {
        if (typeof Scolta === 'undefined') {
            useServerResults();
            return;
        }
        // The static index takes no type or sort: a request that narrows or
        // orders keeps the server results, which honour both.
        var narrowed = new URLSearchParams(window.location.search);
        if (narrowed.has('type') || narrowed.has('type[]') || narrowed.has('sort')) {
            return;
        }
        var ready = Scolta.init('#scolta-search');
        if (ready && typeof ready.then === 'function') {
            ready.then(function() {}, useServerResults);
        } else {
            useServerResults();
        }
    });
})(typeof window !== 'undefined' ? window : this);
