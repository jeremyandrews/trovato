# Media items

Every permanent file belongs to one media item: an item of kind `media` with a
title, an author, revisions and fields of its own. The `trovato_media` plugin
ships five types: `image`, `document`, `video`, `audio` and `remote_video`. A
file attached to an item through a File field gets its media item when the item
is saved. Who may see and change media items is in
[Admin permissions](admin-permissions.md#media-items).

## An image's alternative text

The alternative text of an image is a field of its media item, and is edited
nowhere else. A published image needs the text or the decorative mark.

- `/admin/media` lists the files with the text of each one's media item. "Edit"
  there, and on a file's own page, opens the media item's edit form.
- The accessibility report (`/admin/reports/accessibility`) lists the images
  whose media item has neither, each with a link to that form.
- A config set's `file` entry may carry an `alt_text`. It becomes the media
  item's text when that has none, and never replaces words an editor gave it.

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
