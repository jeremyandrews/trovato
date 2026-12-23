# Image styles

The `trovato_image_styles` plugin serves resized copies of uploaded images. A
template asks for an image in a named style, and the site makes the copy the
first time it is asked for, keeps it beside the original, and serves the kept
copy after that. A site wants it so a page can show a thumbnail or a
screen-sized image instead of the full upload.

**On by default:** yes. The default applies only when a site first discovers
the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with
`trovato plugin enable trovato_image_styles` /
`trovato plugin disable trovato_image_styles`. While it is off, every
`/files/styles/...` address answers "Page not found".

## Configuring it

A copy is at `/files/styles/<style>/<path>`, where `<path>` is the part of the
file's public address after `/files/`. The plugin installs three styles:

| Style | Copy |
|---|---|
| `thumbnail` | cropped to 100 by 100 |
| `medium` | 500 wide |
| `large` | 1000 wide |

Any style named `w` and a width from 1 to 4096, such as `w400`, gives a copy
that wide without defining it. Copies are JPEG unless a style asks for
`avif`, `webp` or `png`. A style's effects are `scale`, `crop`, `resize` and
`desaturate`, applied in order.

In a template, `image_style_url(file=..., style=...)` gives a file's address in
a style, and the `responsive_image` filter writes a `<picture>` with `w400`,
`w800` and `w1200` copies.

There is no admin screen to change the styles. The plugin registers **Image
Styles** (`/admin/config/image-styles`) in the menu, but no route serves it, so
it answers "Page not found". The styles travel with the site's configuration:
`trovato config export` writes them and `trovato config import` reads them
back, which is how you change or add one.

A copy is served only to someone who may see the original. A private file's
copies stay private.

## Permissions

- `administer image styles`: meant for the **Image Styles** screen. It is the
  permission on that menu entry, which no route serves, so today it allows
  nothing.

## With nothing configured

It works with its three styles and the `w<width>` ones. Nothing else needs
setting.

## More

- [Part 3, Step 6](../tutorial/part-03-look-and-feel.md#step-6-files-and-images)
  opens a logo in the `thumbnail` style.
