/**
 * The content list's bulk action progress (B81b). After a bulk action the
 * list reloads with ?batch=<id> and shows where the run is. A selection that
 * fits in a request has already finished and the page says so on its own; a
 * larger one runs in the background, and this script asks
 * GET /api/v1/batch/<id> until it ends, moving the bar and the count. When the
 * run ends it reloads the page, which writes the final message in the
 * reader's language.
 *
 * The panel (#batch-progress) carries the batch id, and the sentence for a
 * running batch with {processed}, {total} and {percent} to fill in. Not
 * inline: the site's Content-Security-Policy runs no inline script.
 */
(function () {
  "use strict";

  var panel = document.getElementById("batch-progress");
  if (!panel) { return; }
  var id = panel.dataset.batchId;
  var bar = panel.querySelector("progress");
  var text = panel.querySelector("[data-batch-text]");
  var cancel = panel.querySelector("[data-batch-cancel]");
  var sentence = panel.dataset.running || "";
  var gone = false;

  function fill(progress) {
    return sentence
      .replace("{processed}", progress.processed)
      .replace("{total}", progress.total)
      .replace("{percent}", progress.percentage);
  }

  function poll() {
    fetch("/api/v1/batch/" + encodeURIComponent(id), {
      credentials: "same-origin",
      headers: { "Accept": "application/json" }
    })
      .then(function (response) {
        if (response.status === 401 || response.status === 403 || response.status === 404) {
          // Gone, expired or not ours to see: asking again will not change it.
          gone = true;
          throw new Error("HTTP " + response.status);
        }
        if (!response.ok) { throw new Error("HTTP " + response.status); }
        return response.json();
      })
      .then(function (state) {
        if (state.status !== "pending" && state.status !== "running") {
          window.location.reload();
          return;
        }
        bar.value = state.progress.percentage;
        text.textContent = fill(state.progress);
        window.setTimeout(poll, 800);
      })
      .catch(function () {
        if (gone) {
          if (cancel) { cancel.disabled = true; }
          return;
        }
        // A hiccup is not the end of the run: ask again, more slowly.
        window.setTimeout(poll, 3000);
      });
  }

  if (cancel) {
    cancel.addEventListener("click", function () {
      cancel.disabled = true;
      Trovato.fetchJson("/api/v1/batch/" + encodeURIComponent(id) + "/cancel", {
        method: "POST",
        json: {}
      }).catch(function () { cancel.disabled = false; });
    });
  }

  poll();
})();
