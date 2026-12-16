// The customise screen: the page works without this file as plain form
// posts. With it, the accent section follows the controls, and the one
// status region speaks the outcome of a save and an adjusted accent.
(function () {
    "use strict";
    var form = document.querySelector("form.customise");
    var status = document.getElementById("appearance-status");
    if (!form || !status) {
        return;
    }

    function speak(text) {
        status.textContent = text;
    }

    // An outcome the page was opened with.
    if (status.dataset.message) {
        speak(status.dataset.message);
    }

    function sentences(root) {
        return Array.prototype.map
            .call(root.querySelectorAll(".accent-compare__sentence"), function (p) {
                return p.textContent.trim().replace(/\s+/g, " ");
            })
            .join(" ");
    }

    // Swap the accent section in, or only its comparison and the custom swatch when an accent
    // control (which holds focus) changed.
    var latest = 0;

    function refresh(whole) {
        var ticket = ++latest;
        var query = new URLSearchParams(new FormData(form));
        query.delete("_token");
        query.delete("op");
        query.delete("_form_build_id");
        fetch(form.dataset.accentUrl + "?" + query.toString(), { credentials: "same-origin" })
            .then(function (response) {
                return response.ok ? response.text() : null;
            })
            .then(function (html) {
                if (html === null || ticket !== latest) {
                    return;
                }
                var next = new DOMParser().parseFromString(html, "text/html");
                // An accent control holds focus: swap what lies beside it, never it.
                var targets = whole
                    ? ["#accent-section"]
                    : ["#accent-compare", "#accent-custom-pick svg", "#accent-custom-pick .accent-pick__text"];
                targets.forEach(function (target) {
                    var fresh = next.querySelector(target);
                    var old = form.querySelector(target);
                    if (fresh && old) {
                        old.replaceWith(fresh);
                    }
                });
                speak(sentences(next));
            });
    }

    form.addEventListener("change", function (event) {
        var name = event.target.name;
        if (name === "palette" || name === "scheme") {
            refresh(true);
        } else if (name === "accent_custom") {
            var custom = form.querySelector('input[name="accent"][value="custom"]');
            if (custom) {
                custom.checked = true;
            }
            refresh(false);
        } else if (name === "accent") {
            refresh(false);
        }
    });
}());
