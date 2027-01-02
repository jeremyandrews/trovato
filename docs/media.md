# Media items

Every permanent file belongs to one media item: an item of kind `media` with a
title, an author, revisions and fields of its own. The `trovato_media` plugin
ships five types: `image`, `document`, `video`, `audio` and `remote_video`. A
file attached to an item through a File field gets its media item when the item
is saved. Who may see and change media items is in
[Admin permissions](admin-permissions.md#media-items).

## The media library

`/admin/content/media` (**Content > Media**) lists every media item of the
site, published or not, for people who hold `access media overview`. `/media`
is the same list in the site's theme, for editors who work there.

- **Grid** shows a picture of each image, with its alternative text or "No alt
  text", and an icon for anything else. **Table** shows the name, type, author,
  status and when it was last changed. The choice is remembered for you, in
  both places.
- Sort by newest, oldest, name (A to Z or Z to A) or recently changed.
- Narrow the list with **Words** (in the name, alternative text, caption or
  file name), **Type**, **Status**, **Language** (on a site of more than one),
  **Author** (once the list is filtered by a name, the field offers the names
  that start with it, and in the table the authors the page shows),
  **Mine** and **Missing alt text** (images with no alternative text that are
  not marked decorative, published or not; only those whose alternative text
  you may read). The filters combine, and stay on the sorts and the pager:
  **Mine** with someone else's name in **Author** lists nothing.
- **Type** alone, and **Mine** or **Author** sorted by age without a type,
  read an index. Any other filter searches at most 5,000 media items a page:
  when it finds fewer than a page among them it shows those with **Continue
  searching**, which goes on from where it stopped. A page that finds none
  says so and keeps its links to the pages before and after it. Matches are
  not ranked or counted.
- A page holds 50, with "Next page" and "Previous page" and no page numbers.
  An older link to a numbered page opens the first one.
- The name opens the media item's edit form, for someone who may edit it.

`/admin/media`, the address of the older list of files, opens the library. The
files themselves are at `/admin/content/files`.

## Adding, editing and deleting media

- **Add media** on the library, or `/admin/content/media/add`, lists the media
  types you may create. Each opens the type's form at
  `/admin/content/media/add/{type}`: the name, the file, uploaded in the form,
  and the type's other fields, such as an image's alternative text. A saved
  media item is in the library. A file belongs to one media item: a file chosen
  with "Browse media" that is already another media item's is refused, and
  the form says to use that media item or upload the file again.
- The name in the library opens `/admin/content/media/{id}/edit`, the same
  form with the item's values. Below it, **Used in** lists the items that use
  it, twenty at a time with "Next page": only those you may view. A holder of
  `administer media` also sees how many uses it has, and how many uses on the
  page are in items they may not view.
- **Delete** asks first. A media item a published item or an item in a
  stage uses is not deleted, from here or from the generic delete of an
  item, its tool or a plugin: the page says so and names up to ten of the items using it. A holder of `administer media` may tick **Delete even if used**; the
  items keep a reference to nothing, which their pages skip. A media item only
  unpublished items use is deleted once you confirm; the page names them.
- Deleting a media item removes its files and their image style derivatives
  from storage, and a CDN in front of the site is told to drop them. A file
  the storage fails to remove is not served, and the file cleanup tries it
  again.
- In the **Table** display, tick rows and **Delete selected** to delete up to a
  page of them at once. The confirmation names those in use, which are skipped
  unless you hold `administer media` and tick **Delete even if used**.
- The table has a **Uses** column for holders of `administer media`.
- Saving a media item tells the page cache and a CDN to drop the pages of the
  items that use it; past 500 of them, they drop every page, as for any change
  that large.
- Editing a media item needs `access media overview` and the media
  permission to edit it, not the content administration permissions.

## An image's alternative text

The alternative text of an image is a field of its media item, and is edited
nowhere else. A published image needs the text or the decorative mark.

- The grid of [the media library](#the-media-library) shows the text of each
  image. Its name there, and "Edit" on a file's own page, open the media item's
  edit form.
- The accessibility report (`/admin/reports/accessibility`) lists the images
  whose media item has neither, each with a link to that form.
- A config set's `file` entry may carry an `alt_text`. It becomes the media
  item's text when that has none, and never replaces words an editor gave it.

## The Media field

A **Media** field on an item type holds media items: the photos of a post, the
programme of an event. Add one under **Structure**, the type, **Fields**, on
any type. File is no longer offered for a new field; the File fields a site has
keep working.

The field's own page has two settings:

- **Media types**: the types it takes. None checked means every type.
- **Image style**: the style its images are shown through, when the image
  styles plugin is enabled. None means the sizes the theme chooses.

**Number of values** says how many media items it holds.

On an item's form the field lists the media the item holds. It works without
JavaScript, in three ways:

- **Find media** lists more to choose from: the newest 50 media items of the
  field's types that hold the words you typed and that you may use, or simply the
  newest when you typed none. What you chose stays chosen, and the rest of the
  form keeps what you typed. When there may be more, the form says so and
  **Show older** goes on from there. One search looks through 5,000 media items at
  most, so for a rare word it can list none and still offer to go on.
- **Upload a file** makes a media item from a file on your computer when you save
  the item, and adds it to the field. The file's type decides the type of the
  media item, and it is published or not by the rules of that type, not by the
  item's. It is offered to people who may create media.
- **Alternative text of the uploaded image** is beside the upload, with a
  checkbox for an image that is decoration. A published image needs one of the
  two: without them the form comes back with the message beside the text, and
  nothing is saved. Choose the file again then, as a browser never sends it back.

To choose several, or to leave one out, hold Ctrl (Command on a Mac) and click.
A field that is full refuses one more, chosen or uploaded: leave one out first.

On the page, an image is shown with the alternative text of its media item
(empty when it is marked decorative), a document as a link with its size, audio
and video in a player with a link to the transcript when there is one, and a
remote video as a link to its address.

A translated item shows the media of its original: the field is the same in every
language, unless its choice **In other languages** says that each has its own.

The words of a media item are translated on the item itself: its name, its
alternative text and a transcript. **Translate** is a tab on its form and a link
beside it in the media library, for who may edit it. A page in Italian then shows the
Italian words wherever the media item is used, and the item's own where it has none.
The file is the same in every language: replacing it leaves the translations as they
are, so look at their alternative texts when the new picture shows something else.

A listing draws what its lens names: add the field to the type's `summary` lens,
with the `media` look, to show it there.

### Media visitors are not shown

A media item that is not published, or that is in a group, is not shown to
visitors by a Media field, and its file is not served to them for it. The form
marks each such choice "not shown to visitors", and saving a published item
that holds one shows a warning naming it. The save is never refused for it.
Publish the media item and it appears. The people who see every media item, and
the one who uploaded it, see it on the page meanwhile.

## The `media` type of an older site

Before media items, the plugin declared a content type named `media`. A site
that had it keeps it as a sixth media type, which accepts any file:
`field_file` (File, required), `field_alt_text` (Text), `field_caption` (Text,
long), `field_credit` (Text) and `decorative`. A new site does not have it. The
two sections below are about this type.

## How a media item's page renders

The plugin's migration `004_media_full_lens.sql` stores a `full` lens for
`media` (a site's own `full` lens for `media` is kept). Like any lens, a site
builder edits it and a theme overrides it. It lays out `media_top` and draws
`field_file` with the `media_figure` look in the `media` region, and nothing else:

- one `<figure>` holds the image, then a `<figcaption>` holding the caption
  (through the item's text format) and the credit (plain text, in
  `<span class="media__credit">`). With neither, there is no `<figcaption>`;
- the image is the original file, not an image style;
- the image's `alt` is `field_alt_text`, else the text of the media item that
  owns the file, else `alt=""`. Alt text is never shown as words, and a file that is not an image
  has none;
- there are no field labels;
- a file that is not an image is a link with its filename and size.

These come from the `media_figure` look and its `alt_field`,
`caption_field` and `credit_field` settings.

## Referenced media items

A page whose `RecordReference` field points at an item of this type gets one
`referenced_items.<field>` entry per item the viewer may view, with the keys
`id`, `title`, `type`, `url`, `files`, `image`, `caption` and `credit`.
`caption` is filtered HTML and `credit` is plain text; each is null when empty.
The stock `templates/elements/field--record-reference.html` prints an image
that has either as a figure, with a `<figcaption>` under the image. See
[Design-Render-Theme](design/Design-Render-Theme.md).
