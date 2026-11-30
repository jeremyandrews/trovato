/**
 * The sessions page (/user/sessions): sign a device out, rename it, or sign
 * out every other device. Moved out of the template (BL-08): the site's
 * Content-Security-Policy runs no inline script, so the buttons did nothing.
 *
 * The page's root element says whose sessions these are:
 * data-admin-view ("true" on an administrator's view of another account) and
 * data-subject-id (that account's id).
 */
(function () {
  "use strict";

  var page = document.getElementById("sessions-page");
  if (!page) { return; }
  var IS_ADMIN_VIEW = page.dataset.adminView === "true";
  var SUBJECT_ID = page.dataset.subjectId || "";

  var messageEl = document.getElementById("session-message");

  function show(text, ok) {
    Trovato.showMessage(text, ok ? "status" : "error", messageEl);
  }

  // Trovato.fetch sends the page's CSRF token and takes the next one.
  function post(url, body) {
    return Trovato.fetchJson(url, { method: "POST", json: body || {} });
  }

  function revokeUrl(deviceId) {
    return IS_ADMIN_VIEW
      ? "/admin/users/" + SUBJECT_ID + "/sessions/" + deviceId + "/revoke"
      : "/user/sessions/" + deviceId + "/revoke";
  }

  // Each success reloads, so the list shows what is now true.
  Array.prototype.forEach.call(document.querySelectorAll(".session-revoke"), function (el) {
    el.addEventListener("click", function () {
      post(revokeUrl(el.dataset.id))
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  Array.prototype.forEach.call(document.querySelectorAll(".session-rename"), function (el) {
    el.addEventListener("click", function () {
      var row = el.closest("tr");
      var current = row.querySelector(".session-name").textContent.trim();
      var name = window.prompt("Name for this device:", current);
      if (name === null) { return; }
      post("/user/sessions/" + el.dataset.id + "/rename", { device_name: name })
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  var revokeOthers = document.getElementById("revoke-others");
  if (revokeOthers) {
    revokeOthers.addEventListener("click", function () {
      post("/user/sessions/revoke-others")
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  }
})();
