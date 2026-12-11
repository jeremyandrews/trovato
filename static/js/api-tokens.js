// The API token page, /user/tokens.
//
// Creating and revoking call the same JSON endpoints an API client does
// (POST /api/v1/tokens, DELETE /api/v1/tokens/{id}) through Trovato.fetch, which
// sends the page's CSRF token and takes the next one. The create form is the forms pipeline's
// `user_api_token_create`; this takes its submission, and without script it
// posts to /user/tokens. The raw token is in the create response only: it is
// shown once, here.
//
// A revoke reloads the page (a fresh list); a create shows the new token and
// disables the rest of the page until it is reloaded, so the token is copied
// before anything else happens.
(function () {
  "use strict";

  var message = document.getElementById("api-token-message");
  var form = document.getElementById("user_api_token_create");
  var created = document.getElementById("api-token-created");
  var value = document.getElementById("api-token-value");
  var done = document.getElementById("api-token-done");

  function show(text) {
    Trovato.showMessage(text, "error", message);
  }

  function disablePage() {
    Array.prototype.forEach.call(document.querySelectorAll(".api-token-revoke"), function (el) {
      el.disabled = true;
    });
    if (form) {
      Array.prototype.forEach.call(form.elements, function (el) { el.disabled = true; });
    }
  }

  Array.prototype.forEach.call(document.querySelectorAll(".api-token-revoke"), function (el) {
    el.addEventListener("click", function () {
      if (!window.confirm("Revoke “" + el.dataset.name + "”? Programs using it stop working at once.")) {
        return;
      }
      el.disabled = true;
      Trovato.fetch("/api/v1/tokens/" + encodeURIComponent(el.dataset.id), { method: "DELETE" })
        .then(function () { window.location.reload(); })
        .catch(function (err) {
          el.disabled = false;
          show(err.message);
        });
    });
  });

  if (form) {
    form.addEventListener("submit", function (event) {
      event.preventDefault();
      var scope = form.querySelector("[name=scope]:checked");
      var body = {
        name: form.elements.name.value,
        scopes: [scope ? scope.value : "content:read"],
        tools: form.elements.tools.value.split(",").map(function (t) { return t.trim(); }).filter(Boolean),
        apply: !!(form.elements.apply && form.elements.apply.checked),
        expires_in_days: parseInt(form.elements.expires_in_days.value, 10)
      };
      disablePage();

      Trovato.fetchJson("/api/v1/tokens", { method: "POST", json: body })
        .then(function (token) {
          value.value = token.token;
          created.hidden = false;
          value.focus();
          value.select();
        })
        .catch(function (err) {
          // Nothing was created: the page works again.
          Array.prototype.forEach.call(document.querySelectorAll(".api-token-revoke"), function (b) {
            b.disabled = false;
          });
          Array.prototype.forEach.call(form.elements, function (e) { e.disabled = false; });
          show(err.message);
        });
    });
  }

  if (done) {
    done.addEventListener("click", function () {
      // Drop the token from the page before reloading it.
      value.value = "";
      window.location.reload();
    });
  }
})();
