# Menus

How menus are stored, who edits them and which ones every site has. Menu links
as items are a later step, planned in
[media-tiles-menus-as-items.md](media-tiles-menus-as-items.md#menu-links).

## A menu is a record

The `menu` table holds one row per menu of a site.

| Column | Meaning |
|---|---|
| `tenant_id`, `name` | the key: the site, and the menu's machine name. The name never changes |
| `label` | what people call it |
| `description` | what it is for, shown to the people who edit menus |
| `max_depth` | how deep its links may nest, 9 unless set. Stored and exported; no screen edits it and nothing enforces it yet |
| `link_types` | the link types its links may be, empty for any. Stored and exported for the later step |
| `settings` | anything else, empty today |

The links stay in `menu_link` and name their menu in `menu_name`. There is no
foreign key; three rules keep the two together:

- **A link always has a menu, and so does a tile that shows one.** A trigger on
  `menu_link`, and one on `tile`, makes the record when a menu without one is
  named, whatever wrote it: a new site's
  seed, a config import, a plugin's own statement, or the previous release
  running beside this one during an upgrade. The label is then the name made
  readable: `partner_links` becomes "Partner links".
- **A menu in use is not deleted.** While it has a link on any stage, or a tile
  on any stage names it, the delete is refused and the refusal says which. A
  link or a tile being written holds the record until it is committed, so
  neither can slip past a delete.
- **The standard menus are always there**: offered with no record, and never
  deleted.

A config export writes each menu as `menu.<name>.yml`, and an import reads the
menus before the tiles and the links. A set from before menus were records
still loads: its links make their menus.

An export of a whole network (without `--site`) holds the main site's menus. Its
links and tiles name no site, so a hosted site's menus are exported with
`--site`, like everything else that is that site's own.

## Where a link may lead

One rule, `menu::link_path::validate`, for the screens, the tools and a config
import:

- a path of the site, beginning with one `/`;
- or a whole `http`, `https` or `mailto` address.

Every other scheme is refused, and so are `//host`, a backslash (a browser
reads `/\host` as `//host`), `..` written plainly or encoded, spaces and
control characters. The trigger on `menu_link` refuses any other scheme too,
for a writer that goes around the rule.

A link off the site is never the current page, gets no language prefix and is
not hidden by an access check.

## Who edits menus

| Where | Permission |
|---|---|
| a single site, and a network's own site | `administer menus` |
| a hosted site, on its own host | `administer site menus`, over that site's menus only |

`administer menus` replaced `administer site` for the menu screens, the menu
tools and the item form's menu settings. The upgrade gave it to every role
there that held `administer site`. No hosted site's role can hold it. Showing a
menu is placing a tile, which takes the tile permission.

## Which menus an item form offers

A content type names them in `settings.menus`, edited on the type's page under
**Menus**. A type that was never asked offers `main` and `footer`; one that
names none leaves the menu settings out of the form. A menu that already holds
a link to the item is always offered for that item, so the link can be changed
or taken away.

On a hosted site the owner sets this for the site's own types. A type the
network shares is the network's to change.

## What other systems ship

| System | Menus or menu places it ships | Source |
|---|---|---|
|Drupal|Main navigation, Footer, User account menu, Administration, Tools|[Concept: Menu](https://www.drupal.org/docs/user_guide/en/menu-concept.html), [menu_list_system_menus](https://api.drupal.org/api/drupal/core%21includes%21menu.inc/function/menu_list_system_menus/9)|
| WordPress | set by the theme. Twenty Twenty: two header menus, mobile, footer, social icons. Twenty Twenty-One: primary, and a footer menu that draws social links as icons | [Twenty Twenty](https://wordpress.org/documentation/article/twenty-twenty/), [Twenty Twenty-One](https://wordpress.org/documentation/article/twenty-twenty-one/), [Navigation menus](https://developer.wordpress.org/themes/classic-themes/functionality/navigation-menus/) |
| Ghost | primary (header) and secondary (footer in most themes) | [Updating navigation](https://ghost.org/help/updating-navigation/), [navigation helper](https://docs.ghost.org/themes/helpers/data/navigation) |
| Squarespace | main navigation; secondary and footer navigation in some version 7.0 templates. Pages left out of all of them are listed as "Not linked" | [Secondary and footer navigation in version 7.0](https://support.squarespace.com/hc/en-us/articles/217997547-Secondary-and-footer-navigation-in-version-7-0), [The Not linked section](https://support.squarespace.com/hc/en-us/articles/360025899552-The-Not-linked-section) |
| Shopify | main menu, footer menu, customer account main menu. The default menus cannot be deleted or renamed | [Understanding navigation](https://help.shopify.com/en/manual/online-store/menus-and-links/understanding-navigation), [Menu object](https://shopify.dev/docs/api/admin-graphql/latest/objects/Menu) |

Read from the table:

- **Main** and **footer** are in all five.
- **Account** is in the first and the last of them, as a menu of its own.
- A **secondary** menu near the header is in WordPress and Squarespace.
- **Social** links drawn as icons are a menu in WordPress.
- The Administration and Tools menus are the admin area's own
  navigation, which Trovato builds from its pages, not from a menu.

No other menu is in most of them, so none is added to the six this work set out
with: `main`, `footer`, `social`, `legal`, `utility` and `account`. `legal` is
in none of the five as a menu; a site needs one place for its privacy notice
and terms, and people otherwise crowd them into the footer menu.

`main` and `footer` are standard menus now. The other four arrive with the
tiles that draw them.
