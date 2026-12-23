**Behavior change:** stylesheets and scripts are versioned by their content.
`asset_version()` returned the kernel's version number, which does not change
between two builds of one release, so for up to a day after an upgrade a
browser drew the new pages with the stylesheet it already held: the sticky bar,
for one, scrolled away. It now returns a hash of the static files the install
serves, computed at start, and every kernel stylesheet and script address
carries a version; a plugin's file carries its own hash, as a theme's does.
Templates that call `asset_version()` need no edit. A stylesheet or script
asked for without the server's current version is now sent with
`Cache-Control: no-cache` (a 304 when nothing changed) instead of a day's
lifetime. Images, fonts and the search index keep theirs. (BG30q)
