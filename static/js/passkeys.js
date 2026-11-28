/**
 * The passkeys page (/user/passkeys): rename, revoke, remove the password,
 * and register a passkey. Moved out of the template (BL-08): the site's
 * Content-Security-Policy runs no inline script, so the page did nothing.
 *
 * The ceremony is intrinsically browser-side: the server emits options, the
 * browser calls navigator.credentials.create(), and the result is posted back.
 * This glue calls exactly the same JSON endpoints an API client would.
 */
(function () {
  "use strict";

  var meta = document.querySelector('meta[name="csrf-token"]');
  var CSRF = meta ? meta.content : "";

  var messageEl = document.getElementById("passkey-message");
  if (!messageEl) { return; }
  var button = document.getElementById("register-passkey");
  var nameInput = document.getElementById("new-passkey-name");

  function show(text, ok) {
    messageEl.textContent = text;
    messageEl.style.display = "block";
    messageEl.style.background = ok ? "#efe" : "#fee";
    messageEl.style.border = "1px solid " + (ok ? "#0a0" : "#c00");
  }

  function post(url, body) {
    return fetch(url, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": CSRF },
      body: JSON.stringify(body || {})
    });
  }

  function handle(response) {
    return response.json().then(function (body) {
      if (!response.ok) { throw new Error(body.message || "That did not work."); }
      return body;
    });
  }

  // ── Rename / revoke / go passwordless ────────────────────────────────────
  // Each management action consumes the page's single-use CSRF token, so every
  // success reloads: it refreshes the token and keeps the rendered list honest.
  Array.prototype.forEach.call(document.querySelectorAll(".passkey-rename"), function (el) {
    el.addEventListener("click", function () {
      var row = el.closest("tr");
      var current = row.querySelector(".passkey-name").textContent.trim();
      var name = window.prompt("Name for this passkey:", current);
      if (name === null) { return; }
      post("/user/passkeys/" + el.dataset.id + "/rename", { device_name: name })
        .then(handle)
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  Array.prototype.forEach.call(document.querySelectorAll(".passkey-revoke"), function (el) {
    el.addEventListener("click", function () {
      post("/user/passkeys/" + el.dataset.id + "/revoke")
        .then(handle)
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  var removePassword = document.getElementById("remove-password");
  if (removePassword) {
    removePassword.addEventListener("click", function () {
      post("/user/password/remove")
        .then(handle)
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  }

  // ── Registration ceremony ────────────────────────────────────────────────
  // No registration button when the site has no WebAuthn relying party
  // (webauthn_available is false): nothing below applies.
  if (!button) { return; }
  if (!window.PublicKeyCredential) {
    document.getElementById("passkey-unsupported").style.display = "block";
    button.disabled = true;
    return;
  }

  // WebAuthn speaks ArrayBuffers; the JSON wire format uses base64url.
  function b64urlToBuffer(value) {
    var padded = value.replace(/-/g, "+").replace(/_/g, "/");
    while (padded.length % 4) { padded += "="; }
    var binary = window.atob(padded);
    var bytes = new Uint8Array(binary.length);
    for (var i = 0; i < binary.length; i++) { bytes[i] = binary.charCodeAt(i); }
    return bytes.buffer;
  }

  function bufferToB64url(buffer) {
    var bytes = new Uint8Array(buffer);
    var binary = "";
    for (var i = 0; i < bytes.length; i++) { binary += String.fromCharCode(bytes[i]); }
    return window.btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=/g, "");
  }

  button.addEventListener("click", function () {
    button.disabled = true;
    show("Follow your device's prompt…", true);

    post("/user/webauthn/register/start")
      .then(function (response) {
        if (!response.ok) { throw new Error("Could not start registration."); }
        return response.json();
      })
      .then(function (started) {
        // CSRF tokens are single-use; /start hands back the one /finish needs.
        CSRF = started.csrf_token;
        var pk = started.options.publicKey;
        pk.challenge = b64urlToBuffer(pk.challenge);
        pk.user.id = b64urlToBuffer(pk.user.id);
        if (pk.excludeCredentials) {
          pk.excludeCredentials = pk.excludeCredentials.map(function (c) {
            return { id: b64urlToBuffer(c.id), type: c.type, transports: c.transports };
          });
        }
        return navigator.credentials.create({ publicKey: pk });
      })
      .then(function (credential) {
        return post("/user/webauthn/register/finish", {
          device_name: nameInput.value || null,
          credential: {
            id: credential.id,
            rawId: bufferToB64url(credential.rawId),
            type: credential.type,
            extensions: credential.getClientExtensionResults(),
            response: {
              attestationObject: bufferToB64url(credential.response.attestationObject),
              clientDataJSON: bufferToB64url(credential.response.clientDataJSON)
            }
          }
        });
      })
      .then(handle)
      .then(function () {
        show("Passkey registered.", true);
        window.location.reload();
      })
      .catch(function (err) {
        show(err.message || "Registration failed.", false);
        button.disabled = false;
      });
  });
})();
