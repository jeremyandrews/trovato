      .then(function () {
        show(window.trovatoText("Passkey registered."), true);
        window.location.reload();
      })
      .catch(function (err) {
        button.disabled = false;
        refuse(err);
      });/**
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


  var messageEl = document.getElementById("passkey-message");
  if (!messageEl) { return; }
  var button = document.getElementById("register-passkey");
  var nameInput = document.getElementById("new-passkey-name");

  function show(text, ok) {
    Trovato.showMessage(text, ok ? "status" : "error", messageEl);
  }

  // Trovato.fetch sends the page's CSRF token and takes the next one from the
  // answer, so the registration's /finish has a live token after /start.
  function post(url, body) {
    return Trovato.fetchJson(url, { method: "POST", json: body || {} });
  }

  // ── Rename / revoke / go passwordless ────────────────────────────────────
  // Every success reloads, which keeps the rendered list honest.
  Array.prototype.forEach.call(document.querySelectorAll(".passkey-rename"), function (el) {
    el.addEventListener("click", function () {
      var row = el.closest("tr");
      var current = row.querySelector(".passkey-name").textContent.trim();
      var name = window.prompt("Name for this passkey:", current);
      if (name === null) { return; }
      post("/user/passkeys/" + el.dataset.id + "/rename", { device_name: name })
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  Array.prototype.forEach.call(document.querySelectorAll(".passkey-revoke"), function (el) {
    el.addEventListener("click", function () {
      post("/user/passkeys/" + el.dataset.id + "/revoke")
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  });

  var removePassword = document.getElementById("remove-password");
  if (removePassword) {
    removePassword.addEventListener("click", function () {
      post("/user/password/remove")
        .then(function () { window.location.reload(); })
        .catch(function (err) { show(err.message, false); });
    });
  }

  // ── Registration ceremony ────────────────────────────────────────────────
  // No registration button when the site has no WebAuthn relying party
  // (webauthn_available is false): nothing below applies.
  if (!button) { return; }
  if (!window.PublicKeyCredential) {
    document.getElementById("passkey-unsupported").hidden = false;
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

  // The proof that this is the account's owner (B674): the code or the
  // password typed above the button, or else one of the account's passkeys.
  var box = document.getElementById("passkey-register");
  var proofs = ((box && box.getAttribute("data-proofs")) || "").split(" ");
  var codeInput = document.getElementById("passkey-proof-code");
  var passwordInput = document.getElementById("passkey-proof-password");
  var secretInput = codeInput || passwordInput;
  var errorEl = document.getElementById("passkey-proof-error");

  function clearError() {
    errorEl.hidden = true;
    errorEl.textContent = "";
    if (secretInput) { secretInput.removeAttribute("aria-invalid"); }
  }

  // A refusal is said at the input it is about, which is emptied and focused;
  // the device's name stays.
  function refuse(err) {
    var text = err.message || window.trovatoText("Registration failed.");
    errorEl.textContent = text;
    errorEl.hidden = false;
    messageEl.hidden = true;
    if (secretInput) {
      secretInput.value = "";
      secretInput.setAttribute("aria-invalid", "true");
      secretInput.focus();
    } else {
      button.focus();
    }
  }

  function proof() {
    var body = {};
    if (codeInput && codeInput.value.trim()) {
      body.code = codeInput.value.trim();
    } else if (passwordInput && passwordInput.value) {
      body.current_password = passwordInput.value;
    } else if (proofs.indexOf("passkey") !== -1) {
      return Trovato.passkeyProof("add_passkey").then(function (assertion) {
        return { passkey: assertion };
      });
    }
    return Promise.resolve(body);
  }

  button.addEventListener("click", function () {
    button.disabled = true;
    clearError();
    show(window.trovatoText("Follow your device's prompt…"), true);

    proof()
      .then(function (body) {
        // Sent once: the typed secret is not kept on the page.
        if (secretInput) { secretInput.value = ""; }
        return post("/user/webauthn/register/start", body);
      })
      .then(function (started) {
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
      .then(function () {
        show(window.trovatoText("Passkey registered."), true);
        window.location.reload();
      })
      .catch(function (err) {
        button.disabled = false;
        refuse(err);
      });
  });
})();
