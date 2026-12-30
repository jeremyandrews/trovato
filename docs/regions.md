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

### Menus

Six menus have a tile from the start. Each shows once its menu has a link, and
you may move, change or remove any of them:

| Menu | Where | What for |
|---|---|---|
| Main | Navigation | the bar people find their way by. On a phone it opens with the Menu button |
| Footer | Footer | the same pages again, or others |
| Social links | Footer | your profiles elsewhere, drawn as icons |
| Legal | Footer bottom | privacy, terms, the imprint, in small print |
| Utility | Top bar | a few links beside the main ones |
| Account | Top bar | Log in, Profile, Logout and what you add |

Add links under **Structure, Menus**. For a menu of your own, choose **Add menu**
there, give it links, then under **Structure, Tiles** add a tile of the type
**Menu**, pick the menu, a region, and under **Show as** the way it is drawn.

On a site from before these tiles, the main, footer and account links may still
be drawn by the page itself, in the header and the foot. They become tiles when
you choose another theme, or add a tile for that menu shown its standard way.

Changing the theme never moves a tile. If a tile sits in a region the new
theme does not have, the tiles page marks it **Not shown by this theme**, the
tile stays as it is, and it shows again when you return to a theme that has
that region (or move the tile).

### One tile in several places

A tile and its places are two things. The tile is the content. A **placement** says where
it is shown: a region, one theme or every theme, a weight, and conditions of its
own. The same tile can then be placed any number of times, and an edit of it
shows in every place. A site may have up to 500 placements for each theme, and
500 for every theme.

Today a tile you add on the tile screens gets one placement, for every theme, and
the tile's form sets both. A screen for more places, and for the conditions the
form does not have, is coming. When a tile is in several places, a change of its
region, weight, visibility or **Active** is about the one you opened, a change of
the rest is about all of them, and **Delete** takes away the one, and the tile
with the last.

A placement is shown when all of its conditions hold. A condition left empty is
no rule.

| Condition | Shown |
|---|---|
| `audience` | to `anyone`, or only to `anonymous` visitors or `authenticated` people |
| `roles` | to a holder of one of these roles |
| `item_types` | on the page of an item of one of these content types |
| `languages` | on pages in one of these languages |
| `paths` | on pages whose path matches one of these patterns |
| `paths_exclude` | on pages whose path matches none of these patterns |

A name is checked when you save: a role, content type or language the site does
not have is refused, and so is a pattern that does not read. What a placement
holds already is left alone, so a role deleted later does not stop you from
changing something else.

A **path pattern** is matched against the whole path, and capital letters count.
Each list may hold 100 patterns of up to 255 bytes.

| Write | For | Example |
|---|---|---|
| `*` | any characters except `/` | `/blog/*` is `/blog/summer`, not `/blog/2026/summer` |
| `**` | any characters, `/` too | `/blog/**` is both |
| `?` | one character except `/` | `/page?` is `/page1` |
| `{a,b}` | either one | `/{news,blog}/**` |
| `[abc]`, `[a-z]` | one of these characters | `/archive/[0-9][0-9]` |
| `\` | the next character as itself | `/faq\?` is the path `/faq?` |

`/shop{,/**}` is `/shop` and everything under it. Write a path as you read it,
with its accents and spaces, not percent encoded.

The older spelling of `trovato import`, the tile tools and `tile.*.yml` files stays
as it was: there a rule is the path as its address has it (`/caf%C3%A9`), only a
`*` at the very end is special, and it matches anything, `/` too.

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

### The standard menus in a theme

A theme gets the six standard menus' tiles from the stock theme, so a theme
that keeps the stock `page.html` has nothing to do but look at them. To move
one, declare a tile of the same `machine_name` in `theme.toml`:

```toml
[[tiles]]
machine_name = "social_menu"
label = "Social links"
region = "header"
tile_type = "menu"
config = { menu_name = "social", display = "social_nav" }
weight = 0
```

- **With a `page.html` of your own**, leave the main, footer and account menus
  to their tiles: draw the header's links only when there is something in them,
  and the account links only when `account_in_tiles` is not true. Copy the
  header of `templates/page.html`. A template that never reads
  `account_in_tiles` is taken to draw those three itself, and their tiles stand
  aside.
- Draw the regions the tiles are in (`top_bar`, `navigation`, `footer`,
  `footer_bottom`), and `logout_form` last on the page: Logout posts it.
- Style them through `.main-nav`, `.menu-row` and the one of each:
  `.footer-nav`, `.social-nav`, `.legal-nav`, `.utility-nav`, `.account-nav`.
  Text takes the colour of the region it is in, so give your top bar and footer
  a text colour that reads on their fill. `static/css/menus.css` has the
  defaults.
- Override one's markup as `elements/tile--<display>.html`.
- A theme in this repository is held to all six by `theme::menus_tests` and the
  Theme accessibility job.

The design is in [design/themes.md](design/themes.md#regions) and
[design/menus.md](design/menus.md).

