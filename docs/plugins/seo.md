# SEO structured data

The `trovato_seo` plugin adds Schema.org structured data (JSON-LD) to every item
page, which search engines read to show richer results. The `@type` follows the
item's type: `blog`, `article` and `news` are `Article`, `event` and
`conference` are `Event`, `faq` is `FAQPage`, and anything else is `Article`.
Each script carries the title as the headline, a description of up to 160
characters taken from `field_description` or else `field_body`, and the date
the item was created. A `page` item also gets a `WebSite` script that points
search engines at `/search?q=`.

**On by default:** yes. The default applies only when a site first discovers the plugin; turn it on or off at **Plugins** (`/admin/plugins`) or with `trovato plugin enable trovato_seo` / `trovato plugin disable trovato_seo`.

## Configuring it

There is nothing to configure. The plugin declares a menu entry at
`/admin/config/seo`, but nothing serves that address: it answers 404, and there
are no global SEO defaults to set.

The manifest promises meta tags, Open Graph and `sitemap.xml`. This plugin does
not make those. The kernel does, whether the plugin is on or off: each page's
meta description, canonical link and Open Graph and Twitter card tags in the
page head, and `/sitemap.xml`, `/robots.txt` and `/llms.txt`. The plugin adds
only the JSON-LD, plus a hidden `seo-metadata` element with the description and
an Open Graph type for a theme's scripts. Both go in the page body, after the
item's content, because a plugin cannot reach the page head.

## Permissions

- `administer seo`: declared for a global settings screen, which does not exist.
- `edit seo fields`: declared for per-item meta title, description and robots
  fields, which do not exist; nothing checks it.

## With nothing configured

It works at once: every item page carries its JSON-LD script. An item with
neither `field_description` nor `field_body` gets a script with no description.
Turning the plugin off removes only the JSON-LD; the meta tags and the sitemap
stay.

## More

- [The sitemap](../sitemap.md) covers `/sitemap.xml` and `/llms.txt`, which the kernel serves.
