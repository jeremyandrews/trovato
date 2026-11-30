// Content locking on the item edit form (trovato_content_locking).
//
// The form page takes the edit lock when it renders. While the viewer holds
// it, this keeps it alive with a heartbeat to /api/v1/lock/heartbeat once a
// minute, plus one extra heartbeat whenever the tab becomes visible again (a
// background tab's timers can be throttled or frozen, so this catches the
// lock up without waiting for the next tick); the lock lapses 3 minutes after
// the last one, so a closed tab, a navigated-away tab or a crashed browser
// frees the item on its own within that lease. On `pagehide` — closing the
// tab or navigating away — it also beacons a release to /api/v1/lock/release
// so a well-behaved exit frees the item at once rather than waiting out the
// lease; a browser process killed outright gets no chance to send this, which
// is why the lease above still has to be short. When another editor holds it,
// a viewer with `break content lock` gets a button that breaks it
// (/api/v1/lock/break) and reloads the form, which then takes the lock for
// them.
//
// CSRF tokens are single use: Trovato.fetch sends the page's token and takes
// the next one from each answer. `navigator.sendBeacon` cannot
// set a custom header, so the release beacon carries its token in a
// form-urlencoded `_token` field instead of the `X-CSRF-Token` header the
// other two requests use; the server accepts either.
(function () {
  "use strict";

  function post(path, el) {
    return Trovato.fetchJson(path, {
      method: "POST",
      json: { entity_type: el.dataset.entityType, entity_id: el.dataset.entityId },
    });
  }

  var held = document.querySelector("[data-content-lock]");
  if (held) {
    function heartbeat() {
      post("/api/v1/lock/heartbeat", held).catch(function (err) {
        // A refusal (the lock was broken or lapsed) ends the heartbeat; a
        // network failure tries again at the next tick.
        if (err.status) window.clearInterval(timer);
      });
    }

    var timer = window.setInterval(heartbeat, 60000);

    document.addEventListener("visibilitychange", function () {
      if (document.visibilityState === "visible") heartbeat();
    });

    window.addEventListener("pagehide", function () {
      var body = "entity_type=" + encodeURIComponent(held.dataset.entityType) +
        "&entity_id=" + encodeURIComponent(held.dataset.entityId) +
        "&_token=" + encodeURIComponent(Trovato.csrfToken());
      navigator.sendBeacon(
        "/api/v1/lock/release",
        new Blob([body], { type: "application/x-www-form-urlencoded" })
      );
    });
  }

  var other = document.querySelector("[data-content-lock-held]");
  var button = other && other.querySelector("[data-content-lock-break]");
  if (button) {
    button.addEventListener("click", function () {
      button.disabled = true;
      post("/api/v1/lock/break", other).then(function () {
        window.location.reload();
      }).catch(function (err) {
        button.disabled = false;
        Trovato.showError(err);
      });
    });
  }
})();
