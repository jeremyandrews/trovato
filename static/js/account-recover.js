/*
 * The account recovery page (templates/user/recover.html): posts each step of
 * the flow as JSON through Trovato.fetch, which sends the page's CSRF token
 * and takes the next one from each answer, since tokens are single use.
 *
 * A file rather than an inline script: the site's Content-Security-Policy
 * allows no inline script, so the inline copy this replaces never ran.
 */
(function () {
  "use strict";

  var messageEl = document.getElementById("recover-message");

  function show(text, ok) {
    Trovato.showMessage(text, ok ? "status" : "error", messageEl);
  }

  function step(id) {
    ["step-identify", "step-choose", "step-verify", "step-reset"].forEach(function (s) {
      document.getElementById(s).style.display = (s === id) ? "block" : "none";
    });
  }

  function post(url, body) {
    return Trovato.fetchJson(url, { method: "POST", json: body || {} });
  }

  /* The first step is the form `user_recover`; its submission is taken here
     and posted as the JSON step, never natively. */
  document.getElementById("user_recover").addEventListener("submit", function (event) {
    event.preventDefault();
    post("/user/recover/start", { identifier: document.getElementById("identifier").value })
      .then(function (body) {
        show(body.message, true);
        var list = document.getElementById("method-list");
        list.textContent = "";
        if (!body.methods || body.methods.length === 0) { return; }
        body.methods.forEach(function (method) {
          var button = document.createElement("button");
          button.type = "button";
          button.textContent = method.display_name;
          button.style.cssText = "display:block;margin:0.5rem 0;padding:0.6rem 1.2rem;cursor:pointer;";
          button.addEventListener("click", function () {
            post("/user/recover/choose", { method_id: method.method_id })
              .then(function (chosen) {
                document.getElementById("challenge-hint").textContent = chosen.challenge_hint;
                step("step-verify");
              })
              .catch(function (err) { show(err.message, false); });
          });
          list.appendChild(button);
        });
        step("step-choose");
      })
      .catch(function (err) { show(err.message, false); });
  });

  document.getElementById("verify").addEventListener("click", function () {
    post("/user/recover/verify", { response: document.getElementById("response").value })
      .then(function (body) {
        if (body.next === "reset") {
          show(body.message, true);
          step("step-reset");
        } else {
          show(body.message, true);
        }
      })
      .catch(function (err) { show(err.message, false); });
  });

  document.getElementById("reset").addEventListener("click", function () {
    post("/user/recover/reset", { new_password: document.getElementById("new-password").value })
      .then(function () { window.location.href = "/"; })
      .catch(function (err) { show(err.message, false); });
  });
})();
