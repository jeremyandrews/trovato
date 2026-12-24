// The customise screen: the page works without this file as plain form
// posts. With it, the accent, own colours and the note on fonts follow the
// controls, and the one status region speaks the outcome of a save, an
// adjusted accent and what a choice of fonts changed.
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

    function typeNote(root) {
        return root.querySelector("#type-note").textContent.trim();
    }

    // Bring the accent section up to the one the server drew for the
    // controls as they stand. No control is replaced, only its value and
    // what lies beside it, so focus and the next key press stay on it.
    function update(next) {
        var fresh = next.querySelectorAll(".accent-pick");
        Array.prototype.forEach.call(form.querySelectorAll(".accent-pick"), function (pick, i) {
            var input = pick.querySelector("input");
            var drawn = fresh[i].querySelector("input");
            input.value = drawn.value;
            input.checked = drawn.checked;
            pick.querySelector(".accent-dot").replaceWith(fresh[i].querySelector(".accent-dot"));
            pick.querySelector(".accent-pick__text").replaceWith(fresh[i].querySelector(".accent-pick__text"));
        });
        var colour = form.querySelector('input[name="accent_custom"]');
        var drawnColour = next.querySelector('input[name="accent_custom"]');
        if (colour && drawnColour && colour !== document.activeElement) {
            colour.value = drawnColour.value;
        }
        // Own colours keep what the owner set; off, they follow the palette.
        var own = form.querySelector('input[name="colours"][value="own"]');
        var freshOwn = next.querySelectorAll(".own-colour");
        Array.prototype.forEach.call(form.querySelectorAll(".own-colour"), function (label, i) {
            if (own && !own.checked) {
                label.querySelector("input").value = freshOwn[i].querySelector("input").value;
            }
            label.querySelector(".own-colour__text").replaceWith(freshOwn[i].querySelector(".own-colour__text"));
        });
        var compare = form.querySelector("#accent-compare");
        var freshCompare = next.querySelector("#accent-compare");
        if (compare && freshCompare) {
            compare.replaceWith(freshCompare);
        }
        form.querySelector("#type-note").textContent = typeNote(next);
    }

    var latest = 0;

    function refresh(sayOf) {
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
                // Read before the update, which moves the comparison out of next.
                var said = sayOf(next);
                update(next);
                speak(said);
            });
    }

    form.addEventListener("change", function (event) {
        var name = event.target.name;
        if (name === "accent_custom") {
            var custom = form.querySelector('input[name="accent"][value="custom"]');
            if (custom) {
                custom.checked = true;
            }
        }
        if (["palette", "scheme", "accent", "accent_custom", "colours", "own_page", "own_text", "own_accent"].indexOf(name) !== -1) {
            refresh(sentences);
        } else if (name === "font_heading" || name === "font_body") {
            refresh(typeNote);
        }
    });
}());
