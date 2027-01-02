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
- The name opens the edit form, for someone who may edit that media item.

`/admin/media`, the address of the older list of files, opens the library. The
files themselves are at `/admin/content/files`.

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

## A file's name and its addresses

A file shown in an item's text, by an address (`/files/{name}` or
`local://{name}`), belongs to a media item and is referenced by that item just
as one attached through a field is. One rule reads and prints those addresses,
and it lives in one place, `crate::file::address`:

- **Any valid UTF-8 name.** Spaces, brackets, quotes, `&`, `%`, `#`, `?`, `+`,
  accents, other scripts and emoji are ordinary characters, and so are two dots
  inside a segment (`a..b.jpg`). A name is refused only when it is empty,
  starts with `/`, holds a NUL, another control character or `\`, or has a
  segment that is exactly `.` or `..`. Such a name names nothing, and the
  `/files/` route answers 404 for it.
- **Stored decoded, printed encoded.** `file_managed.uri` and `public_path` hold
  the name as it is. Every address the kernel prints, on its own host or under
  a file store's or CDN's base URL, has each segment percent encoded
  (`IMG_2459 (1).jpg` is `IMG_2459%20%281%29.jpg`); an ordinary name prints as
  itself.
- **Read as a browser would.** A text may hold an address plain, percent
  encoded, or with HTML entities. After `/files/`, `?` and `#` end the path and
  percent sequences are decoded (a path that is then not UTF-8 is read
  literally, so `100%.jpg` is itself). After `local://` the key is tried as
  written first, then decoded.
- **The longest stored name wins.** Where a name ends cannot be told from the
  characters (`see /files/a/b (1).jpg here`), so each address gives every
  place it could end, up to the quote that opened its attribute, `<`, `>`, a
  backtick, a line break or the end of the text, and the longest that is a
  stored file of the item's own site is the one it names. A file of another
  site is never named.
- **Accents typed two ways.** An exact match wins; when there is none, a name
  that matches once both are NFC normalized counts, when exactly one file of the
  site does. Files copied from a Mac often have decomposed accents. The
  `/files/` route and the reference index answer alike.

Who may fetch the file does not change: a visitor may when an item they may see
uses its media item. A site upgraded from an earlier release whose texts hold
such names runs `trovato references rebuild` once (see
[UPGRADING](../UPGRADING.md)). The rebuild gives permanent files a media item;
a temporary upload an item names gets one when someone saves that item.
