/* The code step of a sign in: a second click must not send the code twice. The
   server takes a code once, so the second answer would say that the sign in is
   over while the first one signs in. */
(function () {
  "use strict";
  var card = document.getElementById("login-verify");
  var form = card && card.querySelector("form");
  if (!form) { return; }
  var sent = false;
  form.addEventListener("submit", function (event) {
    if (sent) { event.preventDefault(); return; }
    sent = true;
  });
  /* Back to this page from the browser's memory: it may be sent again. */
  window.addEventListener("pageshow", function () { sent = false; });
})();
