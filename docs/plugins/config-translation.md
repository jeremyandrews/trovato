# Config translation

The `trovato_config_translation` plugin is meant to translate the site's
configuration into its other languages, the way content translation translates
items. In this checkout it only stores such translations: it creates the
`config_translation` table (one row per configuration entity and language) and carries its rows through configuration
export and import. Nothing in the kernel reads them yet, so a stored
translation changes nothing a visitor or an editor sees.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_config_translation` /
`trovato plugin disable trovato_config_translation`. It needs `trovato_locale`.

## Configuring it

There is no admin screen. The plugin registers **Config Translation**
(`/admin/config/translate`) in the menu, but no route serves it, so it answers
"Page not found".

`trovato config export` writes the stored translations with the rest of the
site's configuration, and `trovato config import` reads them back. That is the
only way to add one.

## Permissions

- `translate configuration`: meant for the **Config Translation** screen. It is
  the permission on that menu entry, which no route serves, so today it allows
  nothing.

## With nothing configured

Nothing visible. The table is empty, and it would make no difference if it
were not.

## More

- [Content translation](content-translation.md) translates items.
- [Locale](locale.md) translates the interface strings.
