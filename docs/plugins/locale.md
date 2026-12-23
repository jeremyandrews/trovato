# Locale

The `trovato_locale` plugin holds the translations of the interface: the fixed
words templates and the kernel show, such as "Save configuration" or "Page not
found". You load them from gettext `.po` files, the format every translation
tool writes, so a site in Italian can show its buttons and messages in Italian.
It translates interface strings only, not your content (that is
[content translation](content-translation.md)).

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_locale` / `trovato plugin disable trovato_locale`.

## Configuring it

There is no admin screen. The plugin registers **Locale**
(`/admin/config/locale`) and **Import Translations**
(`/admin/config/locale/import`) in the menu, but no route serves either, so
both answer "Page not found".

Load translations from the command line instead:

```sh
trovato locale import --language it it.po
```

Each translated entry is added, or replaces the one stored. Entries marked
fuzzy and entries with an empty translation are skipped. Running servers read
the new strings on the next request. `trovato config export` writes the
strings with the rest of the site's configuration, and `trovato config import`
reads them back.

The languages themselves are set by the kernel at **Configuration, Languages**
(`/admin/config/languages`), not by this plugin.

## Permissions

- `administer locale`: meant for the **Locale** screen. It is the permission on
  that menu entry, which no route serves, so today it allows nothing.
- `translate interface`: meant for the **Import Translations** screen. The same
  is true: it allows nothing yet.

## With nothing configured

No strings are stored, so every interface string shows in its English source,
whatever language the page is in. Nothing breaks: templates translate the same way whether the plugin is on or
off.

## More

- [Translating the interface](../admin/translation.md#adding-a-translation):
  how strings reach translation, the `.pot` template, plurals and context.
- [Part 7, Step 6](../tutorial/part-07-going-global.md#step-6-interface-strings)
  imports an Italian `.po` file.
