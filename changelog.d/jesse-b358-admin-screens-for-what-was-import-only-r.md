The custom robots.txt text, the eight AI crawler toggles and a plugin's own
settings were all added with a reader and no writer: the `robots_txt` handler in `routes/sitemap.rs` read
`robots_txt_custom` and the crawler flags from the day the AI crawler blocks
shipped, and a plugin's `plugin.{plugin}.{key}` variable has always been
readable through `host::variables_get`, but neither had a form, because a
specific setting needs a specific field with its own schema and nobody had
written one yet.

`/admin/config/site` now has a "Search engines" section: the custom text,
validated as plain text at most 8 KiB after its line endings are normalised,
refusing a NUL or other control character besides newline and tab; and one
checkbox per AI crawler, generated from the kernel's own list so there is
one source for it. The robots.txt route now reads its nine settings in a
single query instead of nine.

A plugin manifest declares a setting under `[config.settings]` through the
kernel's shared settings schema, the one the page builder and the display layer
use: its kinds are `text`, `integer`, `number`, `boolean`, `select`, `url`,
`duration`, `email` and `secret`, with optional `advanced`, `section`, cross
setting rules and a summary sentence. It gets a screen at
`/admin/plugins/{plugin}/settings` with no other code: the kernel renders
and validates exactly what the manifest declares, and reads or writes only
those keys, and a posted key it does not declare is refused. A secret setting is never rendered once stored, only whether one
is set, and is treated by config export and import the same way the
kernel's own hardcoded secret keys are. `trovato_captcha` declares its
Turnstile secret key this way, and the two CDN purge plugins declare their
URL, zone and secrets, in place of the kernel's hardcoded list entries for
them. A setting saved here is stored where the plugin reads it, and a
submission writes all its changes in one transaction. The settings page
shows a value the plugin stored itself (every value `host::variables_set`
writes is a string) as the boolean or number it holds.

An undeclared `plugin.{plugin}.{key}` is unchanged: it is the plugin's own
runtime state, and still has no screen, by the same decision that already
ruled out a generic `site_config` editor.
