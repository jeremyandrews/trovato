# Content translation

The `trovato_content_translation` plugin lets you translate an item field by
field into the site's other languages. A visitor reading in a language sees the
translated fields, and the original wherever a field has no translation. Titles
in menus and breadcrumbs, and the rows of a gather, are translated the same way.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_content_translation` /
`trovato plugin disable trovato_content_translation`. It needs `trovato_locale`.
While it is off, the translate screens answer "Page not found" and pages show
the original only.

## Configuring it

There are no settings. The languages you can translate into are the ones at
**Configuration, Languages** (`/admin/config/languages`).

- `/admin/content/<id>/translate`: the item's translations, one row per
  language, with a link to translate into each.
- `/admin/content/<id>/translate/<lang>`: one box per text field of the item's
  content type, each with its original under it. A box left empty is not
  translated, so the page keeps the original there. **Save translation** saves
  it; a translation can also be deleted from here. When the site can reach a
  machine translation provider (the AI provider, for someone with `use ai`, or
  a plugin that fills the text translation slot), the screen also offers
  **Prefill with machine translation**. Nothing is saved until you save.

On a site with more than one language, **Content** (`/admin/content`) also
shows a row per translation.

Translations travel with the site's configuration: `trovato config export`
writes each one as `item_translation.<item id>.<lang>.yml`, and
`trovato config import` reads it back. A field the screen does not offer (a
block list, for example) can be translated that way.

An import is refused what the screen is refused: a translation of a comment,
one into the item's own language, one without a title, and fields that are not
given by name. `--dry-run` names such a file too, and nothing of the set is
written. A file for an item that is not there, or in a language the site does
not have, is refused by itself. A file that says exactly what is stored is never
refused and writes nothing. Every translation an import changes is announced
to the plugins (`tap_item_update`), as a save on the screen is; one it leaves as
it was is not.

## Permissions

- `translate content`: open the translate screens, and save or delete a
  translation of any item you may view.

## With nothing configured

On a one-language site nothing changes: there is no other language to
translate into, and pages show the original. Add a language and the translate
screens offer it.

## More

- [Part 7, Step 4](../tutorial/part-07-going-global.md#step-4-translate-a-conference)
  translates a conference.
- [Translating the interface](../admin/translation.md) covers the interface
  strings, which this plugin does not translate.
