# Menus

How menus are stored, who edits them and which ones every site has. A menu link is
an item ([below](#links-are-items)); the plan is in
[media-tiles-menus-as-items.md](media-tiles-menus-as-items.md#menu-links).

## A menu is a record

The `menu` table holds one row per menu of a site.

| Column | Meaning |
|---|---|
| `tenant_id`, `name` | the key: the site, and the menu's machine name. The name never changes |
| `label` | what people call it |
| `description` | what it is for, shown to the people who edit menus |
| `max_depth` | how deep its links may nest, 9 unless set, 16 at the most: **Most levels** on the menu's form, `max_depth` for the tool `menu_update`. A link is not saved deeper than that, and the number is not made smaller than its links need |
| `link_types` | the link types its links may be, empty for any. Stored and exported for the later step |
| `settings` | anything else. `overrides` is what the site says of the [entries plugins put in the menu](#entries-of-plugins) |

The links are items that name their menu in `item.menu_name`. There is no
foreign key; three rules keep the two together:

- **A link always has a menu, and so does a tile that shows one.** The
  record is made when a menu without one is named, by a new site's seed, a screen,
  a tool or a config import. A statement that writes a link past the kernel names a
  menu the site has, or the database refuses it. The label is then the name made
  readable: `partner_links` becomes "Partner links".
- **A menu in use is not deleted.** While it has a link on any stage, or
  a tile that names it, the delete is refused and the refusal says which. A link or
  a tile being written holds the record until it is committed, so neither can slip past a delete.
- **The standard menus are always there**: offered with no record, and never
  deleted.

A config export writes each menu as `menu.<name>.yml`, and an import reads the
menus before the tiles and the links. A set from before menus were records
still loads: its links make their menus.

An export of a whole network (without `--site`) holds the main site's menus. Its
links and tiles name no site, so a hosted site's menus are exported with
`--site`, like everything else that is that site's own.

## Links are items

A menu link is an item of the type `menu_link` (kind `menu_link`), in the menu its
`item.menu_name` says. Its title is the text, and its status says whether it is
enabled. The upgrade made one of every row of the table `menu_link`, which is gone
([UPGRADING.md](../../UPGRADING.md)).

| Field | Meaning |
|---|---|
| `link` | where it leads: `{"target_item": id}` for a page of the site, `{"uri": address}` for anything else |
| `parent` | the link it is under, one of the same menu |
| `weight` | its place among its neighbours |
| `expanded`, `description` | for the menus that will draw them; no screen shows them and nothing sets them yet |

Three more keys are the store's own. No form shows them, and a write of the item
through anything but the menu's own writers keeps what is stored
(`models::menu_link_store`):

- `_path`: how a link to a page was written, `/about` or `/item/{id}`. The link is
  drawn so for as long as that leads somewhere. After that it is drawn with the
  address its page has now, or as `/item/{id}`.
- `_plugin`: the plugin that owns the link, when it is not the core. The screens do
  not edit such a link.
- `_under`: the link of another menu it was under before links were items. It is
  drawn at the top of its own menu, and is hidden with that one.

**A link written as an address leads where that address leads.** `target_item` is the
page the address leads to on Live (`menu_link_target`: of two pages with one address
the default language's, then the newest). When another page gets the address, the link
leads there; when nobody has it any more, the link keeps the page it led to last.
Triggers on `url_alias` and on the default language write `target_item` so, whatever
wrote the address (a page's save, the address screens, a publish, an import, a
plugin's own SQL): they lock the links' menus, and give each link that leads elsewhere
its page, a revision and its reference, in one statement for all of them. "The page it
led to last" is known only when the address goes, which is why it is stored then and not
worked out when a menu is drawn. Everything that deletes a page asks `menu_link_page`,
the same rule in one function, for the links that go with it.

`target_item` may be behind in one case: a link saved at the moment its address changes
hands, by a writer that did not see it, keeps naming the page that had the address,
until the address or the link is written again. No link is drawn wrong or lost by it. A
menu is drawn by the address, and a delete asks `menu_link_page`, which reads the address.

**Menus are locked before items.** Whatever changes both locks the menus of the links
it may change first, then its items: the save of a link, which takes a share of its
page's row, a new page with an address, the save of a page's address or stage, the
address screens, the imports of addresses, a publish and its undo, the discard of a
staged item, the delete of a category with its tags, the erasure of an account, and a
change of the default language (`menu_link_store::hold_menus_of_links_to`). An erasure
tells the plugins first, then locks the menus, and only then shuts the account to new
items, whose writers may hold a menu. A page saved with the address it has changes no
link and waits for no menu.

A plugin's own SQL on `url_alias` cannot be ordered so: its statement locks the address
first, and the trigger asks for the menus after it. When a save of a link of the same
menu asks for the same page meanwhile, the database ends one of the two, which stores
nothing.

`models::MenuLink` is the link as the menu screens, the item form, the menu tools,
stages and config see it, with the path it is drawn with. Every one of its writes
locks the menu's record first, checks the menu's tree
(`content::menu_tree`), and writes the item with a revision. `ItemService` writes
links under the same lock and the same checks. `menu::navigation` draws the menus
of a page from them, in the same number of statements as from the table, however
many links there are. `menu::item_links` draws one menu for one viewer; no page
uses it yet.

A config export writes each link as `menu_link.<id>.yml`, in the form it had before
links were items, so a set from before the upgrade loads after it. A link that follows
its page says `path: /item/<id of the page>` and `follows_page: true`, so the file leads
to the page whatever address the page has when it is read. An import with that key makes
a link that follows the page, and changes nothing about a link that does so already.
Where the page is not there, and in a release that does not know the key, the link is
written with `/item/<id>`, as one without the key is. An import into a
hosted site refuses the file when another hosted site holds the page and the set does not
carry it. With the page in the set, the site gets a copy and the link follows that. An import keeps
what such a set holds: a link under one of another menu, a menu of more than
10,000 links, one deeper than its `max_depth` and two links of the set that are drawn
with one path are taken with a warning. A path that a link outside the set has is
refused.

A menu is drawn 17 levels deep, and `max_depth` is 16 at the most. Deeper links, which
only a set or a statement past the kernel can store, are kept and not drawn.

## Where a link may lead

One rule, `menu::link_path::validate`, for the screens, the tools and a config
import:

- a path of the site, beginning with one `/`;
- or a whole `http`, `https`, `mailto` or `tel` address. What follows `tel:` is digits
  with `+ ( ) . -` between them, and the parameters a number may have.

Every other scheme is refused, and so are `//host`, a backslash (a browser
reads `/\host` as `//host`), `..` written plainly or encoded, spaces and
control characters. A trigger on `item` refuses any other scheme too,
for a writer that goes around the rule.

A link off the site is never the current page, gets no language prefix and is
not hidden by an access check.

## Where a link leads, to the people who edit it

A link leads to a page or to an address, and its form asks which.

- **A page of this site** is picked by the beginning of its title. The link stores the
  page and no address, so it is drawn with the address the page has now and with
  the next one it gets. A link made in the menu settings of a page's own form is one too.
- **A path or web address** is stored as it was written
  ([above](#links-are-items)). Links from before the choice stay as they are until
  somebody picks a page for them.

Without script the button **Find pages** lists what was found under the box. It stores
nothing. The first 20 pages are offered, of every type, read by the title's index
(`idx_item_listed_title`) and then judged by `access_batch`: only published pages of the
site's Live stage that the editor may view.

**No screen tells a title its reader may not see.** The menu's page, a link's form and
the page that confirms a delete name the page a link leads to only to who may view it
(`menu_edit::pages_shown`). Everybody else reads the address, which every visitor of the
menu can read too. "A page you may not see" is said beside it only of a link that follows
a page. Of a link written as an address it would tell that a page has the address. A
search for a page says the same sentence whatever it found or left out. A page's id is
refused with the same words whether the page is not there or may not be viewed. A link
that follows such a page already keeps it. One that only leads there by an address may
not be made to follow it by an editor who may not view the page.

## How a link is saved

The screens and the tools save a link through `ItemService`, so a plugin that listens to
items hears of it, and a field a site added to the type `menu_link` is on the form
(its fields are edited behind **Fields of menu links**) and in the tools' `fields`. Who
may save is the menus' rule ([below](#who-edits-menus)), whatever permissions on items
somebody has.

A form carries the revision it was opened at. When somebody saved the link meanwhile, the save is
refused and says so. For a tool the `revision` is optional. The menu settings of an item's
form carry the link as it was shown. When nobody touched them, the save leaves the link as
it is now. When somebody did, and the link was saved, moved to another menu or deleted
meanwhile, the item is saved, the menu is not, and the form says so.

An address equal to the one a link is drawn with, was written with or was shown with on
its form is no change, so a link keeps following its page when the page got another address
while the form was open. To have a link that follows its page lead by an address, choose
"A path or web address" on the form and write it. A link written with an address the page
had before shows the one it has now, and keeps the one it was written with until somebody
writes another. A tool says `as_written` to store an address as it stands.

A save asks for a required field of a link only where its writer is shown one: not for a
field that a limit keeps from them, nor for one with the name of a control of the form. The
tools set the latter in `fields`.

The menu settings of an item's form, stages, config and imports write links without the
taps of an item. A field that is required and was added later is asked for
at the next save of a link on its own form, and not on the item's form.

## Under which link a link may hang

A menu is a tree: no link is its own ancestor, however far up. A link's parent
is on Live or on the link's own stage, so a link on Live hangs only under one
on Live. The trigger `item_menu_link_stage` keeps the rule on stages for every
writer, plugins included, when the write commits, and the kernel keeps the tree
free of loops under the lock on the menu; the forms and the menu tools refuse such a
parent at its field and an import names the file. How a publish, an undo and an
item's move to another stage keep them is in
[stage-workflow.md](stage-workflow.md), section 9.

A form offers the links of its menu on Live and, for a link on a stage, on that stage. A
link from before links were items can be under one of another menu, and goes when that one
is hidden. The forms offer "As it is now, under a link that is not in this menu" for it,
without the other link's name, and leave it there until somebody chooses another place.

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

The form changes only a link written with the page itself (as `/item/{id}` or by the
form). It names every other link that leads to the page by its address, with a link to
that link's own form.

On a hosted site the owner sets this for the site's own types. A type the
network shares is the network's to change.

## Entries of plugins

A plugin's navigation entries (`tap_menu`) are not rows: the kernel holds them in memory
and builds them again at every start. An entry with no parent is in the menu `main`, one
under `/user` is in `account`, and one under another entry is in that one's menu. An entry
under anything else, such as a page of the admin area, is in no menu.

The page of each of the two menus lists its entries under **Entries from plugins**, with an
**Override** for each: another title, another weight, another place in the same menu, or
hidden. The tool is `menu_override_set`. Each takes the permission that edits the menu. It
is kept in the menu's record, by the path the plugin registered:

```yaml
settings:
  overrides:
    /blog:
      title: News
      weight: 5
      parent: /about    # the path of another entry of this menu, or "" for the top level
      shown: false
```

- **What is left out is as the plugin says.** An override that says nothing is removed.
  Where there was none, nothing is written. A path that is no entry of the menu and has no
  override is refused, since it was mistyped.
- **It changes the menu and nothing else.** Hiding an entry does not close its page, and who
  may open the page, its breadcrumbs, its tabs and its address stay the plugin's. A hidden
  entry takes the entries of its menu under it along. An entry is drawn only for who may
  open its page, and not under one the person may not see. An entry `/user` of `main` is
  the top of `account` too: hidden in `main`, it leaves the account links as they are.
- **The title is the same in every language**, and it is text: markup in it is shown as it
  was typed.
- **An entry its plugin keeps out of menus stays out.** To show such a page, add a link to it.
- **Moving is within the menu.** An entry of `main` is not put under `/user`, whose entries
  are the account links. An entry is not put under itself or under one of its own, nor
  deeper than the menu's **Most levels**. Both are checked under the lock on the menu, so
  two moves at once make no loop.
- **An override outlives its entry.** When the site cannot change the entry, for example
  because the plugin is off, gone, or given to the site by the operator, the override is
  kept, listed under **Overrides that are not used**, and can be removed there. It counts
  again as soon as the site can change the entry.
- **An entry may be registered twice**, as the page and the post of a form are, with another
  parent each time. Without an override it is drawn under both. What counts on the menu's
  page, and for what may go under what, is the place of its page. Moved, it is at the new
  place only. No entry is drawn under itself, wherever its places are.

An override is exported and imported with its menu. An import refuses a file by name when
an override in it is not of the shape above, an unknown key among them, and writes nothing
of the set. It refuses the same way `settings` that are no map. It keeps an override of an
entry this server does not have, and it keeps parents that lead round among the overrides of
the file, with a warning: moves that were each in order can store such a round while a plugin
was off, and a site's own export is always taken back.
Since a menu's file holds all of the menu, importing one without overrides removes those of
the site, and the import warns with how many it removed.

A parent that leads round to the entry itself, or deeper than 16 levels, can still come from
a statement, from a file, or from a move made while a plugin was off. It loses no entry: the
last such parent by path is passed over until the rest is a tree, and what else that override
says counts. Until it is taken away, which parent is passed over can change with the next move.

Each site says this for itself. On a hosted site the entries of `main` are not drawn at all
([Who draws a menu](#who-draws-a-menu)), so there only `account` has entries. The screens of
a hosted site do not name the entries of a plugin the operator gave it. An entry of another
plugin under one of those is listed with "Another entry" as its place, and `menu_get` leaves
its `parent` out.

The overrides are read in the statement that reads the links of a page, and cached with
them, so they cost a page no statement. Entries of one weight are drawn in the order the
plugins registered them: by the weight of the plugin's taps, then by its name, then as the
plugin lists them.

## Languages

A link is translated as every item is: its words in a language are an item of kind
`translation` on the link. Two addresses lead there, for who may change the links: the tab
**Translate** on the form of a link, and **Translate** beside each row of a menu, the links
of plugins among them.

**What a link shows on a page**, the first there is of:

1. the published words of the link in the language of the page. In the default language
   too: a link that was written in another one can have words in it, as the older links can
   after the default changes;
2. in every language but the default, the title the page of the link has in it, when the
   text of the link is the page's own title, and the viewer may see the page;
3. the text of the link as it was written.

A draft is not drawn, nor are words that were taken off the site. Without the content
translation plugin every link shows its original text.

**Everything else is the original's in every language:** where the link leads, its parent,
its weight, its menu, and whether it is shown. Links with the same weight stay in the
order of their original titles. The translation form names these, and refuses a value sent
for one. The tools leave it out. A link whose page is translated leads to the page in the
reader's language, and one whose page is not keeps the address of the original, whatever
the link itself says.

**A menu gives nobody the title of a page they may not see.** The statement that reads the
translated titles of the pages also reads what decides who may see each: its kind, status,
stage and author, and the types of the groups it is in. The item access rule is asked with
that in memory for each viewer (`content::link_pages`), so a page view costs no statement
more. What the rule would need a statement for is answered with the text of the link:

- a page in a group that is not open to every visitor and every member, for everybody but
  administrators. Which groups somebody is a member of is not at hand;
- a page in more than four groups, for people who are signed in;
- on a site with a plugin that decides who may see an item (the blog plugin is one), a page
  that is not published, and any page for people who see it by another permission than
  `access content`;
- a page that is not on Live.

To show a translated title for such a link, translate the link itself.

The published words come in the statement that reads the links, so a page runs as many
statements as before, with ten links or ten thousand. A site with one language, or without
the plugin, does not ask for them.

Switching the plugin on or off for a site clears the cached menus on every server.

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

## The standard menus

`services::standard_menus` holds them: each menu, the tile that draws it, where
that tile goes and how it shows the menu (**Show as** on the tile form, `display`
in its config).

| Menu | Tile | Region | Show as | What it draws |
|---|---|---|---|---|
| `main` | `main_menu` | Navigation | Navigation bar (`main_nav`) | a row; links under a link open under it by pointer or keyboard, and Escape closes them. On a narrow screen it folds behind the page's one Menu button |
| `footer` | `footer_menu` | Footer | Row of links (`footer_nav`) | a row, underlined |
| `social` | `social_menu` | Footer | Social icons (`social_nav`) | the mark of each site the kernel knows, by the link's domain, and the link's words for any other; every link has `rel="me"` |
| `legal` | `legal_menu` | Footer bottom | Small print (`legal_nav`) | a row in smaller type |
| `utility` | `utility_menu` | Top bar | Top bar links (`utility_nav`) | a row |
| `account` | `account_menu` | Top bar | Account links (`account_nav`) | the kernel's own links (Admin, Profile, Log in), the plugins' entries under `/user`, the site's links, then Logout, a button that posts its form |

A menu with no link draws nothing, but for `account`, which always has the
kernel's. Every bar is a `nav` named by its tile's label, with no visible title;
targets are at least 24 px high, the current page is marked by weight and a line
as well as `aria-current`, and colours are those of the region it stands in. Any menu can be shown in any of these ways, from any tile. The
templates are `templates/elements/tile--<display>.html` and the styles
`static/css/menus.css`, linked only on a page with one.

The account menu was called `user`. The upgrade renames it where a site has no
`account` menu, and an import of a set with no menu records maps the old name.
A site that already had a menu named `account` keeps it where it was: its setting
`account_menu_apart` keeps those links out of the account links, until a tile
puts them there. Where a site has a `user` menu too, its links come first.

The social marks are from Simple Icons 13.21.0, whose licence is CC0 1.0
(`services::social_icons` holds the paths and the domains).

## Who draws a menu

The page template drew `main`, `footer` and the account links before there were
tiles for them. `services::standard_menus::settle` decides for each page, from
the settings and tiles the page has loaded anyway:

| Site | `main`, `footer`, `account` | `social`, `legal`, `utility` |
|---|---|---|
| a new hosted site | tiles | tiles |
| a hosted site from before | `main` is a tile when the site was seeded one; the rest stay in the template until a theme is chosen or a tile that shows the menu its standard way is added | tiles, placed by the upgrade |
| a single site, or a network's own site, from before | the template, until the same | tiles, placed by the upgrade |
| any site whose theme draws its own menus | the template, always; the tiles stand aside (a hosted site's seeded main menu stays a tile) | tiles |

A tile the owner made takes a menu over only on a page that shows it: where its
visibility rules or its region hide it, the template draws the menu.

So each menu is drawn once. A theme draws its own menus when a page template of
its own (`page.html` or `page--*.html`, but not the admin ones) neither reads
`account_in_tiles` nor extends another page template
(`ThemeEngine::theme_draws_its_own_menus`): a template from before the tiles
says nothing about them, and goes on as it was.

The placements are defined once, in the kernel, and every theme gets them: the
stock theme declares them as its tiles, and a theme inherits its base's standard
ones, unlike its other tiles, unless it declares a tile of the same name itself.
Choosing a theme places those the site has never had
([themes.md](themes.md), `theme::default_tiles`); a tile the owner moved, changed
or removed is never put back, and none is placed for a menu a tile of the site
already shows, nor for `social`, `legal` or `utility` where the site has links in
that menu and no tile was ever given for it: publishing them is the owner's choice. Saving the settings of the theme a site already uses does not
move its header into tiles.

A single site with no link in `main` keeps the plugins' entries, as the site
[renamed, moved or hid them](#entries-of-plugins): a `main_nav` tile shows those until the
site has a link of its own. From then on visitors see the links only, and the menu's page says so.

**The guard.** `theme::menus_tests` fails when a theme under `themes/` does not
place each of the six once, in a region its page draws, or draws one itself. The
Theme accessibility job checks the drawn page (`specs/menus.spec.mjs`), and its
demo sites have links in all six, so axe, reflow and the budgets read them too.
