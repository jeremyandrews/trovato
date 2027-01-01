# Content translation

The `trovato_content_translation` plugin lets you translate an item field by
field into the site's other languages. A visitor reading in a language sees the
translated fields, and the original wherever a field has no translation. Titles
in menus and breadcrumbs, and the rows of a gather, are translated the same way.

Media items, tiles and menu links are translated too, on the same screen: a picture's name
and alternative text, a tile's title and text, the text of a link. **Translate** is a tab
on the form of the item, and a link beside it in **Content**, **Media**, **Tiles** and on
the page of a menu.

A menu link that is not translated shows the translated title of its page when its text is
the page's own title, to people who may see the page. Otherwise it shows its original text.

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
  language, with a link to translate into each. The address is the same for a media
  item, a tile or a menu link, whose screens are under **Media**, **Tiles** and **Menus**.
- `/admin/content/<id>/translate/<lang>`: one box per text field of the item's
  content type and for the title of each link, with its original under it. A box
  left empty is not translated, so the page keeps the original there. The form names
  what is the same in every language: a file, a price, a tile's region, weight and
  visibility, a link's address, parent, weight and menu. Change those on the original. **Save
  translation** saves it, and keeps what was saved before as a version. **Remove
  the Italian translation**, or whichever language it is, takes the language off the
  site and keeps its words: the form still shows them, and saving it brings the
  translation back. **Delete for good**
  is another page: it says how many versions go, and which stages hold one, and
  deletes the words with their whole history. When the site can reach a
  machine translation provider (the AI provider, for someone with `use ai`, or
  a plugin that fills the text translation slot), the screen also offers
  **Prefill with machine translation**. Nothing is saved until you save.

- `/admin/content/<id>/translate/<lang>/revisions` (the tab **Revisions**): every
  saved version of that language. Compare two, look at one, or go back to one with
  **Revert**. Going back makes a new version with the old words and changes no other
  language, and it brings a removed language back. Words of a field that is gone, or
  that is the same in every language now, stay in the old version, and the list
  names those fields.

### Drafts and review

**A type without moderation.** The form has a box, **Published**. Leave it ticked and
saving publishes, as ever. Without it the words are saved as a draft: visitors keep
what is on the site, which is the original while the language was never published. The
form shows the draft the next time, and says that it waits.

**A type with moderation.** The form has the states of the type's workflow in place of
the box, as the item's own form has. A translator who may not publish saves a draft,
and an editor publishes it. Each language goes by itself: a draft in Italian waits
beside the published Italian words, and touches neither the original nor another
language. **Moderated content** (`/admin/content/moderated`) lists the translations
that wait beside the items, with the language, and leads to the words. The button
that removes the translation is there for who may archive.

A translator needs `use editorial transition create_new_draft` (or the like of your
own workflow) besides `translate content`.

When somebody saved a draft while your form was open, a first one too, saving says so
and shows your words again. Compare them with the draft first: saving once more goes
over it, and the draft stays in the versions. It says so too when somebody took the
translation off the site meanwhile.

### When the original changes

When the words of the original change after a translation was saved, the screens of
that language say so and name what changed. Bring the translation up to date, or, if
it still fits, save it as it is: the note goes away. A change that needs no
translation, such as a price, is not mentioned. A field that you may not view is not
in the form, and saving keeps its translation. When such a field changed too, the
note stays until someone who may view it has saved the translation. When the version
of the original that a translation was written from is no longer kept, the note says
that it is not known whether the original changed since.

Going back on the original (its own **Revisions**) can change other languages too,
since a price or a photo is the same in all of them. Each version in that list says
which languages it would change, and in which fields.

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

A translation that was removed is exported too, with `status: 0`, and imported as
one that is not shown. A file without a `status` is shown. A draft that waits beside
published words is not exported. An import on a type with moderation is refused while
such a draft waits; on another type it leaves the draft waiting.

## What a translation holds

A value that means the same in every language is the item's own, whichever
language the reader has: a number, a date, a file or photo, a reference, the
address of a link. Change it once, on the item, and it changes everywhere. Texts,
long texts and block lists are each language's own, and so is a link's title. The
settings of a tile (which menu or gather it shows, and how) are the tile's own.

The choice **In other languages** on a field's form changes that for one field: a
photo with words in it can differ in each language, or a product code that is a
text can be the same in all. The form of a field that the kernel fills in, such as
the MIME type of a picture, has no such choice. Making a field the same in every language while a
translation has a value of its own there asks first, and lists them. The values
stay stored, and come back when you change the field back. A config import that
would do the same is refused.

A link whose address was each language's own keeps its title in each language when
only the title is translated from then on. On the translate screen, emptying the box
of a link's title means that it is not translated: readers see the original's title,
or, where the language has its own address, a link without one.

A picture or file that a translation uses is served to whoever may view the item,
also when nothing else uses it. Removing the translation takes it off the site again, and
so does making its field the same in every language.

A translation is an item of its own beside the original, of the type
`translation`. It has no page and is in no listing, search, count or sitemap of
its own. It goes when the item is deleted, moves with it between stages, and stays
when the account of its translator is erased.

## Permissions

- `translate content`: open the translate screens of content, and save or remove a
  translation of any content you may view (on a type with moderation, by the
  transitions of its workflow that you may use), read the versions of its translations, and go
  back to one.
- Who may edit content may read and go back in its translations too.
- A media item or a tile is translated by who may edit it: `edit any media` (or `edit
  own media` for one's own), and the permission that opens the tile screens.
  `translate content` is about content, and opens neither.
- Who may delete an item may delete a translation of it for good.

## With nothing configured

On a one-language site nothing changes: there is no other language to
translate into, and pages show the original. Add a language and the translate
screens offer it.

## More

- [Part 7, Step 4](../tutorial/part-07-going-global.md#step-4-translate-a-conference)
  translates a conference.
- [Translating the interface](../admin/translation.md) covers the interface
  strings, which this plugin does not translate.
