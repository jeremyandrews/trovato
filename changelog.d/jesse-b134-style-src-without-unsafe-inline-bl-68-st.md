The default Content-Security-Policy's `style-src` directive no longer carries
`'unsafe-inline'` (BL-68), closing the half of the policy `script-src` already
closed. Every stock template's and stock script's inline `style=` attribute
moved to a class in the stylesheet for its area, a `data-*` attribute plus a
stylesheet rule, or a CSSOM assignment from a script file; a comment thread's
indent, the one value that was genuinely computed per response, became a
class picked from a depth clamped to six rather than a nonce, because a nonce
cannot attach to an attribute. The installer, the fallback error page and the group pages, which render
outside the theme engine, moved the same way — the installer to a new
`static/css/install.css`, the fallback page and the group pages to rules in
`static/css/base.css`.
A theme or plugin fragment that still carries `style=` keeps rendering: the
browser ignores that one attribute instead of refusing to load, the same
additive contract `script-src` already set for an inline script (BL-08). See
`UPGRADING.md` "`style-src` no longer allows `'unsafe-inline'`" for how to
find one.

A new test renders the front page, login, account recovery, profile,
sessions, tokens, passkeys, an item page, a page-builder page using every
standard component, a gather listing, the admin dashboard, the AI assistant
page and a plugin page, and fails if any carries a `style=` attribute or a
`<style>` element whose nonce the response's own policy does not authorize
(under the default policy, any `<style>`). A lint step greps
`templates/`, `plugins/*/templates/` and `static/js/` for the same thing in
CI, against an allow file for `templates/email/`, which stays inline because
it is never served under the CSP and a mail client needs it that way.
