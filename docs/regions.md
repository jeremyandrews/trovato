# Regions and tiles

A **region** is a place on a page where tiles can be shown. A **tile** is a
piece of a page (some text, a menu, a gather's rows, a search box) placed in
one region. The active theme says which regions exist.

## For a site owner

Open **Structure, Tiles** (`/admin/structure/tiles`). Each tile has a
**Region**, picked from a list of the active theme's regions. Every built in
theme offers the same twelve:

| Region | Shown |
|---|---|
| Top bar | a thin strip above the header, for notices and utility links |
| Header | beside the site name |
| Navigation | under the header |
| Hero | full width under the navigation, for a front page feature |
| Breadcrumb | with the page's trail of links |
| Content top | above the page content |
| Content bottom | below the page content |
| Sidebar | the first sidebar |
| Second sidebar | the second sidebar |
| Footer top, Footer, Footer bottom | three rows in the footer; the last is for small print |

A region with no visible tile draws nothing. One sidebar, two or none: the
content takes the rest of the width, and on a narrow screen the sidebars
follow the content.

Changing the theme never moves a tile. If a tile sits in a region the new
theme does not have, the tiles page marks it **Not shown by this theme**, the
tile stays as it is, and it shows again when you return to a theme that has
that region (or move the tile).

## For a theme author

Declare regions in `theme.toml`:

```toml
[[regions]]
name = "promo"            # lowercase letters, digits, underscores
label = "Promo strip"     # what the tile form shows
landmark = "region"       # region (default), complementary, navigation, none (banner and contentinfo belong to the standard header and footer regions)
```

A theme gets the twelve standard regions from the stock theme; a theme whose
`base` is another theme gets that theme's regions too. A region named like an
inherited one replaces its label and landmark.

Where a region is drawn:

- The stock `page.html` draws every standard region, and every region a theme
  declares beyond them, after Content bottom.
- To place a region yourself, in your own `page.html`, empty the
  `extra_regions` block (`{% block extra_regions %}{% endblock %}`) so the
  region is not drawn a second time, then:

  ```
  {% set region_name = "promo" %}{% set region_class = "" %}
  {% include "elements/region.html" %}
  ```

  The include emits nothing when the region is empty and otherwise the markup
  its landmark asks for (`aside`, `nav` or `section` with an `aria-label`, or a
  plain box).
- The page context has `regions` (machine name to the tiles' HTML, present
  only when there is something to show) and `region_list` (the declared
  regions). `header_tiles`, `navigation_tiles`, `sidebar_tiles` and
  `footer_tiles` still work for one release.
- Style each region in your sheet with `.region--<name>`; the kernel's
  `base.css` gives every standard region a style from the palette's custom
  properties, which a light and a dark palette both carry.
- Keep one banner and one contentinfo: `header` and the footer rows are boxes
  inside the page's own `header` and `footer`.

The design is in [design/themes.md](design/themes.md#regions).
