/**
 * The proof that an account is its owner's, asked before a passkey, an
 * authenticator app, recovery codes or a linked provider is added (B674).
 *
 * Trovato.passkeyProof(purpose) asks the browser for one of the account's
 * passkeys, for the challenge of POST /user/webauthn/proof/start, and resolves
 * to the assertion as the JSON the server reads (`passkey` in a JSON body).
 *
 * A form that may take a passkey as its proof says so with
 * data-passkey-proof="<purpose>" (services::account_proof::form_fields). When
 * a passkey is its only proof (data-passkey-only="true"), or its password is
 * left empty, sending it first asks for the passkey and posts the assertion in
 * a hidden `passkey_proof` input. The site's Content-Security-Policy runs no
 * inline script, so this is a file of its own.
 */
(function () {
  "use strict";

  window.Trovato = window.Trovato || {};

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

  Trovato.passkeyProof = function (purpose) {
    if (!window.PublicKeyCredential) {
      return Promise.reject(new Error(window.trovatoText("This browser does not support passkeys.")));
    }
    return Trovato.fetchJson("/user/webauthn/proof/start", {
      method: "POST",
      json: { purpose: purpose }
    }).then(function (started) {
      var pk = started.options.publicKey;
      pk.challenge = b64urlToBuffer(pk.challenge);
      if (pk.allowCredentials) {
        pk.allowCredentials = pk.allowCredentials.map(function (c) {
          return { id: b64urlToBuffer(c.id), type: c.type, transports: c.transports };
        });
      }
      return navigator.credentials.get({ publicKey: pk });
    }).then(function (assertion) {
      if (!assertion) {
        throw new Error(window.trovatoText("That passkey was not accepted. Try again."));
      }
      return {
        id: assertion.id,
        rawId: bufferToB64url(assertion.rawId),
        type: assertion.type,
        extensions: assertion.getClientExtensionResults(),
        response: {
          authenticatorData: bufferToB64url(assertion.response.authenticatorData),
          clientDataJSON: bufferToB64url(assertion.response.clientDataJSON),
          signature: bufferToB64url(assertion.response.signature),
          userHandle: assertion.response.userHandle
            ? bufferToB64url(assertion.response.userHandle)
            : null
        }
      };
    }, function (err) {
      // The person closed the device's prompt, or it timed out.
      if (err && err.name === "NotAllowedError") {
        throw new Error(window.trovatoText("No passkey was used. Try again."));
      }
      throw err;
    });
  };

  // Forms that may take a passkey as their proof.
  Array.prototype.forEach.call(document.querySelectorAll("form[data-passkey-proof]"), function (form) {
    var purpose = form.getAttribute("data-passkey-proof");
    var only = form.getAttribute("data-passkey-only") === "true";
    var status = document.createElement("div");
    status.className = "account-page__message";
    status.setAttribute("role", "status");
    status.hidden = true;
    form.insertBefore(status, form.firstChild);

    form.addEventListener("submit", function (event) {
      if (form.querySelector('input[name="passkey_proof"]')) { return; }
      var password = form.querySelector('input[name="current_password"]');
      if (!only && password && password.value) { return; }
      event.preventDefault();
      var submit = event.submitter || form.querySelector('[type="submit"]');
      if (submit) { submit.disabled = true; }
      Trovato.showMessage(window.trovatoText("Follow your device's prompt…"), "status", status);
      Trovato.passkeyProof(purpose).then(function (assertion) {
        var input = document.createElement("input");
        input.type = "hidden";
        input.name = "passkey_proof";
        input.value = JSON.stringify(assertion);
        form.appendChild(input);
        if (submit) { submit.disabled = false; }
        if (form.requestSubmit) { form.requestSubmit(submit || undefined); } else { form.submit(); }
      }).catch(function (err) {
        if (submit) { submit.disabled = false; }
        Trovato.showMessage(err.message, "error", status);
        if (password) { password.focus(); }
      });
    });
  });
})();
