The sessions page and the passkeys page work again. Each ran on an inline
`<script>` block, which the site's Content-Security-Policy blocks, so signing
a device out, renaming one, registering or removing a passkey and removing a
password did nothing. Their scripts are now `static/js/sessions.js` and
`static/js/passkeys.js`; they read the CSRF token from the page's
`csrf-token` meta tag and whose sessions they show from data attributes. That
closes BL-08: account recovery, the admin recovery settings and the inline
`on*=` handlers had already moved to files.

A test (`routes::template_script_tests`) now reads every kernel and plugin
template and fails on a `<script>` without `src` (a JSON data block is
allowed) or an `on*=` attribute, so the next one fails `cargo test` rather
than a visitor. Email templates are not checked.

The sessions page also showed each device's browser string escaped twice
(`Mozilla&#x2F;5.0`); it is escaped once.
