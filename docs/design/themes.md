# Themes: Seven Base Themes, Settings Instead of Templates

**Status:** Design. Part (a), the stock CSS split, part (b), the settings
schema, per site theme choice and `base` inheritance, and part (c), the per
site stylesheet, are built (see "Part (a): what this run built", "Part (b):
what this run built" and "Part (c): what this run built" at the end). Parts
(d) to (l) build against this document in order, one pull request each; part
(o) is four pull requests, (o1) to (o4), in order ("Part (o) plan").

**Read against:** `origin/main` at `b5356190` (2026-12-02), every fact below
rechecked on that commit.

**Related:** [hosted-tenancy.md](hosted-tenancy.md) (sites by host name, per
site settings), [bottega-needs.md](bottega-needs.md) row 1.3 (BL-131, "own
theme"), [Design-Render-Theme.md](Design-Render-Theme.md) (the template engine).

## Goal

Trovato ships seven original base themes. A site owner picks one and customises
it entirely through validated settings: colours, fonts, sizes, layout, light
and dark. Each theme is readable by blind, low vision and colour blind
readers, comfortable from a 320 pixel phone to a wide desktop, and safe to
offer to strangers on a hosted network. An owner's look is one theme the
site owns (part (o)): the controls edit it, a role with the permission also
writes CSS, and templates need a separate permission nobody holds by default.

Three real blogs are the reference readers for every decision here:

- a **sailing and travel log**: trip entries, places, conditions, wide photos;
- a **family journal** about restoring a stone ruin in Tuscany into a home:
  long personal stories, many photos, two authors, family comments;
- a **Linux kernel news site**: dense technical articles, quoted mailing list
  text, code and patches, long comment threads.

## The parts

| Part | Builds | Depends on |
|---|---|---|
| (a) | This document; the stock CSS split; inline styles out of the public user templates and `comments.html` | `main` |
| (b) | Settings schema, `theme.toml` options, per site theme choice (`themes_offered`, `theme_network_default`, `themes_extra`), validation on write and read, `base` inheritance | (a), BG4c |
| (c) | Compilation: per site hashed stylesheet, memory cache, typed value functions, theme static versioning, the injection property test | (b) |
| (d) | Colour: palettes, accent adjustment, colour vision and APCA tests, light and dark plumbing, the reader control | (c) |
| (e) | Fonts bundle, `scripts/check-font-licences.sh` and its fixtures, licence tables | (c) |
| (f) | The `Theme accessibility` CI job, demo content seed, performance budget, Foglio as the reference theme | (d), (e) |
| (g) | Cronaca | (f) |
| (h) | Pietra and Bolina | (f) |
| (i) | Rivista and Pellicola | (f) |
| (j) | Uploaded images: logo, dark logo, header image, favicon, with ownership checks | (c), and media items (BG15ca) |
| (k) | Theme gallery and customise screen controls | (d), (e), (j) |
| (l) | Owner only preview route, preview stylesheet, the one frame header override | (k) |
| (m) | Manuale, in three runs: BG46a (this design and palette aware code highlighting), BG46b (the theme, its docs navigation and in page contents), BG46c (the demo site and the palettes' final numbers); lands before (k) | (f), (g) |
| (o) | The site theme: one theme every site owns, stored as revisions, edited by the controls and, by permission, by the owner's CSS and templates, with history, undo, export and import; see "The site theme (part (o))", whose plan (o1) to (o4) is BG90b to BG90e | (b), (c), (j), (k), (l); BG27ka for the editors |
| (n) | Site fonts: `font.toml` and file checks (n1a), licence record checks (n1b), `FONTS_DIR` and the loaded table (n1c), `fonts_extra` and its write checks (n2a), choosing and compiling a site face (n2b), serving and removal fallback (n3), operator CLI (n4a, n4b), the Type group listing (n5, waits on BG27kb); see "Site fonts (installed by the operator)" | (e), (k) |

## Facts on `main`, rechecked

Each fact the task statement gave was checked on `b5356190`. Changes since the
statement was written (2026-11-23) are marked **changed**.

1. **Theme registry** (`crates/kernel/src/theme/registry.rs`, B108). A theme
   is a directory under a `THEMES_DIR` search path entry (default `./themes`)
   with `theme.toml` (`name`, `description`, optional `screenshot`; no version
   field), `templates/` laid over the stock theme's, and `static/` served at
   `/static/themes/<machine name>/`. The choice lives in `site_config` keys
   `theme_default` and `theme_admin`, changed without a restart through the
   `Themes` cache generation. Unchanged.
2. **Active theme is still one value per process.** `engine.rs` keeps
   `active: RwLock<ActiveThemes>`; `registry.rs` `load_active` reads both keys
   through `SiteConfig::get`, which is the default tenant. BG4c did not touch
   the theme engine. Part (b) makes the choice per site (see "Theme choice").
3. **BG4c is on `main`** as PRs 410 (`6b5d77e6`) and 413 (`25709d90`), titled
   "[BG4ce] Hosted tenancy part 1". It added `tenant_domain`, host
   resolution, the `(tenant_id, key)` primary key on `site_config`,
   `SiteConfig::set_for_tenant` and `get_resolved_for_tenant`, and
   `trovato site create`. **Changed from the statement:** the per site
   *write allowlist* for site roles is designed in
   [hosted-tenancy.md](hosted-tenancy.md) ("Site roles may write only an
   explicit allowlist of per-site keys") but is not yet code, because site
   roles themselves (BG4i) are not merged. Part (b) adds the theme keys to that
   allowlist as a constant the BG4i role checks read, and until BG4i lands
   only a network administrator can write any site's keys, which is stricter.
4. `SiteConfig::get_for_tenant` still **falls back to the default tenant's
   value** when a site has no row. Theme settings must not use it (see
   "No default tenant fallback").
5. **Stock CSS.** `templates/base.html` links `static/css/base.css` (4,747
   bytes, with `?v={{ asset_version() }}`) and `static/css/theme.css` (58,679
   bytes raw, unversioned). `base.css` sets `a { text-decoration: none }` and
   fixed light colours; no `prefers-color-scheme` rule exists in either.
   `theme.css` line 7 `@import`s Google Fonts (Inter, JetBrains Mono).
   `comments.html`, `gather/pager.html`, `gather/query--list.html` and
   `gather/row.html` say their styles live in `theme.css`.
6. **Changed: admin pages no longer load `base.css` or `theme.css`.** Since
   B199, `templates/page--admin.html` is a complete document that links only
   `admin.css` (plus the admin theme's own sheets), and
   `admin_shell_test.rs` asserts `base.css` is not linked. The statement's
   premise that admin pages render with the stock theme and load `theme.css`
   no longer holds, which makes the split safer: nothing in it can reach an
   admin page. The screenshots still include two admin pages to prove it.
7. **CSP** (`middleware/security_headers.rs`): unchanged. `frame-ancestors
   'none'`, `X-Frame-Options: DENY` on every response through `apply()`, no
   per route override; `fonts.googleapis.com`, `fonts.gstatic.com`,
   `cdn.jsdelivr.net` and `style-src 'unsafe-inline'` allowed. `apply()`
   already honours one route-set header value (`Referrer-Policy: no-referrer`,
   and only because it is the strictest). The frame override deliberately does
   not follow that pattern: a route-set framing header is always overwritten,
   and the override travels as a response extension (see "The one frame
   override").
8. **Inline styles.** **Changed:** `comments.html` no longer has an inline
   `display: none`; its one inline style is the indent
   (`margin-left: {{ comment.depth * 2 }}rem`). Script-toggled `display: none`
   is in `login.html` (passkey block and message), `passkeys.html` (message,
   unsupported notice), `recover.html` (message, three steps), `sessions.html`
   and `tokens.html` (message). `tokens.html` already used `hidden` for the
   new token box. Inline colour values: `#555`, `#666`, `#777`, `#888`,
   `#060`, `#a00`, `#a60`, `#fee`/`#c00`, `#efe`/`#0a0`, `#ffd`/`#cc0`.
   `#777` on white is 4.48:1 and `#888` is 3.54:1; on the stock page
   (`#f8fafc`) they are about 4.3:1 and 3.4:1, and `#a60` (the warning text
   on the passkeys and tokens pages) about 4.36:1, all under 4.5:1.
   `account-recover.js` also wrote an inline `style.cssText` on the buttons it
   creates. `mail_unsubscribe.html`, `password_reset_request.html`,
   `password_reset_set.html` and `view.html` already had none.
9. **Asset versioning** (BG30q; until then `asset_version()` was the kernel's
   version number, so two builds of one release linked different stylesheets
   by one address). Every stylesheet and script address a kernel page writes
   carries a version, `?v=…`:
   - **What it is.** For the install's own files, `asset_version()`: the
     first 16 hex characters of a hash over the path and content of every file
     in `STATIC_DIR`, an overlay's file counted in place of the one it
     replaces, the search index (`pagefind/`, and one being built beside it)
     left out because it changes while the server runs. For a theme's or a plugin's file, the first 16 hex
     characters of that file's own hash (`theme_asset()` for a theme's).
   - **When it changes.** The install's when any of those files changes,
     whether or not the kernel's version number did; a theme's or plugin's
     when that file does. Both are computed once, when the server starts
     (`theme/asset_version.rs`), so a file edited in place gets its new
     address on the next restart. Servers running the same image write the
     same versions.
   - **What an address without one costs.** `routes/static_files.rs` lets a
     browser keep a stylesheet or script for a day (`public, max-age=86400`)
     only when the address carries the version the server holds now. With no
     version, or another server's (a rolling deploy), it is sent
     `no-cache`: the browser asks about it on every page, and gets a 304
     while the file is unchanged and a 200 with the new one once it is not.
     A theme's file takes only its own hash, not
     `asset_version()`, which does not change when the theme does: link it
     with `theme_asset()`.
   - **Modules.** An `import` inside a module has no version, so it is
     checked each time. A module that a page links and another module imports
     has two addresses, so the browser holds it twice and runs it twice:
     `accordion.js`, which `tabs.js` imports, marks what it has enhanced, and
     `tabs.js` names its own panels, so no two share an id. During a rolling
     deploy an `import` can reach a server of the other build, and a module
     that asks for a file or a name the other lacks does not run: what one
     module imports from another must be in the release before too.
   - **What it does not cover.** A server that writes a new address may sit
     beside one still running the older files, which answers it with the older
     bytes; since BG30q it does so with `no-cache`, so the next page load
     asks again, but a server from before BG30q lets the browser keep them a
     day. An address with no version that a browser stored from such a server
     is not asked about until that day is over. A page already in a CDN links
     the files of the build that rendered it until the CDN drops it; the
     kernel's own page cache keeps each build's pages apart
     (`docs/deployment/cdn.md`).
   - Images and fonts keep their day with or without a version.

   `build_asset_manifest` and `register_asset_url_function` in
   `routes/static_files.rs` still have no callers outside tests.
10. `file/service.rs` refuses SVG (`ALLOWED_MIME_TYPES` has no
    `image/svg+xml`, tested). Licence `MIT OR Apache-2.0` (`Cargo.toml`).
    `ci.yml` uses a `paths` filter (`'**'`, `'!**/*.md'` plus two Markdown
    files tests read) on push and pull request: same effect as before, a
    Markdown-only change runs no CI.
11. **Changed:** `bottega-needs.md` row 1.3 exists, with status "missing"
    and pointing at the per process `ThemeEngine::active`. This run updates it
    to point at this design.
12. Stock templates lost `striptags` (B398, guarded by
    `no_stock_template_uses_striptags`); admin listings changed (B246). Neither
    affects this design.

## Survey

Four systems, read for what an owner can change, how it stays safe, how it
does dark mode, and what users complain about. Nothing below is copied; each
paragraph ends with what Trovato takes as a lesson and what it refuses.

**WordPress block themes.** A theme ships `theme.json`: design tokens
(palette, gradients, font families and sizes, spacing scale, layout widths)
and per block style defaults, plus *style variations*, alternative
`theme.json` files that swap the whole token set. The Site Editor lets an
owner change any token, edit templates and template parts, and add custom CSS.
Safety comes from capabilities (`edit_theme_options`, `unfiltered_html`), not
from the data: an administrator can put arbitrary CSS and markup in the site.
Dark mode is not a platform concept; a theme either ships a dark variation (a
whole second look the owner picks) or nothing, so readers cannot follow their
device. Complaints: the editor is powerful and confusing, sites drift into
fragile one-offs, a theme update and the owner's template edits collide,
`theme.json` grew a large, version-dependent schema, and the output carries a
lot of inline CSS. *Lesson:* tokens as data, and named variations as a cheap
way to look different. *Refused:* template editing and custom CSS as an
unchecked editor open to every owner, and a schema that tries to describe
every block. Part (o) builds the bounded form: owner CSS and template
overrides behind their own permissions, validated on save, with history.

**Ghost (Casper, Source and custom settings).** A Handlebars theme declares
up to about twenty `custom` settings in `package.json` (select, boolean,
colour, image, text), grouped as site wide or homepage or post, and the admin
renders controls for them; the brand accent colour is a platform setting every
theme reads. Casper and Source are the defaults; Source offers a handful of
header and post feed layouts through those settings. Owners can upload a theme
zip and add code injection, so on Ghost(Pro) safety depends on trust in the
account, not on validation. Dark mode: Casper has a light, dark or follow the
system setting, chosen by the owner, with no reader toggle. Complaints: one
accent colour with no contrast check gives unreadable buttons, the setting
types are thin (free text strings end up in markup), and switching theme loses
the settings. *Lesson:* a short list of typed settings per theme, grouped for
the owner, and a platform level accent. *Refused:* unvalidated theme
uploads and code injection (part (o)'s archive import runs every check a save
runs, and has no script or third party host to inject), settings that vanish
on a switch, and any free text setting reaching markup or CSS.

**Hugo themes.** A theme is templates plus assets in a repository; a site
overrides any template by placing a file of the same name, and
`params` in the site configuration feed the theme whatever it reads (colours,
menus, social links). Themes compose: a site can stack several, each falling
back to the next, which is close to the `base` chain designed below. Safety is
moot because the owner builds the site; templates run at build time. Dark mode
is per theme, often `prefers-color-scheme` plus a toggle script, frequently
with a flash of the wrong scheme before the script runs. Complaints: every
theme invents its own `params`, so switching theme means rewriting the
configuration; copied templates stop receiving fixes; many themes pull fonts
and scripts from third party hosts. *Lesson:* a lookup chain for templates and
assets is simple and strong. *Refused:* per theme settings vocabularies,
template copies as the customisation path, third party hosts.

**Bear Blog and write.as.** Minimal hosts. Bear Blog gives a plain, fast,
text first page, a short list of preset styles, and custom CSS on the free
plan; write.as offers a few fonts (serif, sans, mono), a light or dark
choice and custom CSS on paid plans, and nothing else. Both stay safe by
having almost no surface (no scripts from the owner, sanitised Markdown),
and their custom CSS is the exception they accept. Dark mode: follow the
device by default in both, with little else. Complaints: everything looks the
same unless the owner writes CSS, and custom CSS is then the only way to
differ, which most owners cannot do and which breaks on platform updates.
*Lesson:* speed and plain text are a feature; following the device for dark
mode is the right default. *Refused:* custom CSS as the only route to a
distinct look.

**What follows from the survey.** The gap every system leaves is a set of
typed, validated settings rich enough that sites look different without CSS
or templates, with contrast enforced rather than warned about, and dark mode
that follows the reader. Accessibility is a design input, not an audit:
visible focus, a skip link, landmarks, navigation that works by keyboard and
screen reader, and forced colours support. That is the design below.

## Regions

*Added by BG101.* A region is a place on the page a tile can be put. Before
this change the kernel kept the list in three places that disagreed (the tile
form offered five, `routes/helpers.rs` drew four, `page.html` knew four), so a
tile placed in Content top or Content bottom was saved and never shown. The
theme now declares its regions, and everything that needs the list asks the
active theme.

### Survey

Read from each system's documentation; region names are the ones the
documentation or the default theme uses.

| System | What it offers | Taken |
|---|---|---|
| Olivero (a front end default theme) | `social`, `header`, `primary_menu`, `secondary_menu`, `hero`, `highlighted`, `breadcrumb`, `content_above`, `content`, `sidebar`, `content_below`, `footer_top`, `footer_bottom` | `hero`, `breadcrumb`, `content_top` and `content_bottom` (above and below), `footer_top`, `footer_bottom`, a sidebar |
| Claro (an admin theme) | `header`, `pre_content`, `breadcrumb`, `highlighted`, `help`, `content`, `page_top`, `page_bottom`, `sidebar_first` | `breadcrumb`; `pre_content` is `content_top`; `highlighted` and `help` are the page's status messages, which Trovato draws from `messages`, not from a region |
| WordPress block themes | Template parts `header` and `footer`; a theme may add its own parts; classic themes register widget areas (a `sidebar`, `footer-1` to `footer-4`) | `header`, `footer`, a sidebar, footer rows |
| Ghost | No regions; fixed header and footer navigation, an announcement bar, a secondary navigation | `top_bar` (the announcement bar) |
| Squarespace 7.1 | Announcement bar, header, footer, a sidebar for posts, a footer with several blocks | `top_bar`, `header`, `footer`, a sidebar |

Every system has a header, a footer and one sidebar; the ones with a front
page feature have a `hero`; other systems let a theme add more.
No region most of them ship was left out: `social` is a menu tile in `header`
or `footer`, and `highlighted` is the status messages.

### The standard set

Every built in theme supports all thirteen (twelve, and `sticky_bar` since
B547). The names that exist today keep them, so no placement moves.

| Machine name | Label | Landmark | Where |
|---|---|---|---|
| `top_bar` | Top bar | none | a thin strip above the header (notices, utility links) |
| `header` | Header | banner (the page's `header`) | beside the site name and logo |
| `navigation` | Navigation | `nav`, labelled | under the header |
| `hero` | Hero | `section`, labelled | full width under the navigation, for a front page feature |
| `breadcrumb` | Breadcrumb | `nav`, labelled `Breadcrumb`, `aria-current` on the last crumb | top of the main column, with the page's trail |
| `content_top` | Content top | none | above the page content |
| `content_bottom` | Content bottom | none | below the page content |
| `sidebar` | Sidebar | `aside`, labelled (`complementary`) | the first sidebar |
| `sidebar_second` | Second sidebar | `aside`, labelled | the second sidebar |
| `footer_top` | Footer top | contentinfo (the page's `footer`) | above the footer's main row |
| `footer` | Footer | contentinfo | the footer's main row |
| `footer_bottom` | Footer bottom | contentinfo | small print, legal |
| `sticky_bar` | Sticky bar | none | inside the sticky bar, between Menu and Back to top, when the theme setting `sticky_bar` is on (B547) |

There is one `header` element (the banner) and one `footer` (contentinfo) in
`base.html`; the footer rows are plain boxes inside that one footer, never
three landmarks. With neither sidebar the main column fills the width; with
one or two they sit beside it, and below 768 px they stack after the content.
A region with no visible tile emits no markup at all.

### How a theme declares regions

`theme.toml` takes `[[regions]]` tables, each with `name`, `label` and an
optional `landmark` (`region` by default; `complementary`, `navigation`,
`banner`, `contentinfo` or `none`). A theme inherits its base's regions
(the stock theme's thirteen, for a theme whose base is stock) and adds its own;
a region named like an inherited one replaces its label and landmark in
place. A name must be lowercase letters, digits and underscores.

The page draws a region declared beyond the standard set after Content
bottom (the `extra_regions` block), unless the theme's own layout empties
that block and places it with
`{% set region_name = "promo" %}{% include "elements/region.html" %}`.

### What the kernel does

- The page context carries `regions` (machine name to the tiles' HTML, left
  out when empty) and `region_list` (the declared regions in order).
  `header_tiles`, `navigation_tiles`, `sidebar_tiles` and `footer_tiles` are
  still filled for one release and go in the next (UPGRADING.md).
- One statement, `Tile::list_active_under`, loads every placement drawn under the
  page's theme with its tile; the page groups them by region and judges each
  one's conditions.
- The tile form's region select lists the active theme's regions with their
  labels. A tile in a region the theme does not declare is kept, listed on the
  tiles page as "Not shown by this theme", and drawn again when a theme that
  declares the region is enabled. Switching themes never rewrites a placement.
- Hosted: tiles stay per site (`tile_placement.tenant_id`), and the region list is the
  site's own theme's.
- The stylesheet gives every region a style in light and dark; a test fails a
  theme in the repository that lacks a standard region.

## Design principles

1. **Smallest design that gives variety.** Seven themes times three palettes
   times an accent, two fonts, size, line length, density and up to three
   structural options each give thousands of combinations without one line
   of owner CSS.
2. **Data, never code, from the controls.** Every setting is an enum, a bounded
   number, a six digit hex colour, an uploaded file id, or bounded alt text.
   Nothing an owner types into a control reaches CSS; alt text reaches HTML
   only through Tera autoescape. Owner written CSS and templates (part (o)) are
   a separate, permissioned path: checked on save, appended after the token
   sheet and never inside it, and sandboxed as "The site theme" says.
3. **One markup, many looks.** Themes are CSS over shared kernel markup.
   A theme overrides a template only where the markup itself must differ
   (for example Pellicola's grid tile), and structural options are CSS on the
   same markup, never a template per value.
4. **Accessibility is enforced by tests, not reviewed by eye.** Contrast,
   colour vision, reflow, focus, forced colours, reduced motion and layout
   shift are measured in CI on every theme and palette in both schemes.
5. **Nothing new leaves the origin.** No third party font, script or image
   host. The seven themes do not use any CSP allowance the stock theme still
   relies on.

## Decisions

### Stock CSS split (built in part (a))

- `static/css/base.css` becomes **the one kernel component sheet**, linked
  by every theme through `base.html`. It now holds the shared component and
  layout rules: comments, pager, gather chrome and gather lists, the empty
  state, form inputs, the login card, account pages, and the classes that
  replace every inline `style=` in the public user templates and
  `comments.html`. It is driven only by custom properties declared in its own
  `:root`, whose defaults are today's values, so the stock theme renders the
  same. No second component sheet is created.
- The bare `a { text-decoration: none }` leaves `base.css` (with its
  `a:hover` underline, which only made sense against it). `theme.css`
  already repeats both rules, so the stock look keeps links without
  underlines while a new theme inherits underlined links in running text.
  Buttons, pager links and comment action links keep no underline through
  their own classes, which they already had. Header navigation is stock look
  (`theme.css`); each theme styles its own, except the menu button's closed
  state (`.site-nav.site-nav--closed { display: none }`), which `site-nav.js`
  relies on and so lives in `base.css`. The page layout of `page.html` (the
  main column and the sidebar, with their narrow screen rules), the body
  field label rule and the search box layout are kernel layout and
  behaviour, not look, so they moved to `base.css` too.
- `theme.css` keeps only the stock look and its font `@import`, and is linked
  only when the rendering theme is the stock theme:
  `{% set rendering_theme = theme_name() %}` then
  `{% if rendering_theme == "stock" %}` in `base.html`, where `theme_name()` is a
  Tera function each theme's template set answers with its own machine name.
  A theme that replaces `base.html` (like the `lakeside` test fixture) links
  what it wants, as before.
- Script toggled inline `display: none` becomes the `hidden` attribute, and
  the scripts set `.hidden` instead of `style.display`.
  `Trovato.showMessage` already clears `hidden` on its container.
- The comment indent becomes classes: `.comment--depth-1` to
  `.comment--depth-6` indent by 2rem per level with
  `margin-inline-start` (so right to left indents from the right), and depth
  beyond 6 adds `comment--deep`, which stays at the depth 6 indent. Part (f) replaces this with the nested
  lists, comment headings and "In reply to <name>" text described in
  "Structure for assistive technology", in the kernel `comments.html` for
  every theme; the classes remain the visual layer.
- Tests (part (a)): a template guard fails if any public user template or
  `comments.html` carries a `style=` attribute or a `<style>` block; a script
  guard fails if an account or comment script writes an inline style; a
  render test proves the depth class for depths 0 to 6 and the cap beyond;
  a render test proves `theme.css` is linked for the stock theme only.

**What part (a) does not do:** no colour changes. The stock colours that
fail on the stock page keep their values here: text `#777` (4.28:1), `#888`
(3.39:1), `#a60` (4.35:1), `--gray-400` meta and placeholder text (2.45:1 on
`#f8fafc`), `.message--status` (`#10b981` on `#f0fdf4`, 2.42:1; `theme.css`
overrides only `.message--success`), links `#6366f1` (4.27:1 on the page,
3.27:1 against body text with no underline), white on `#6366f1` buttons
(4.47:1) and `--gray-200` input borders (1.18:1, against 3:1 for 1.4.11).
Each keeps its value as a token default, because this part promises no
visible change; part (d) sets the stock palette's `--text-faint`,
`--text-fainter`, `--ink-warn`, `--gray-400`, `--success`, `--primary` and
the input border tokens to passing values, and underlines stock links in
running text, and the screenshots of that part show it.
No dark mode, no new fonts, no `theme.css` versioning (part (c)).

**Also changed, deliberately:** a reply deeper than 6 now stays at the depth
6 indent (a class per depth cannot follow an unbounded inline margin; the
old 14rem and more left a phone no room for the text), and the indent, the
account tables' alignment and the Cancel link's gap use logical properties,
so right to left pages mirror them. Left to right pages at depth 6 or less
render identically at every width. The account pages' widths and margins
moved from `px` to the equal `rem` (400px is 25rem), so they are identical at
the default text size and now follow a reader's larger browser text size,
as every size in this design does ("Type and sizes"). The phone cap on the
indent (depth 3 below 30rem, against the sideways scroll a depth 5 or 6
reply causes at 320 CSS pixels) is part (f)'s, with the "In reply to"
text that has to come with it.

### Settings schema (part (b))

**One kernel schema.** The kernel defines every option, its type and bounds,
once, in `crates/kernel/src/theme/settings.rs`. A theme declares in
`theme.toml` which options it supports and its defaults; it cannot invent an
option. The token options apply to every theme; the structural options apply
only where a theme lists them.

| Option | Kind | Values | Compiles to |
|---|---|---|---|
| `scheme` | token | `device` (default), `light`, `dark` | `data-scheme-default` on `<html>` and the stylesheet's scheme blocks |
| `palette` | token | one of the theme's palette ids | the palette's light and dark token sets |
| `accent` | token | `#rrggbb`, or empty for the palette's own | adjusted `--accent` and `--on-accent` per mode |
| `custom_palette` | token | `{ "page", "text", "accent" }`, each `#rrggbb` for light mode, or empty for the chosen palette; refused by a theme without palettes (see "An owner's own palette") | the derived light and dark token sets in place of the palette's |
| `font_heading`, `font_body` | token | ids from the theme's `[options] fonts` list (always including `atkinson-hyperlegible-next`, `system-sans`, `system-serif`); a pair whose files exceed the theme's budget is refused on write | `--font-heading`, `--font-body` |
| `text_size` | token | 1.00, 1.05, 1.10, 1.15, 1.20, 1.25 | `--text-scale` (multiplies the reader's default) |
| `line_length` | token | `narrow` 45ch, `medium` 62ch (default), `wide` 75ch | `--measure` |
| `density` | token | `airy`, `regular`, `compact` | spacing scale; body line height never under 1.5 |
| `system_code_font` | kernel | `true`, `false` (default) | no web face for code; the customise screen stores it with a heading and body pair of two web families, and no control shows it |
| `sidebar` | structural | at most three of `none`, `left`, `right` (`right` is the inline end and `left` the inline start, so they swap sides on right to left pages; the screen labels them "After the text" and "Before the text" there) | a class on `<body>` |
| `header_style` | structural | at most three per theme, from the theme's list | a class on `<body>` |
| `post_list` | structural | at most three per theme | a class on the list wrapper; the kernel picks the item shape (`full` renders the body, every other value the same shared teaser; the teaser carries the list image only in `log`, `cards`, `sections` and `grid`, never in `dense` or `titles`, and only in a theme that lists `featured_images` with it set to `on`, so Cronaca's `cards` have no image) and the grouping (`sections` by the four categories with the most recent posts, `titles` by year with an `h2` per year, otherwise none); never a template per value |
| `featured_images` | structural | at most `on`, `off`; a theme may list only `on` (Pellicola does); Bolina, Pietra and Rivista list `on`, `off` (default `on`); Manuale lists `on`, `off` (default `off`); Cronaca and Foglio do not list it and show no list images | a class on `<body>`; `off` hides the item's image in lists and signatures, never on the post page |

**The four images.** `logo`, `logo_dark`, `header_image` and `favicon` each
hold the id of a media item of the site, or are absent, and
`header_image_decorative` is a yes or no. A theme cannot set one in its
`[defaults]`. There is no key for alternative text: it is the media item's
own field. See "Uploaded images (part (j))" for what an id must be.

**Content fields themes read.** By machine name, when the item's type has
them: `field_image` (the featured image; otherwise, in teaser shapes and
signatures only, the first image in the body; in `full` and on the post page
an item without `field_image` shows no separate lead photo, so no image
appears twice), `field_place` (short text), `field_conditions` (short text, at most 60
characters), `field_position` (latitude and longitude, validated). A missing
field leaves its cell out; no theme requires one. The demo seed creates them.

**An item with no image:** the image slot is left out, never an empty box.
The log row and cards drop the thumbnail, Bolina's strip and Rivista's lead
and section items run the text full width, and Pellicola's grid shows a 3:2
tile on `--surface` with the title in body text at its centre (text on a
palette surface, not a photo).

**Image boxes (every theme):** the header image shows at
`aspect-ratio: 3 / 1` (2 / 1 below 40rem), `object-fit: cover`, at most 40vh
tall, with `width` and `height` attributes. The logo shows at most 3rem tall
(2.25rem below 40rem) and 16rem wide, keeping its own ratio. The
header image renders only in a `photo` header style; the customise screen
shows the header image control only in themes that list `photo` (Bolina,
Pietra), and `photo` with no image uploaded renders as the theme's first
header style. List and signature images: Bolina's log thumbnail 1:1 at
4.5rem; cards, Rivista section items, Rivista's lead and Bolina's strip
photo 3:2; Pietra's lead photo keeps its own ratio, at most 70vh tall; all
crop with `object-fit: cover` except Pietra's. `cards` (every theme that
offers it): the shared teaser on a `--surface` card, image above title, then
summary and byline, in `repeat(auto-fill, minmax(min(100%, 18rem), 1fr))`
with 1.5rem gaps.

Enum values are closed Rust enums parsed with `serde` (`deny_unknown_fields`
on writes; reads are lenient, see below); numbers are fixed steps, not free floats. Structural
classes are built from the enum's own `&'static str`, never from the stored
string. The one free text kind is alt text.

`theme.toml` gains (all optional, so today's themes still load):

```toml
name = "Bolina"
description = "A logbook for sailing, travel and outdoor blogs."
for = "Sailing, travel and outdoor logs"        # the gallery's one line
base = "stock"                                  # see Inheritance
extra_only = false                              # true: offered only through a site's themes_extra
font_budget_kb = 120                            # at most 250, with a reason when over 120
font_budget_reason = ""
# titles_per_page = 30                         # a `titles` front page lists this many, 1 to 50; 10 when left out
demo_site = "sailing"                           # the demo site the signature is drawn for; see below

[options]
sidebar = ["none", "right"]
fonts = ["atkinson-hyperlegible-next", "literata", "source-serif-4", "system-sans", "system-serif"]
header_style = ["plain", "photo"]
post_list = ["log", "cards", "full"]
featured_images = ["on", "off"]

[defaults]
palette = "bonaccia"
font_heading = "atkinson-hyperlegible-next"
font_body = "literata"
post_list = "log"
featured_images = "on"
header_style = "plain"
sidebar = "none"
line_length = "medium"

[[palettes]]
id = "bonaccia"
name = "Bonaccia"          # shown with a plain description to the owner
# light and dark token sets: see "Colour and contrast"
```

A manifest that names an option value outside the kernel enum, more than
three structural values, or a default outside its own list is refused with a
warning at discovery, the same way a manifest that does not parse is today.

`demo_site` names the site of `trovato generate --demo themes` (`sailing`,
`family`, `kernel`, `photos`, `magazine` or `venue`) whose front page the
theme's signature is drawn for, which its gallery screenshots and the
`Theme accessibility` job use. A child takes its base's unless it names its
own. The kernel ignores the key, as it ignores every top level key it does
not read; `generate::demo`'s unit test refuses a theme under `themes/` that
names no site the generator writes, directly or through its base, and
`tests/theme-a11y/scripts/manifest.test.mjs` checks that the job's own reader
(`specs/manifest.mjs`) resolves one for each. The job runs its parts for
every directory under `themes/` with a `theme.toml`, so a new theme needs no
edit to a shared test or workflow file (BG106g). The farm stay's own checks
(`venue.spec.mjs`) read Locanda's markup, so they run for Locanda or a child
of it drawn for `venue`.

**Storage.** Per site, in `site_config` under BG4c's `(tenant_id, key)`:

| Key | Scope | Who writes | Value |
|---|---|---|---|
| `theme_default` | per site | site owner (allowlist) | a machine name |
| `theme_settings.<machine name>` | per site | site owner (allowlist) | `{ "v": 1, "values": {…} }` |
| `theme_css.<machine name>` | per site | the kernel only, on save or recompile; outside the site role allowlist | `{ "sha256": "…", "compiler": <n>, "settings_rev": <r> }` |
| `themes_extra` | per site | network administrator only, outside the site role allowlist | list of machine names |
| `themes_offered` | network only | network administrator | list of machine names |
| `theme_network_default` | network only | network administrator | a machine name |
| `theme_admin` | network only | network administrator | unchanged |

One settings key per theme, so switching theme and back keeps what the owner
chose for each. `theme_admin` stays network only: the admin is the network's.

**Validation on write and on read.** Writes go through one function,
`ThemeSettings::validate(theme: &ThemeInfo, raw: &Value) -> Result<Self>`,
which parses into the typed struct, checks every value against the kernel
bounds and the theme's declared options, checks the two web font family cap
and the font budget, and returns the value to store: the owner's accent as
chosen, never the adjusted one, which is derived where it is needed (see
"Part (d), first half"; upload checks are part (j)'s). A `theme_settings.<machine name>` write is refused unless that theme
is offered to the site (`themes_offered` or its `themes_extra`) and installed,
the same check as `theme_default`. Reads parse the stored JSON field by field
(`deny_unknown_fields` applies to writes only; on read an unknown key is
ignored and logged once); a value that no longer validates (a kernel release narrowed a
bound, a theme dropped a palette or an option) is replaced
**per field** by the theme's default and logged once at `warn`, so one bad
field never unstyles a site.

**No default tenant fallback.** Part (b) adds
`SiteConfig::get_own_for_tenant(pool, key, tenant_id)`, which reads only that
tenant's row and never falls back, and returns the stored value exactly as
stored, never resolving `env:` or `literal:` references, for the default
tenant too (so `env:DATABASE_URL` typed as alt text stays that text). A single
per site key is read through it (`choice::write`'s offered check reads a
site's `themes_extra` so); the theme map is built from one query over every
theme row (`choice::read_rows`), which takes the network only keys from the
default tenant's rows only and each site's keys from that site's rows only,
with the same no fallback rule.
A missing per site key means the theme's default (settings) or
`theme_network_default` (choice), never the main site's own value.

**Theme choice.** The per process `ActiveThemes` becomes a per tenant map
built from `site_config` at start, the same pattern `tenant_domain` uses: no
query per request. There is no per site generation:
[hosted-tenancy.md](hosted-tenancy.md) ("Cache invalidation per site") keeps
`CacheKind::bump` a whole kind generation and rejects per tenant ones. Any
theme key write, a site's or the network's, bumps the one existing
`CacheKind::Themes` generation, and every server rebuilds its whole map from
`site_config` in one query that loads only the theme keys (the three network
keys from the default tenant's rows; `theme_default`, `themes_extra` and
`theme_settings.*` from every tenant's). Theme writes are rare owner and
operator actions, so a full rebuild is acceptable. **Cost:** a site that has
chosen a theme and saved its settings has two rows, plus one per further
theme whose settings it kept, and one more if it has `themes_extra`; at
10,000 sites that is about 20,000 to 30,000 rows of a few hundred bytes each
(roughly 5 to 10 MB read) per rebuild on each server, once per theme write
on the network, not per request. The query has no index on `key` alone, so
it scans `site_config` (every key of every site); at 10,000 sites with ten
keys each, 100,000 rows scanned. If theme writes ever became frequent, the
answer is an index on `key` or a narrower rebuild, not per site
generations. The site the request's content is scoped to
(`tenant_scope`, `host` mode only; the default tenant otherwise) selects the
entry inside the existing `scope_request` task local, so `ThemeEngine::tera()` picks the site's theme. A render outside that
scope (a spawned task such as the password reset and welcome mails, which
lose the task local) names its site explicitly; with no site in scope the
engine renders `stock` with stock defaults, no per site sheet and no upload,
never the default tenant's entry. A part (b) test renders with no scope while
the default tenant has another theme and its own settings, and asserts
neither appears.
The resolved theme for a site is:

1. the site's own `theme_default`, if it is in `themes_offered` (a missing
   key means every theme `discover()` finds except those whose `theme.toml`
   sets `extra_only = true`, so a single site install and a self hosted
   install see no change) or in that site's `themes_extra`, and
   is installed and loaded (not refused);
2. otherwise `theme_network_default`, checked again on every map rebuild:
   it must be installed, loaded, not `extra_only`, and in `themes_offered`
   when that key exists (missing means `stock`), so an operator who
   withdraws or uninstalls it moves every site that relied on it to `stock`
   at once;
3. otherwise `stock`.

The same check runs on write: a value outside offered plus extra, or not
installed, is refused with a message naming the offered themes. A
`themes_offered` write that names an `extra_only` theme is refused too, and so is a
`theme_network_default` write naming one: such
a theme reaches a site only through that site's `themes_extra`. The default
tenant is a site like any other here; on a single site install its own
`theme_default` is the value it already stores, so nothing changes.

**Not built:** per user theme choice, per page or per section themes,
scheduled theme changes, settings import and export (BL candidates later).

### Uploaded images (part (j))

- Logo (with an optional dark mode logo), header image and favicon are the
  only settings that name an upload. The setting stores the id of a **media
  item** of the site (an item of kind `media` whose type's source is
  `image`), whose file and alternative text are the image's.
- An upload on the appearance page goes through the tenant scoped
  `FileService` with the existing MIME allowlist unchanged: SVG stays
  refused; the favicon is PNG only, square, 32 to 512 pixels. Caps: logo and
  dark logo at most 512 KB and 2000 by 1000 pixels; header image at most 4 MB
  and 4000 by 2000 pixels; favicon at most 256 KB. Pixel caps are read from
  the image's header, before anything decodes the whole of it.
- The file then becomes an unpublished media item of the default image type
  (`image`), owned by the acting user, through the same adoption every media
  item's file goes through, which also makes it `Permanent`, in the same
  transaction as the settings write.
- On write and on read the media item must be live and belong to the same
  site, hold its own permanent file, and meet its slot's type, size and pixel
  caps and its rule for alternative text (so an id reused from another slot
  cannot skip them). A write that fails is refused; a stored id that stops
  passing reads as no image, never as an error page. On write the media item
  must also be the acting user's own, be the one already stored there, or the
  writer be a network administrator, so an owner cannot publish another
  person's unpublished upload by its id.
- A replaced or removed media item is deleted, with its file, when it is
  unpublished and no item, and no other theme's saved settings on the site,
  uses it. A revision of the site theme kept as history is not counted: see
  "Part (j): what this run built".
- **Serving.** `ItemService::servable_files` keeps its rule unchanged for
  every other file (today a managed file with no item reference is served
  only to its signed in owner or an administrator), and still decides which files a person
  may attach to an item or sees in one. The one addition is where a file's bytes
  are asked for (`ItemService::file_access`): anyone may fetch a file that is,
  at that moment, the validated value of an upload setting
  of the site that owns it (`file_managed.tenant_id`), saved for that site's current theme (`theme_settings.<resolved theme>`, not a theme saved for later), and the request's tenant is that site. `Permanent` status
  alone never makes a file public. When a setting or the site's theme
  changes, the grant ends with it. A granted file is sent with
  `Cache-Control: private, max-age=300`, not the `public` week other files
  get, so no shared cache keeps a replaced logo or serves one site's logo
  under another site's host. Theme images are linked only by their original
  file URL, and the image style route applies the same private rule to a
  granted file. Test (j): an unreferenced
  `Permanent` file stays 404 to anonymous; the current logo is 200 on its own
  site's host and 404 on another site's host.
- There is no gate on which sites may upload. The one this section once had,
  for file rows that did not record their site, went with the work that made
  every upload carry its own (`FileService::upload` stores
  `tenant_scope::write_tenant()`).
- Uploaded images are served from the site's own origin. When file storage
  is S3 with a `base_url` on another host, the theme images are still linked
  through the origin's file route, and no CSP source is added for them.
- When no dark logo is given, dark mode shows the site name as text instead
  of the logo image (a light logo on a dark page is the common failure).
- Logo alt text is required. The header image takes alt text or the
  "decorative" checkbox, which renders `alt=""`; the screen asks for one or
  the other and refuses to save with neither. Alt text is bounded plain text,
  rendered only through autoescape, never placed in CSS, an attribute other
  than `alt`, or a URL.
- No theme, header style or post list style places text on an uploaded image
  or photograph (header images, featured images, lead photos, grid tiles).
  Text sits below or beside it, or on a solid palette surface that meets
  4.5:1 and is never translucent over the photo. The `Theme accessibility` job
  checks that no text box's rectangle intersects an `<img>` rectangle on the
  demo pages.

### Compilation (part (c))

- On save, `ThemeSettings` compiles to a small CSS file of custom properties
  plus the scheme blocks (see "Light and dark"): typically 4 to 6 KB raw,
  under 2 KB gzip. The component properties `base.css` reads are declared
  once on `:root` as `var()` or `color-mix()` aliases of the palette tokens;
  only the palette tokens and the per mode derived values (adjusted accent,
  `--on-accent`, `.button--danger` text) repeat in each scheme block. Every
  value goes through a typed function (`Palette::tokens(mode) -> &[(Token,
  Oklch)]`, `Accent::css(mode)`, `FontId::stack()`, `TextSize::css()`,
  `Measure::css()`), whose outputs are built from enums and numbers with
  `format!` on numeric types only. No stored string is ever concatenated into
  CSS. The only strings that reach the sheet are `&'static str` from the
  kernel.
- The URL is `/_theme/{sha256}.css`, on the site's own host, where the hash is
  the SHA-256 (hex, 64 characters) of the compiled bytes, computed at save and
  stored beside the settings in its own per site key, `theme_css.<machine
  name>` = `{ "sha256": "…", "compiler": <n>, "settings_rev": <r> }`, where `compiler` is a kernel
  constant bumped whenever compilation output changes. So no request hashes
  anything, and the settings value itself holds only what the owner chose.
  The per tenant theme map (see "Theme choice") carries the stored hash, so
  rendering a page reads no row. `_theme` joins the reserved path list
  (`services/reserved_path.rs`).
- Serving: a memory cache keyed by `(tenant_id, sha256)`, bounded (LRU, 4,096
  entries: about 1.6 MB at the 400 bytes of a part (c) sheet, 16 to 24 MB
  once later parts bring a sheet to 4 to 6 KB).
  - Request hash equals the site's current stored hash: serve from cache, or
    on a miss recompile from the stored settings. If the recompiled bytes
    hash the same, insert and serve with
    `Cache-Control: public, max-age=31536000, immutable`. If they hash
    differently (a kernel release changed compilation), serve this request
    with `Cache-Control: private, max-age=300`, never `immutable`, and insert under the new hash;
    store the new hash with a compare and swap on both the compiler and the
    settings it compiled: every save bumps `settings_rev` and writes its own
    hash, compiler and revision in the same transaction as the settings, and
    a recompile updates only `WHERE settings_rev = $compiled_rev AND compiler
    <= $n`. So a recompile never overwrites the hash of a save that landed
    after it read the settings, a binary can repair a row its own compiler
    version wrote, and during a zero downtime hand-over an old binary never
    rewrites a newer compiler's hash, so the two never go back and forth. The next page render links the new hash.
  - Any other hash: serve the site's current sheet with
    `Cache-Control: private, max-age=300` (never `public`, so no shared cache
    stores other bytes under a hashed URL, which matters under
    `TENANT_RESOLUTION_METHOD=header`), and do not insert it under the
    requested hash. The route matches only `^[0-9a-f]{64}\.css$` and answers
    404 to anything else, and it never touches the session, so no
    `Set-Cookie` lands on a `public, immutable` response. Should a later layer add
    `Set-Cookie` anyway (session tracking after a fresh sign in), the route
    sends `private` instead; the part (c) test uses a session that has just
    signed in. A cached page that links an old
    hash therefore never renders unstyled, and one site never receives
    another's sheet because the site comes from the host, not the URL.
- Saving settings bumps a per site entry only; it never invalidates another
  site's cache entries.
- `base.html` links, after `base.css`, the sheet of each theme along the
  `base` chain from the farthest base to the rendering theme (a theme's sheet
  is its own `static/css/<machine name>.css`, linked through `theme_asset()`
  only when that file exists; `stock` adds nothing here, since `theme.css` is
  linked only when the stock theme itself renders), then the per site sheet.
  The page carries no new inline style and no inline script.
- **Theme static files** get a version in their URL: `theme_asset(path=…)`, a
  Tera function that returns `/static/themes/<machine>/<path>?v=<hash>` using
  a content hash computed at startup per theme file (themes are read once at
  start). This reuses `build_asset_manifest`'s hashing rather than its
  renamed-file scheme, so no hashed name ever 404s. `theme.css` and the stock
  kernel sheets take `asset_version()` as `base.css` already does.
- **Injection property test (part (c)):** a property test feeds arbitrary
  JSON (strings with `}`, `;`, `</style>`, `url(`, `@import`, `\`, NUL,
  newlines, Unicode escapes) as every setting, and asserts that either
  validation refuses it or the compiled CSS contains only characters from
  `[a-z0-9#%.,()\-:;{}\s]` plus the kernel's own static strings, parses as
  CSS with exactly the expected rule count, and is byte for byte the
  compilation of the typed settings the validator returned (so the output is
  a function of the typed values only). A free string from the input never
  appears in the output; a valid choice such as `dark` may, because it is the
  kernel's own spelling, not the input's.

### Colour and contrast (part (d))

Stock uses palette tokens for its chrome. The header tints the header surface and the footer reverses page and text.

- Each palette is designed in **OKLCH** for light and dark and defines these
  tokens per mode: `--page`, `--surface` (cards), `--surface-quote`,
  `--surface-code`, `--surface-header`, `--text`, `--text-muted`,
  `--text-faint`, `--border`, `--accent`
  (before adjustment, the palette's own suggestion), and the state colours
  `--ok`, `--warn`, `--error`, `--diff-add`, `--diff-del`. A theme's default
  palette is the first it lists.
- **Component properties.** The compiled sheet also sets every colour
  property `base.css` reads, by the role it plays there, never by the stock
  name. A palette token whose name `base.css` already reads (`--surface`,
  `--text-muted`, `--text-faint`) is set to its concrete OKLCH value for
  the mode, never aliased to itself (`--surface: var(--surface)` would be a
  cycle and void every value that reads it); the compiler emits only
  aliases between different names, and a unit test refuses an identity
  alias. Text: `--gray-900`, `--gray-800`, `--gray-700` = `--text`;
  `--gray-500`, `--gray-600`, `--text-note` = `--text-muted`;
  `--gray-400`, `--text-fainter` = `--text-faint`;
  `--danger`, `--ink-error` = `--error`; `--success`, `--ink-ok` = `--ok`;
  `--warning`, `--ink-warn` = `--warn`. Fills: `--gray-50` = `--page`;
  `--gray-100` = `--surface`; `--primary`, `--primary-dark` =
  adjusted `--accent`; `--on-primary` = `--on-accent`;
  `--gradient-primary` = `linear-gradient(var(--primary), var(--primary))`;
  `--primary-50`, `--primary-light` = `--surface` with the accent mixed in;
  where `base.css` draws accent text on `--primary-50` (pager hover) the pair
  test holds it to 4.5:1, and part (d) replaces the input focus box-shadow
  (`--primary-light`) with the adjusted accent at 3:1 against `--page` and
  `--surface`, so an input's focus indicator meets the 2px, 3:1 rule. The login card header and the skip link are fills, not
  text: part (d) points them at `--gradient-hero`, which is solid
  `--surface-header`, with `--on-hero` and `--on-hero-muted` = `--text` and
  `--text-muted` (the header shares the page's polarity), never `--gray-900`, which is a text colour and turns light in dark mode.
  Part (d) replaces `--gray-200` and `--gray-300` in `base.css` where they
  draw a text input, select or textarea border (new `--control-border`, 3:1
  against `--page`, `--surface` and the input's fill) and where they fill a
  control that carries text: `.button--secondary` and its hover, and
  `.btn--secondary:hover` (new `--button-secondary`, with the text drawn on
  it at 4.5:1); `--rule`, `--rule-strong` and the remaining `--gray-200`
  rules = `--border`, none of which has text on it. `--notice-*-border` and `--message-*-border` are `--ok`,
  `--warn` or `--error` (3:1 against `--surface`). `--notice-*-bg` and
  `--message-*-bg` are `--ok`, `--warn` or
  `--error` mixed into `--surface`, with their text at 4.5:1 on them;
  `.button--danger` text is whichever of `--text` and `--page` reaches 4.5:1
  on `--error`. Shape and motion properties (`--radius*`, `--shadow*`,
  `--transition*`) keep `base.css`'s defaults unless the theme's own sheet
  sets them. A test (part (d)) asserts that every custom property `base.css`
  reads with `var(--x)`, other than `--radius*`, `--shadow*` and
  `--transition*`, is set by every palette in both modes, and computes every
  foreground and background pair `base.css` draws from those values against
  the palette thresholds (4.5:1 text, 3:1 control borders), so a kernel
  component never keeps the stock colours, or flips polarity, under another
  theme.
- **One polarity per mode.** In light mode no surface, the header
  (`--surface-header`) included, has relative luminance below 0.5; in dark
  mode none above 0.05. That is what lets one adjusted accent reach 4.5:1
  against every surface at once, and the accent tests check the header like
  every other surface. So no theme offers a dark masthead on a light page or
  the reverse: a header that should stand out is tinted within its mode's
  bounds and marked off with a rule.
- **Accent.** The owner picks one accent: from three suggested swatches (the chosen
  palette's own accent and the accents of the theme's other two palettes,
  each in the chosen palette's mode) or a colour input, always shown with its hex value and a plain
  colour name (nearest of about 30 names, "deep teal", "brick red"). From
  it (stored as chosen; see "Part (d), first half") the kernel derives a
  light and a dark variant by moving OKLCH lightness
  only (hue and chroma kept, chroma reduced only if the colour falls out of
  sRGB gamut), separately per mode, until:
  - links reach 4.5:1 against every surface of that mode;
  - UI parts (focus ring, borders of controls, the accent bar on a comment)
    reach 3:1 against every surface;
  - text on an accent fill (buttons) uses a derived `--on-accent` (the palette
    text or page colour, whichever passes) at 4.5:1 against that fill;
  - the colour vision pairs involving the accent pass (below).
  If no lightness satisfies all of them, the palette's own accent is used and
  the screen says why. The screen shows both colours and one plain sentence:
  "Your green was darkened slightly so links stay readable on the page."
- **Body text** targets 7:1 against `--page` and `--surface`; muted text
  4.5:1; faint text (meta, captions) 4.5:1 too, never lower.
- **Colour is never the only signal.** Links in running text are underlined
  (`text-decoration-thickness: from-font`, offset 0.15em); states carry text
  or an icon; the diff and quote styling in Cronaca carry visible markers.
- **Colour vision test (part (d)).** For every palette, both modes, and a
  fixed set of 24 accent inputs across the hue wheel, simulate protanopia,
  deuteranopia and tritanopia with the Machado, Oliveira and Fernandes (2009)
  matrices at severity 1.0, applied in linear RGB, and achromatopsia as
  luminance only. In each simulation: link on every surface 4.5:1, UI parts
  3:1, body text 7:1, `--ok` against `--error` and `--diff-add` against
  `--diff-del` each distinguishable by an OKLab distance of at least 0.08,
  with body text 7:1 on both diff tints (they also always carry text or a
  marker). Machado's tritan matrix is the weakest of the three; the test
  also runs tritanopia with Brettel, Viénot and Mollon (1997) and both must
  pass. The test is pure
  Rust, a unit test of the palette module, with the matrices as constants and
  a source citation.
- **Code token colours.** Highlighted code carries classes, never colours
  (`tok-` plus each atom of the syntect scope, so `keyword.control.rust`
  is `tok-keyword tok-control tok-rust`); `base.css` maps scopes to seven
  roles in one place, scoped under `pre` so a stray `tok-` class elsewhere
  takes no colour, and defines the roles from a few palette values, so the
  compiled sheet stays inside its 8 KB:
  - `--code-string`, `--code-constant`, `--code-function` and `--code-type`
    are `oklch(var(--code-l) var(--code-c) <hue>)` at hues 145, 300, 230
    and 75. Each palette sets `--code-l` per mode: the lightness nearest
    `--surface-code`'s, towards the text, at which all four reach 4.5:1
    against every surface (`--page`, `--surface`, `--surface-quote`,
    `--surface-code`, `--surface-header`), since a theme may put code on
    any of them, with `--code-c` the chroma they share there (0.12, or less
    where one hue would leave the gamut). One lightness for the four, so
    the role that needs the most sets it and the others read a little above
    4.5:1.
  - `--code-keyword` is `--accent` under a palette, the adjusted accent,
    which already reaches 4.5:1 on every surface.
  - `--code-comment` is `--text` mixed with `--page` in OKLab (the line
    `--text-muted` sits on), with the least share of `--text` that reaches
    4.5:1 against every surface in both modes, declared once.
  - `--code-punctuation` is `--text` (`--gray-900`).
  Stock uses these same values in both modes. Without a site sheet,
  administration pages use the component sheet defaults. A test
  holds every role of every palette, in both modes and with every
  accent of the colour vision test, to 4.5:1 on every surface, and asserts
  the sheet itself sets the values a palette must set. Tokens differ by hue
  and are never the only signal: the code text itself is unchanged. There
  is no margin over 4.5:1 beyond the 0.0001 grid the search rounds to.
- **APCA.** Body text in both modes also reports APCA Lc; the dark mode floor
  below is enforced; elsewhere Lc is reported in the test output, not
  enforced.

### An owner's own palette

Any theme with palettes takes an owner's own colours in place of them: three
light mode colours, `page`, `text` and `accent`, each `#rrggbb`, stored as
`custom_palette` (empty is off). The `palette` setting stays as it was, so
turning them off returns to it, and `accent` still adjusts on top of the
derived accent exactly as on a theme palette (the customise screen stores
`accent` as `""` while own colours are on; see part two below). What is
stored is the input; the palette is derived wherever it is needed
(`theme/derive.rs`, pure functions), like the adjusted accent.

Stock accepts the same three colours as Foglio. A theme based directly on
stock that declares no palettes refuses them, as it refuses `palette`: its
own CSS draws fixed colours that no palette's tokens are checked against.
A theme's `[defaults]` cannot set `custom_palette`. A theme offers palettes
by name, and own colours are the owner's.

**Derivation.** In OKLCH, from the light page `P`, text `T` and accent `A`:

| Token | Light | Dark |
|---|---|---|
| `page` | `P` | `P`'s hue, chroma at most 0.04, L 0.20 |
| `text` | `T` | `T`'s hue, chroma at most 0.04, L 0.93 |
| `surface`, `surface-header` | page L -0.02 | page L +0.03 |
| `surface-quote`, `surface-code` | page L -0.035 | page L +0.05 |
| `text-muted` | 80% text, 20% page (OKLab) | the same |
| `text-faint` | 74% text | the same |
| `border` | 42% text | the same |
| `accent` | `A`, adjusted as an owner's accent is ("Accent") | the same, from `A` |
| `ok` | L 0.28, C 0.08, H 145 | L 0.80, C 0.12, H 145 |
| `warn` | L 0.45, C 0.10, H 75 | L 0.66, C 0.12, H 75 |
| `error` | L 0.47, C 0.16, H 25 | L 0.68, C 0.16, H 25 |
| `diff-add` | page L -0.01, C 0.04, H 145 | page L +0.03, C 0.04, H 145 |
| `diff-del` | page L -0.095, C 0.06, H 25 | page L +0.15, C 0.06, H 25 |

Every token is brought into the sRGB gamut by reducing chroma only. The
steps are constants in one table, chosen so that each palette of every
theme in the repository, given its own light page, text and accent,
derives a palette that passes with nothing moved.

**Checks.** The derived palette meets every rule a theme palette meets at
discovery (`Palette::check`: polarity, 7:1 body text, 4.5:1 muted, faint
and state text, the dark mode bounds and APCA, the colour vision
simulations and distances, the accent rules). Nothing is loosened for an
owner.

**Adjust and refuse.** When the colours as given break a rule, the kernel
moves lightness only, hue and chroma kept: the text darker, the page
lighter, or both, whichever passes with the least total move. Each move
is found by halving to within 1/4096 of the room the colour has (the page
up to white, the text down to black); for both, the shared move is found
first and then each colour gives back what it can and still pass. The
accent is adjusted as an owner's accent is. One sentence per colour
moved, with "slightly" under a move of 0.1:

- "Your page colour was lightened slightly so text stays readable."
- "Your text colour was darkened slightly so it stays readable on the page."
- "Your accent colour was darkened slightly so links stay readable." (or
  lightened)

A write is refused, with the reason, when no lightness passes, and when the
page is not lighter than the text ("Your page colour must be lighter than
your text colour: these are the light mode colours, and the dark ones are
made from them."), which is a dark palette given where a light one belongs.
A stored value that no longer derives after a rule change is not refused on
read: the theme's chosen palette is used, logged once, never unreadable
colours. Only the derived numbers reach the sheet, through `Oklch::css()`.

### Light and dark (part (d))

- Default is **follow the reader's device**; the owner may fix light or dark
  instead (`scheme`).
- **Reader control:** a labelled three way choice, "Light", "Dark",
  "Device", as a `<fieldset>` of radio buttons with a legend ("Colour
  scheme"), in the footer, shown even when the owner fixed a scheme (a reader
  with photophobia or low vision still needs it). The choice is kept in
  `localStorage` under `trovato-scheme`, never a cookie, so anonymous pages
  stay cacheable.
- **Before first paint:** `/static/js/scheme.js?v=…`, a static file loaded
  in `<head>` without `defer` (about 600 bytes), reads the stored choice and
  sets `data-scheme="light|dark|device"` on `<html>` (absent only when
  nothing is stored), and ignores any stored value other than those three. No
  inline script. Once the DOM is ready it also checks the radio button that
  matches the stored choice, or with nothing stored "Device" when the owner's
  scheme is `device` and otherwise the owner's fixed mode, so the control
  shows what the reader sees. The control ships with the `hidden` attribute and the same
  script removes it, so with scripts off the page follows the owner's setting
  or the device and shows no dead control.
- **CSS:** the compiled sheet declares light tokens on `:root`, dark tokens
  in `@media (prefers-color-scheme: dark) { :root:not([data-scheme=light]) {…} }`
  and again on `:root[data-scheme=dark]`. An owner fixed scheme emits the
  fixed mode on `:root`, the other mode on `:root[data-scheme=<other>]` only,
  and both again inside `@media (prefers-color-scheme: …) {
  :root[data-scheme=device] {…} }`, so a reader who picks "Device" always
  follows their device, whatever the owner fixed. A test (part (d)) renders
  each owner setting against each reader choice, no stored choice
  included, and device mode (3 × 4 × 2) and checks the resolved page colour
  and the root's computed `color-scheme`. Each scheme block sets
  `color-scheme` to its own mode, and `:root[data-scheme=light]` and
  `:root[data-scheme=dark]` always set `color-scheme: light` and
  `color-scheme: dark` even when that mode's tokens sit on `:root` (`:root`
  with no fixed scheme sets `light dark`, which only the device then
  resolves), so form controls and scrollbars follow the scheme shown.
- **Dark palettes:** never pure black backgrounds or pure white body text:
  background OKLCH L at least 0.18; body text L at most 0.95; body text
  contrast between 7:1 and 15:1; APCA |Lc| at least 75 for body text (90
  preferred, reported). Shadows become borders in dark mode.
- **Images:** photographs are never dimmed, filtered or inverted. Only images
  the author marks as diagrams (a class from the block editor, part (d) adds
  it) get a light surface behind them in dark mode.

### Type and sizes

- All sizes in `rem` or `em`; never `px` on `html`. The root stays at the
  reader's browser default (100%); the owner's `text_size` multiplies body
  text through `--text-scale`, never shrinking it.
- Fluid type uses `clamp(min, calc(rem + vw), max)`: the preferred value
  always includes a `rem` term so zoom and the reader's default still work,
  and max is at most 2.5 times min (WCAG 1.4.4 at 200% zoom).
- Density sets body line height and a spacing multiplier on the block gaps:
  `airy` 1.7 and 1.25, `regular` 1.6 and 1, `compact` 1.55 and 0.75.
  Headings 1.15 to 1.3.
- Measure (`--measure`) 45, 62 or 75 `ch` by `line_length`.
- Breakpoints: "on phones" means below 40rem and "on desktop" 40rem and
  wider, unless a section names another width (Cronaca's two columns and
  Rivista's three item rows from 60rem, two items a row from 40rem).

### Fonts (part (e))

- **Self hosted only**, never a third party font service, so the themes need
  none of the CSP font allowances. Files are bundled once in `static/fonts/`
  (`static/fonts/<family>/…woff2` plus `LICENSE` or `OFL.txt` and a
  `SOURCE.md` naming the upstream release and its checksum), never copied
  into a theme.
- Prebuilt WOFF2 taken as shipped upstream, variable fonts preferred unless
  the upstream static weights (at most two per face) fit the budget and the
  variable files do not (part (e) measures each and records it), no
  local subsetting (no font tooling in the repository). Files must cover at
  least Latin Extended A (Italian, Polish); other scripts fall back to the
  system stack. No upstream face covers the whole block: each face's gaps
  are recorded and tested, and the languages they touch are listed in
  "Part (e), first half".
- Licences allowed: SIL OFL 1.1, Apache 2.0, MIT, CC0. Each licence's full
  text ships beside the files; Reserved Font Names are recorded in
  `static/fonts/LICENCES.md` (for example "Source" for Source Serif 4).
- **Initial set** (each to be confirmed against its upstream licence by the
  script): Atkinson Hyperlegible Next (designed for legibility, offered by
  every theme), Literata, Source Serif 4, Fraunces, Newsreader, Public Sans,
  JetBrains Mono. Plus two system stacks, always available:
  `system-sans` and `system-serif`, and `ui-monospace` for code.
- **At most two web font families per page**, monospace counted. A theme
  that wants a web monospace declares it in `theme.toml` as
  `font_code = "jetbrains-mono"` (a bundled id; absent means the
  `ui-monospace, SFMono-Regular, Menlo, Consolas, monospace` stack). It is
  not an owner setting: compilation sets `--font-code` to that family only
  when the distinct web families among `font_heading`, `font_body` and
  `font_code` number at most two, and to the `ui-monospace` stack otherwise.
  Write validation refuses a heading and body pair that, with the code font,
  is more than two web families, or that is over the font budget. With the
  setting `system_code_font` the code font loads no file and counts in
  neither (see "Picking and customising" for the screen, which stores it).
- **No layout shift from fonts, ever.** Every web face uses
  `font-display: optional`, and each has a metric matched fallback
  `@font-face` (`src: local("Arial")` or `local("Georgia")` or the platform
  monospace, with `size-adjust`, `ascent-override`, `descent-override`,
  `line-gap-override` computed from the font's own `hhea`/`OS/2` metrics and
  recorded in `static/fonts/metrics.toml`; part (e) computes them with a
  small Rust test helper using `ttf-parser`, never by eye).
- Accepted consequence of `optional`: a first time visitor on a slow link may
  see the metric matched fallback for the whole first page, and the theme's
  faces from the second page on. That is the price of no layout shift.
- Preload the site's chosen body face (the `font_body` the site has saved,
  roman only) when it is a web font, and nothing when it is a system stack
  (`<link rel="preload" as="font"
  type="font/woff2" crossorigin>`), one file only.
- **Budget:** at most 120 KB of web fonts per theme by default, counting the
  roman and italic of the body face (no synthesised oblique for body text)
  and the roman of the heading face. Pietra (Fraunces plus Source Serif 4
  roman and italic, unsubset) and Bolina (Literata roman and italic) are the
  likeliest to need a declared budget; part (e) measures every theme. A theme that
  cannot fit declares `font_budget_kb` (at most 250) with a one line reason,
  and its gallery card states its font weight in plain words ("Loads 180 KB
  of fonts").
- **Licence check script:** `scripts/check-font-licences.sh` (shell, no
  Python) walks `static/fonts/*/`, requires a licence file whose text matches
  one of the four allowed licences (by a fixed fingerprint of the licence
  body), a `SOURCE.md`, and an entry in `LICENCES.md`; fixtures under
  `scripts/fixtures/fonts/` prove it fails on a missing licence, an unknown
  licence and a missing entry.

### Site fonts (installed by the operator)

A site sometimes needs a face the bundled set lacks: a company's brand font,
bought under a licence that names the company's domains. This section is how
that font reaches a site. It adds no owner upload (see the last paragraph) and
loosens no font rule above. The step by step process for a person doing it is
`docs/operators/site-fonts.md`.

**Facts the design starts from, rechecked on `main`.** The bundled fonts are a
compile time table: `FontId` in `theme/settings.rs` is a closed enum and
`theme/webfont.rs` holds each face's rules, hash and metrics as `&'static str`,
held to `static/fonts/metrics.toml` by tests. `THEMES_DIR` is a search path
(`config.rs`, `themes_dirs`), which is how the hosted install ships a theme
offered through `themes_extra`; the hosted compose file ships site plugins the
same way, a read only host directory mounted at `/plugins-extra` and named after
the image's own directory in `PLUGINS_DIR`. `themes_extra` is a per site key
written by a network administrator only (`theme/choice.rs`,
`THEMES_EXTRA_KEY`). A site font therefore needs a table read at start up, not
a new enum arm, and it follows the `themes_extra` pattern for everything else.

**Where a site font lives.**

- A new search path, `FONTS_DIR` (default `./fonts`), read like `THEMES_DIR`.
  It is outside `STATIC_DIR`, so the kernel's static file handler never serves
  it. A hosted install mounts `./fonts-extra:/fonts-extra:ro` beside
  `./plugins-extra` and sets `FONTS_DIR=/fonts-extra`; the AWS install ships
  the same directory to every node with the rest of the install's files, so a
  font is on every node before any site is offered it. A node that lacks a
  directory a site's `fonts_extra` names treats the font as not installed.
- Each font is one directory, `<id>/`, holding its `.woff2` files and a
  `font.toml`. The id is lowercase letters, digits and hyphens, and may not
  equal a bundled id or a system stack name.
- Licence documents are **not** in that directory. They live under
  `FONT_LICENCES_DIR` (default `./font-licences`), a path no handler reads for a
  request, readable by the kernel user only, and never copied into an image, a
  backup shared with site owners or a screenshot artifact. Only the operator CLI
  and the install time check read them.

**`font.toml`.**

```toml
id = "harbourline"                 # the directory name
family = "Harbourline Text"        # the family name the @font-face rules declare
category = "sans"                  # sans, serif or mono: picks the fallback face
# One table per file. A variable file gives a weight range.
[[files]]
file = "harbourline-text-roman.woff2"
style = "normal"
weight = "400 700"
sha256 = "..."                     # the file's SHA-256, checked on every start
[[files]]
file = "harbourline-text-italic.woff2"
style = "italic"
weight = "400 700"
sha256 = "..."

[coverage]
latin_extended_a = "full"          # "full", or "gaps" with the codepoints in `gaps`
gaps = []

[licence]
kind = "commercial"                # "open" or "commercial"
# open: spdx = "OFL-1.1" (or Apache-2.0, MIT, CC0-1.0), and `file` a licence
# text the existing check's fingerprint accepts, kept beside the font files.
# commercial: the record below, whose document sits under FONT_LICENCES_DIR.
licensee = "Example Marine Supplies Ltd"
document = "harbourline-2026-licence.pdf"   # name inside FONT_LICENCES_DIR
starts_on = "2026-12-14"           # when the licence starts
expires_on = "2027-12-31"          # optional; see Expiry
review_by = "2027-06-30"           # optional; the operator's reminder date
document_sha256 = "..."
allowed_domains = ["example-marine.test", "*.example-marine.test"]
page_view_limit = 0                # 0 means the licence sets none; else views a month
checked_on = "2026-12-14"          # the date the operator checked the licence
signed_off_by = "operator name"    # the network operator, named
```

Font weights come from the file (a variable font's `fvar` range, a static
file's `OS/2` weight), never from the operator's say so; `font.toml` must agree
with the file or the check refuses it.

**Open licences.** `kind = "open"` admits the four licences the bundled check
admits (SIL OFL 1.1, Apache 2.0, MIT, CC0), checked the same way: a licence
text beside the files whose body matches the fixed fingerprint in
`scripts/check-font-licences.sh`, a source note holding each file's checksum,
and Reserved Font Names recorded. The kernel's install check reuses that
fingerprint table (part (n1b) moves the table into one shared place), so the
script and the check cannot drift. An open site font can be offered to any
site.

**Commercial licences.** `kind = "commercial"` needs a complete record: the
licensee, the document (stored privately, never served, its checksum recorded),
the domains it allows or its page view limit, the date checked and the operator
who signed off. **Trovato does not judge what a licence means.** It cannot read
a contract. The operator reads it, enters what it says into the record and signs
off; the checks below hold the operator to what they wrote, not to what the
document says. The record is a statement the operator makes, kept so that a
later operator can see who said what and when.

What the code does enforce about a commercial font:

- **Offer check.** A write to `fonts_extra` is refused when the font is
  commercial and today is before the record's `starts_on`, or any host of the site (its default host and each custom domain,
  by the same host list the site is served on; a site whose default host is a
  network domain the licence does not name therefore cannot be offered a
  commercial font until the licence names that host or the site is served only on
  its own named domains) is not matched by
  `allowed_domains`. A `*.` entry matches subdomains only, never the bare
  domain, and a bare entry matches that exact host only. Adding a custom
  domain to a site that already holds a commercial font runs the same check, and
  is refused when the domain falls outside the licence, so a domain change
  cannot silently leave the licence.
- **Serve check.** The font route (below) repeats the start date and host tests on every
  request, so a font is never served on a host the licence does not name even
  if a row was edited by hand.
- **Page view limits.** The kernel does not meter page views for a licence. A
  record with a limit above 0 is listed by `trovato font list` with the limit,
  and the operator checks it against the site's own analytics at each renewal
  date they put in the record (`review_by`, a date the check warns on when it
  passes). The limit is an operator duty with a reminder, not an enforced
  count; the design says so rather than imply otherwise.
- **Start and expiry.** A font is usable from `starts_on` to `expires_on`
  (optional) inclusive. The loaded table marks a font outside that window
  unavailable at start up, and the route and the offer check compare both dates
  on every request and write, so a kernel that runs past the date stops
  serving the font that day without a restart; a site then reads as in removal
  below until the operator records a renewal.

**Offered per site: `fonts_extra`.** A new site key beside `themes_extra`, with
the same rules: a list of font ids, network administrator only and outside the
site role allowlist, so an owner cannot write it; every id must be an installed
site font that passes its checks; a commercial font must satisfy the offer
check; at most 4 ids (the Type group's list stays short, and each is a
potential download). It applies to every theme the site uses, `extra_only`
or not, with no theme change.

**Choosing it: the Type group.** The customise screen's heading and body
controls list the theme's fonts, then the site fonts offered to it, under a visible
label "Fonts for your site", each with its name and its weight in plain
words. The list does not set each name in its own face: four site faces loaded
for specimens would break the two family cap and the budget on the one screen
that teaches them. The screen's live preview is set only in the current
selection, which write validation has already held to the cap and the budget, so
the screen never loads more than the rules allow. `font_heading` and `font_body` validate against the theme's list plus
the site's `fonts_extra`, read on write and on read, so a font removed from the
offer is refused on write and falls back on read (below). The schema keeps one
enum per setting and stays data only: an owner still types no CSS, and a site
font's family name is written into CSS by the compiler from `font.toml`, which
the check restricts to letters, digits, spaces and hyphens (no quote, bracket,
backslash, semicolon or control character), so it reaches the stylesheet as a
quoted string that cannot end itself. A site font never becomes a theme's
`font_code`; a theme's code font stays a bundled id.

**Every existing font rule still binds.**

| Rule | How a site font is held to it |
|---|---|
| Self hosted, no third party host, no new CSP source | Served by the kernel from `FONTS_DIR` on the site's own host; the `font-src 'self'` policy is unchanged |
| WOFF2 only | The install check refuses a file whose first four bytes are not `wOF2` |
| `font-display: optional`, no layout shift | The compiler writes the same two rules per face as for a bundled font |
| Metric matched fallback computed from the file | The install check computes `size-adjust`, `ascent-override`, `descent-override` and `line-gap-override` with the `ttf-parser` code `fonts_tests.rs` uses, against `local("Arial")`, `local("Georgia")` or the platform monospace chosen by `category`, and stores them in the loaded table; a file with no usable `hhea`/`OS/2` metrics is refused |
| At most two web families per page | The cap counts a site family like any other, as `check_fonts` in `theme/settings.rs` does today: the theme's web code face is counted with the heading and body, so on a theme whose code font is a bundled web face a selection of two distinct web families is refused on write. The compiler's render time fallback of the code font to `ui-monospace` does not make such a selection writable; the setting `system_code_font`, which the customise screen stores with it, does. The install report lists, per theme, the pairs that stay within the cap |
| Font budget | The sizes of every distinct file loaded (heading roman, body roman and italic, and the theme's web code face roman; a file two roles share counts once, as `font_kb` does today) are summed from the files as installed, against the theme's budget, on write and in the install report; a pair over budget is refused with the same plain sentence, and the install check reports the font's weight at each theme's budget so the operator sees it before offering |
| Latin Extended A | Computed from the file's `cmap`; full coverage, or the gaps listed in `font.toml` and compared with the file by the check, so a recorded gap cannot be wrong |
| Preload of the body face | Same one file, roman only, when the saved `font_body` is a site font |

**File safety.** A font file is untrusted input, even from a paying client.

- A file is read and parsed **once, at install time and at kernel start**, never
  on a request path. The check unpacks the WOFF2 with `wuff` and parses the result with `ttf-parser`, the pair
  `fonts_tests.rs` already uses for metrics (both are dev dependencies today; part (n1a)
  makes them normal dependencies of the kernel); anything either refuses is refused.
  A `file`, a `document` and every other name in `font.toml` must be a bare file name:
  a value holding a path separator, `..` or a leading dot is refused, so no entry can
  reach outside its directory. The
  check also refuses a file over 300 KB (a family over 600 KB), a WOFF2 header
  whose declared unpacked size (`totalSfntSize`) is over 1 MB, read from the
  header before any unpacking so that no file can make the unpack allocate more
  than that, an empty `cmap`, a file whose declared table lengths run past the file, and a
  `font.toml` checksum that does not match.
- At kernel start a file is checksummed first and parsed only if it matches the
  `sha256` the install check recorded, so start up only unpacks bytes that
  already passed the install check, under the same size bounds.
- The result of the parse (the metrics, coverage and sizes) is held in memory
  in the loaded table. The route serves the file's bytes as read at start up
  and checked against `sha256`; it never re-parses and never opens a path the
  request names, only a path in the table.
- The URL is `/_fonts/<id>/<sha256 prefix>.woff2`, versioned by content like a
  bundled face, but for the browser only (`Cache-Control: private,
  max-age=31536000, immutable`). `private` keeps a CDN or other shared cache
  from holding the file: a shared cache would answer after a withdrawal, an
  expiry or a host moving to another site without running the host and licence
  test, and the design has no purge for it. The
  `<id>` and hash are looked up in the table; any other value is a 404 with no
  filesystem access. A font is served by the kernel with
  `Content-Type: font/woff2` and `X-Content-Type-Options: nosniff`.
- A browser that already holds a file keeps it for the length of its cache
  entry after withdrawal; it is no longer referenced by any page, so it is not
  used, and the file cannot be fetched again. Removal does not recall copies.
- The kernel never converts, subsets or fixes a file, and never accepts a font
  over HTTP. Files arrive on the operator's disk only.

**Served only where offered.** `/_fonts/` checks the request host's site
and answers 404 unless its `fonts_extra` names the id (and, for a commercial
font, the host passes the licence's domain test). The response is
`private` (above) and also sent with `Vary: Host`, so no shared cache keeps it
and a browser cache keys it by host; the preload link and the stylesheet are per site already. A site
that is not offered a font cannot probe for it: 404 is the same whether the id
is missing, installed or offered elsewhere.

**Removal and fallback.** Two different things end a font. *Withdrawal* is the
operator's act, `trovato font withdraw`, and the only operation that writes
`fonts_extra`, network wide. *Unavailability* is local and writes nothing: a
licence outside its dates, or a node whose copy fails its checks at start up (a
missing file, a changed checksum, a `font.toml` that no longer passes), drops
the font from that node's loaded table only. That node serves 404 and reads the
font as not installed (steps 2 to 4 below, on that node), the offers stay in
`fonts_extra`, and a healthy node is unaffected; fixing or renewing the font
restores the choice. A partially deployed node can therefore never erase an
offer other nodes use.

1. On withdrawal the font leaves the loaded table and every `fonts_extra`.
2. A site whose saved `font_heading` or `font_body` named it reads as the
   theme's default for that setting (the same read time fallback as an
   uninstalled theme), so the page renders, with no error and no layout break
   (the fallback face is a bundled or system font under the same rules). The
   saved value stays in `site_config` so a later re-offer restores the choice.
   The effective pair is then checked again against the cap and the budget, as
   `read` in `theme/settings.rs` does for a stored pair: if the remaining
   setting cannot coexist with the default that replaces the withdrawn one, both
   settings read as the theme's defaults.
3. The owner sees one sentence on the customise screen and the appearance
   screen ("The font X is no longer available for your site, so your pages use
   the theme's font."), and the operator's CLI lists the sites that were using it
   and notifies each owner by the existing mail path (`trovato font withdraw`
   prints and sends the list; a site with no mail address is only listed).
4. The compiled stylesheet cache is invalidated for each affected site.

**Option B, owner upload: not in 1.0.** Letting an owner upload a font file is
not built, for three reasons. A licence cannot be verified by a form: whether a
file may be used on these domains is a human reading a contract, which an
operator can do for a handful of fonts and cannot delegate to an upload box,
and a wrong answer is legal liability for the network. Parsing untrusted font
files at the scale of thousands of sites is an attack surface the kernel would
carry for every tenant (and every owner's upload would need the same storage,
size and abuse controls as images, plus a parser that has never been fuzzed
here). And an upload invites abuse: someone's pirated or stolen font served
from the network's domain. What would have to be true to add it: a
verification an operator can rely on that is not the owner's word (a signed
licence the kernel can check, or a foundry's own purchase API), the font parse
run in a sandbox process with a time and memory limit and fuzzed in CI, per
owner quotas, and a review queue where an operator approves each upload before
it is served. Until then owners send the font to the operator, who installs it
here.

**Part plan.** See part (n) in the parts table; each part is a separate code
prompt.

| Part | Builds | Size | Waits on | Gate |
|---|---|---|---|---|
| (n1a) | `font.toml` parsing (bare file names only), `wuff` and `ttf-parser` as kernel dependencies, the file checks (WOFF2, size, declared unpacked size, parse, metrics, coverage, checksum). **Runnable without the customise screen**: `trovato font check <dir>` prints the result | about 1.5 hours | (e) | fixture tests refuse each bad file, including a header declaring an oversize unpack that is refused before unpacking; the metrics agree with `fonts_tests.rs`'s method |
| (n1b) | The licence record checks (open fingerprint table shared with `check-font-licences.sh`, commercial record complete with `starts_on`, `FONT_LICENCES_DIR`) | about 1.5 hours | (n1a) | fixtures for each refusal; the script's fixtures still pass |
| (n1c) | `FONTS_DIR` search path, the loaded table built at start up (checksum first, local unavailability for a failing copy or a date outside the window), and the budget and family report against each installed theme | about 1.5 hours | (n1a), (n1b), (b) | start up tests: a bad copy is unavailable on that node only and writes nothing; the report counts the theme's code face |
| (n2a) | `fonts_extra` key and its write checks (installed, offer check against site hosts and `starts_on`, at most 4, administrator only), the same check on adding a custom domain | about 1.5 hours | (n1c) | write checks, including an offer before `starts_on` and a refused custom domain |
| (n2b) | Validation of `font_heading` and `font_body` against theme plus offered fonts, the budget (every distinct file, code face included) and family counts with site fonts, the compiler's rules for a site face | about 1.5 hours | (n2a) | validation and compile tests, a stylesheet test with a site face, the injection property test extended to family names |
| (n3) | Serving: `/_fonts/` route, start, expiry and host checks, headers (`private`), preload; removal fallback on read, including the second check of the effective pair, and cache invalidation | about 1.5 hours | (n1c), (n2b) | route tests: offered host 200, other host 404, wrong hash 404, licence host mismatch 404, before `starts_on` 404; a test that warms the font route and the stylesheet cache, then withdraws or expires the font without a restart and sees 404, a stylesheet and preload without it, and the fallback pair, including a pair that fails the check once the default replaces the withdrawn font |
| (n4a) | Operator CLI: `trovato font install` (also records the document checksum), `list`, `offer`, `withdraw`; `offer` refuses a font missing from the loaded table of the node it runs on | about 1.5 hours | (n1c) to (n3) | integration tests per subcommand |
| (n4b) | The owner notices and the mail on withdraw, hosted and AWS file shipping for `FONTS_DIR` and `FONT_LICENCES_DIR`, the restart and per node `font list` step | about 1.5 hours | (n4a) | the worked example of the operator document runs as a test |
| (n5) | The Type group listing site fonts with the "Fonts for your site" label and the removal sentence | about 1.5 hours | (n2b), (n3), (k); BG27kb, which builds the customise screen's Type group | screen tests, keyboard and screen reader checks, the font weight in plain words, and the live preview loads only the current selection's faces, within the two family cap and the budget |

(n1a) is the first part and does not touch the customise screen, so it can ship
while BG27kb is still in progress; (n5) is the only part that waits on it.

### Inheritance (part (b))

- `theme.toml` gains `base`: the machine name of the theme this one extends,
  or `stock` (the default when absent). Templates and static files fall back
  along the chain to stock: a child's `templates/` is laid over its base's,
  over the base's base, over stock; `static/` lookups do the same.
- `base` is checked with `is_machine_name` (or equals `stock`) and resolved
  only through `discover()`'s list, never joined into a path.
- Cycles are refused, depth is capped at 3 (child, base, stock; `MAX_DEPTH`
  in `registry.rs`, which counts deployed themes only), and an
  unknown base refuses the child with a warning; a refused theme is listed
  with its reason on the appearance screen, as B138 does for templates that
  do not parse.
- A child inherits its base's options, defaults and palettes, and may add
  palettes, narrow options, and change defaults. It may not add options the
  kernel schema does not have.
- A child theme is no longer needed for brand colours on a theme with
  palettes: any site using it sets its own (`custom_palette`, "An owner's
  own palette"). A child is still for
  what settings cannot say: template overrides (a wordmark that is
  markup), its own CSS, options narrowed and defaults changed, and named
  palettes it offers to every site that uses it.
- A child theme is deployed by the network operator and offered to one site
  through that site's `themes_extra`. Part (o) adds the other child: a
  site's own theme, stored in the database as revisions, never in
  `themes/`. Both are one folder format, so either can be promoted to or
  copied from the other ("The site theme (part (o))").

**Worked example: a legacy site as a child of Cronaca.** The Linux kernel
news archive has a recognisable look: a narrow left column of section links,
a dark green masthead with the site's wordmark, small sans text, and comment
threads drawn with a left rule. As a child of Cronaca it is:

```
themes/kernelnews/
  theme.toml
  static/css/kernelnews.css        (about 2 KB)
  static/img/wordmark.png
  templates/partials/masthead.html (only because the wordmark is markup)
```

```toml
name = "Kernel news"
description = "The archive's own masthead over Cronaca."
for = "One site: the kernel news archive"
base = "cronaca"
extra_only = true                # offered only through a site's themes_extra

[options]
sidebar = ["left"]              # narrowed to the archive's layout
post_list = ["dense"]

[defaults]
palette = "masthead"
sidebar = "left"

[[palettes]]
id = "masthead"
name = "Masthead green"
# light and dark token sets, checked by the same tests as every palette
```

`kernelnews.css` sets the masthead block's background to the palette's
`--surface-header` and places the wordmark. The legacy masthead is dark green
on a light page; here it is a pale green band in light mode and a deep green
one in dark mode, because every surface shares its mode's polarity, and the
wordmark ships in a light and a dark version; everything else (lists, code,
quoted mail, diffs, comments, dark mode, fonts) is Cronaca's. The operator
installs the directory and sets the site's `themes_extra` to
`["kernelnews"]`; the site's owner then sees it beside the offered themes.
The archive gets kernel fixes to Cronaca for free, because it copies no
template but the masthead.

### Structure for assistive technology (parts (f) to (i))

- Every page has a skip link (already in `base.html`), landmarks (`header`,
  `nav` with a label, `main`, `footer`; `aside` for a sidebar) and a single
  `h1`: the post title on a post, the site name on the front page, the
  page's title elsewhere.
- **Comment threads become nested lists** (built in part (f), in the kernel
  `comments.html`, because its CI job checks them on every theme; the
  subject line stops being a heading and sits inside the comment's one
  heading) (`<ol class="comments__list">`,
  replies in a nested `<ol>` inside their parent's `<li>`), so a screen
  reader announces the depth ("list, 3 items, level 2"). Each comment has a
  heading (`h(3 + depth)`, capped at `h6`) holding the author
  and the time, and a "Reply to <name>" link whose accessible name includes
  the name. The depth classes from part (a) stay as the visual layer.
- **Visual indent is capped on phones** (unless a theme section says
  otherwise, as Pietra and Cronaca do): below 30rem width, indent stops at
  depth 3 (6rem; deeper indents leave too little line and scroll the page
  sideways at 320 CSS pixels), added in part (f) with this text, and from
  depth 4 the comment
  shows "In reply to <name>" as text above its body. On wider screens the cap is
  depth 6, as built in part (a), and from depth 7 the comment shows "In reply
  to <name>" the same way.
- Images render the post's alt text; `alt=""` only when the author marked the
  image decorative; the caption is never repeated as alt (a `figcaption` with
  the same text as the alt is a test failure). A grid link's accessible name
  is the post or photo title (the image inside it has `alt=""` only when the
  title is the link text beside it).
- `<html lang>` and `dir` come from the site's language setting (already
  `active_language` and `text_direction`); layouts use logical properties
  (`margin-inline-start`, `padding-block`, `inset-inline-end`), so right to
  left works without a second sheet.
- Sticky headers never hide a focused element (WCAG 2.4.11): any sticky
  header sets `scroll-padding-top` to its own height, and the job tabs through
  the page and asserts each focused element's rectangle is not covered.
- Targets at least 24 by 24 CSS pixels (WCAG 2.5.8); focus indicator at least
  2px, 3:1 against both adjacent colours (WCAG 2.4.13 as a goal).

### Picking and customising (parts (k) and (l))

**Step 1, the theme gallery** (`/admin/appearance`, the existing Themes page
extended): one card per offered theme, with a light and a dark screenshot of
the seeded demo content (part (f) seeds it and generates the screenshots in
CI as artifacts, committed per release), the theme's name, its one line of
who it is for, its font weight in plain words when over the default budget,
and "Customise" and "Use this theme" buttons.

**Step 2, the customise screen** (`/admin/appearance/customise`):

- A live preview of the owner's own content fills most of the width: a
  same origin frame of the preview route, stacked under the controls on a
  phone, with a "Phone", "Desktop" and "Dark" toggle (phone narrows the frame
  to 390 CSS pixels; dark sets `data-scheme` in the frame; "Dark" starts pressed when the
  site's `scheme` is `dark`, and unpressed means `light`).
- Controls in four groups: **Colours** (palette, accent, scheme),
  **Type** (heading font, body font, text size), **Layout** (post list,
  sidebar, line length, density), **Header and images** (header style, logo,
  dark logo, header image, favicon, featured images). Each group shows its two
  or three most used options; the rest sit behind a "More" disclosure
  (`<details>`). Controls are visual (palette swatches, font specimens, layout
  thumbnails) and always carry a visible text name; swatches are radio buttons
  with labels, not colour only.
- When the accent is adjusted, the screen shows both colours side by side
  with their hex values and one plain sentence.
- **Your own colours** (BG87b), in the Colours group: three colour inputs,
  page, text and accent, each with its hex value, which set
  `custom_palette` in place of the palette swatches. When a colour was
  moved the screen shows the colour asked for beside the one used, with the
  sentence `theme::derive` returned; a refused set shows the reason and
  saves nothing.
- Changes preview without saving. "Save", "Discard" and "Reset to theme
  defaults" are always visible (a sticky action bar that sets
  `scroll-padding-bottom`); "Reset to theme defaults" asks for confirmation.
  When the theme being customised is not the site's current theme, "Save"
  reads "Save and use this theme", beside "Save for later".
- Text size steps are labelled in words ("Default", "A little larger",
  "Larger", "Larger still", "Very large", "Largest", one per step), never as multipliers.
- The two web font family cap never shows as an error: in a theme with a
  `font_code`, a heading and body choice that makes two web families on its
  own switches code to the `ui-monospace` stack and says so in one sentence
  ("Code now uses your device's monospace font, so the page still loads
  only two fonts.").
- After "Use this theme", the screen opens on Colours, so an owner picks a
  palette and accent on day one and sites diverge from the defaults early.
- The whole screen meets WCAG 2.2 AA and works by keyboard and screen reader.
  A control change announces nothing by itself, except through one
  `role="status"` region, present and empty (never hidden) from page load,
  which receives the sentence when the kernel changed the owner's choice (an
  adjusted accent, own colours moved or refused, code switched to the system
  monospace) and the outcome of
  Save, Discard and Reset. "Phone" and "Desktop" are a radio pair; "Dark" is a
  separate toggle button with `aria-pressed`. The preview frame has a title
  ("Preview of your site with unsaved changes").

**The preview (part (l)).**

- `POST /admin/appearance/preview` (owner only, CSRF) validates the unsaved
  settings with the same `ThemeSettings::validate` and the same offered and
  installed check as a save (so an owner cannot preview another site's
  `extra_only` theme), and writes them to the
  owner's **session** under `theme_preview.<tenant>`; nothing else stores them.
- `GET /_theme/preview` (owner only, the session's site must be the host's
  site) renders the site's front page, or `?path=` a same site content path
  (exactly one leading `/`; refused if it starts with `//` or `/\`, holds a
  `?`, `#`, a `..` segment or a control character, is reserved by
  `services/reserved_path.rs` after stripping a language prefix, or starts
  with `/_theme`), resolved through the alias table to an item, category term
  or gather page and rendered by the front end page builder only, never
  dispatched to another handler, and only when the item, term or gather page belongs
  to the host's site and passes the owner's own `view` access check. So the
  frame override never wraps an account or admin page. While rendering a
  preview, the page builder writes every link to a path this route would
  accept as `/_theme/preview?path=<that path>`, so the owner clicks through
  their own site inside the frame; every other link (account, admin, another
  host, off site) keeps its text and styling but loses its `href`, so no click
  in the frame lands on a page that refuses framing. Pages it does render
  may hold forms (comments, search), so the customise screen's frame is
  `<iframe sandbox="allow-same-origin">` (no `allow-scripts`, `allow-forms`,
  `allow-popups` or `allow-top-navigation`): nothing in the frame runs a
  script, submits a form or navigates the screen, and the screen sets
  `data-scheme` on the frame's `<html>` itself, ignoring the owner's own
  stored reader choice. It renders with the theme and settings from
  the session, bypasses the page and edge caches, and is sent with
  `Cache-Control: no-store, private`. The session's preview settings are
  cleared on Save, Discard and logout. It links
  `GET /_theme/preview.css` (owner only, the same host check, reading only
  `theme_preview.<host's tenant>`; `no-store, private`), which compiles
  the session's settings on each request; it is never served through the
  public hashed URL, never inserted into the cache, and never written to
  `site_config`. Never a public query parameter: a URL never carries settings.
- The preview page carries no inline style.
- **The one frame override.** Only the `GET /_theme/preview` handler may send
  `X-Frame-Options: SAMEORIGIN` and `frame-ancestors 'self'`. It does so by
  inserting a response *extension* (`FramePolicy::same_origin()`, a struct with a
  private field and a `pub(crate)` constructor in `security_headers.rs`; a
  layer that rebuilds the response drops it and so fails safe to `DENY`, and
  the route test runs through the full router stack), not a header, so no
  plugin or other handler can produce it by setting a header.
  `inject_security_headers` takes `FramePolicy` out of `response.extensions()`
  and passes it to `apply(headers, security, is_https, frame)`: when present
  it sends `SAMEORIGIN` and the CSP with `frame-ancestors 'self'` in place of
  `'none'`, a second `HeaderValue` built once in
  `SecurityHeaders::from_lookup` by replacing that directive in the assembled
  policy (so `CSP_REPORT_URI` and report only mode are kept; in report only
  mode `X-Frame-Options` is what enforces framing); otherwise
  exactly today's headers. Tests: the
  preview route sends the override; a sample of every other route (all
  routes the router lists, requested with an owner session) sends `DENY` and
  `frame-ancestors 'none'`; a handler that sets `X-Frame-Options: SAMEORIGIN`
  as a header still gets `DENY`. This change is authorized by the task and is
  the only loosening of a security header in the design.

### The site theme (part (o))

Parts (a) to (n) keep a site's look as settings in `site_config` and offer
themes an operator deploys. Part (o) widens that to one rule: **every site owns
exactly one theme, its site theme, and that theme is the one source of truth
for the site's look.** The customise screen's controls are an editor for it.
Nothing about a site's look lives anywhere else.

**What it is.** A site theme is created the first time anything about the
site's look is saved. It is a child of the base theme the owner picked
("Inheritance"), and holds the same folder a deployed theme holds. **Depth.** The site theme is
one layer above the chain it extends and is not a deployed theme, so it is not
counted by `MAX_DEPTH`: the chosen base keeps the existing cap (an offered
child, its base and stock are three, valid today), and the site theme adds a
fourth, last layer. The registry validates the base chain with the unchanged
rule and the site theme with its own check (`base` names an offered, loaded
theme; the chain below it is already valid), so no existing operator child
becomes invalid. A unit test builds the chain site theme, offered child,
base, stock and passes it, and builds a deployed chain of four and refuses it.

```
theme.toml                  base, narrowed options, defaults, palettes
                            (including the owner palette, BG87a)
static/css/site.css         the owner's CSS (optional)
static/img/                 images, as media references (part (j))
templates/                  overrides of templates the base or kernel offers
```

`theme.toml` is the same file and the same validation as for an operator theme.
The settings the controls write (palette, accent, fonts, sizes, layout, scheme)
are the `[defaults]` of the site theme, not a second store beside it. The
logo, dark logo, header image and favicon are **media references** in
`theme.toml` (the file id, checked as in part (j): same site, allowed type,
size caps, not deleted), never copied into the folder, so a replaced image is
one change and the export (below) can carry the file by id. **Retained media.**
Part (j)'s rule that a replaced image is deleted when nothing references it
now counts every retained revision as a reference, so a restore or an export
of an earlier revision never meets a dangling id; the image is released when
the last revision naming it is pruned. A file referenced only by a non live
revision stays unservable to the public (part (j)'s serving rule counts the
live revision only; the owner and administrators see it in the editor). A test
replaces a logo, restores and exports the earlier revision, and checks the
old file is not publicly served while inactive.

**Where it lives.** In the database, scoped to the site (`tenant_id`), never
under the install's `themes/` directory, so every node serves it, a site move
(BG57 in [hosted-tenancy.md](hosted-tenancy.md)) carries it as site rows, and
the operator's file shipping is not involved. Two tables, created by one
migration in part (o1), expand only:

- `site_theme_revision`: `id`, `tenant_id`, `revision` (a per site counter),
  `author_id`, `created` (a timestamp), `note` (one line, at most 200
  characters), `base_theme` and `base_version`, `files` (JSONB: path to
  content, text files inline; images are media references, never bytes), and
  `sha256` (the hash of the canonical `files` value). A row is **immutable**:
  nothing updates it (a trigger refuses), and only retention (below) or the
  site's own removal deletes it. Every save
  writes a full new row, never a delta, so any revision is complete on its own.
- `site_theme_live`: one row per site, `tenant_id` and `revision` (part
  (o1) keeps no `settings_rev` here; see "Part (o), first code part" at the
  end). The live revision is a **pointer**; publishing, restoring and undoing
  move the pointer, with a compare and swap on the revision the editor started from.

The two tables are listed in the BG57 inventory as site tables
(`tenant_id`, "Export by `tenant_id`"). **Retention** is one rule, applied inside
the save's own transaction (not deferred to cron, so no growth between runs):
keep the newest 200 revisions and at most 16 MB of `files` per site, whichever
is fewer; delete the oldest first; never the live one. A restore writes a full
new revision, so its target needs no protection and nothing is exempt. A
test saves and restores more than 200 distinct revisions and asserts the row
count and byte total stay within both limits.

**Reading and compiling.** Part (c)'s compilation is the path. On save the
kernel validates the revision, compiles the settings to the token sheet and
appends the owner's `site.css` after it, hashes the result, and stores the hash
beside the live pointer (`theme_css.<machine name>`, part (c)'s key, now keyed
by revision). `/_theme/{sha256}.css` serves it from the site's own host with
the part (c) cache and headers, so a revision is cached by its hash and a
restore to an old revision is served from cache again. Templates compile into
the site's template set at save and are cached by `(tenant_id, revision hash)`;
a site with no site theme reads the schema defaults exactly as today. The
theme map (part (b)) carries the live revision number, so rendering a page reads
no extra row. A revision is cached on every node by hash, so nodes agree
without a restart. **Invalidation is bounded to the site.** The theme map
holds only the small live pointer (revision number, hash, base theme), never
revision contents, which load on demand by hash. A pointer move does not use
the whole map rebuild of part (b): it publishes the site's `tenant_id` on the
existing invalidation channel and each node reloads that one
`site_theme_live` row and swaps one map entry, under the same lock but for one
entry. This adds no per site generation (the whole kind generation of
hosted-tenancy.md is untouched, and still serves operator and network key
writes). Part (o1)'s gate includes a measurement at 10,000 configured sites
of the lock time of one pointer move; a design that needs the full rebuild
for it is not accepted.

**Settings kept per theme.** Part (b) keeps one settings row per theme so a
switch and back restores each. The site theme keeps that promise inside
`theme.toml`: `[defaults]` is the chosen base's, and one `[kept.<machine name>]`
table holds the settings last saved under each other base. Switching base
moves the current defaults into `kept.<old base>` and takes the new base's
defaults from `kept.<new base>` when present; switching back restores them
exactly. A test saves different settings under two bases, migrates, switches
away and back, and compares.

**Migration of what exists, and the rolling upgrade.** On the first read after
part (o1) ships, a site with `theme_settings.<machine name>` rows gets a site
theme whose first revision is built from them: the `theme_default` theme is
the base and its row the `[defaults]`, every other theme's row a
`[kept.<machine name>]` table (note: "Created from existing settings").
The old rows stay for one release (expand, then contract), and the release
keeps them **in step**: a save writes the new revision and, in the same
transaction, the legacy row and, for settings, its `settings_rev`. A server
still on the previous release, and a configuration import, write only the
legacy rows. At every map rebuild a new server compares each site's legacy
rows with its live revision and, where they differ, records them as a new
revision (note "Imported from settings saved elsewhere"), so writes accepted
by either release stay visible. (Part (o1) compares the rows themselves
rather than a `legacy_rev` beside the pointer: a `theme_default` write and a
configuration import never bump `settings_rev`.) A mixed version test writes
through each and reads through both. The following release drops the legacy
writes and rows.

**The controls write into it.** Save on the customise screen builds a new
revision from the live one with the changed `[defaults]` (and media
references), validates it with `ThemeSettings::validate` and the offered and
installed check ("Settings schema"), and moves the pointer. "Reset to theme
defaults" writes a revision whose defaults are the base theme's. Preview (part
(l)) renders a candidate revision from the session, as it does settings today,
and the preview stylesheet includes the candidate's CSS and templates; nothing
reaches a public URL before Save. Changing palette, fonts, layout and images
through the controls needs **no new permission**: whatever permission takes the
customise screen (part (k)) takes these.

> **Fact checked against `main`.** The permission `administer themes` is in
> `NETWORK_ONLY_PERMISSIONS` (`models/role.rs`), so a site role cannot hold it
> (`site_roles.rs` refuses it), and `admin_appearance.rs` takes it for the
> network's theme choice. The customise screen (BG27ka) therefore needs a
> permission a site role can hold; that part's design names it, and part (o)
> reuses whatever it names. Part (o) adds only the two below, and neither is
> network only.

**Two permissions.** Per site role, through the existing permission system
(`role_permissions`, the site roles screen, `site_roles.rs`):

| Permission | Allows | Held by default |
|---|---|---|
| `edit site theme css` | Write, save and restore the owner's `site.css` | the site `owner` role (added to `OWNER_PERMISSIONS`, and to existing sites' owners by migration, as earlier parts did) |
| `edit site theme templates` | Write, save and restore template overrides | **nobody**: an operator or network administrator grants it to a role on a site (or to the network's roles that reach sites) |

Every install sets these as it sees fit: a hosted network may grant the first
to nobody and the second to a paid plan's owners; a single site may grant both.
Neither permission carries the other; templates reach more than CSS does, so
holding the template one does not allow CSS edits unless the role also holds
the first. A role without a permission still sees the history of those files
read only. Neither is in `NETWORK_ONLY_PERMISSIONS`; a test pins that and pins
the seeded defaults.

**Owner CSS rules.**

- Served from the site's own host only, through the hashed sheet above. The
  content security policy stays as it is: no third party host is added, so `url()` to another host and
  `@import` from another host fail in the browser. They are also refused on
  save, with the line and the URL named, so the owner learns why. `@import` of
  the site's own stylesheets and `url()` of the site's own media are allowed. The off host
  check runs on parsed tokens, so CSS escapes, `image-set()`, `@font-face src`
  and protocol relative `//host` are caught; the policy is the backstop.
- Size limit: 64 KB per file and 128 KB per theme (CSS plus templates),
  checked on save.
- The CSS is parsed on save and **refused on a syntax error**, with line and
  column. The parser in `compile.rs` is a test helper for the compiler's own
  fixed output (it knows only those selectors and asserts on anything else),
  so it cannot read owner CSS. Part (o2) adds a general CSS Syntax Level 3
  tokenizer and parser, taken from a maintained crate (such as `cssparser`)
  after the dependency review of CONTRIBUTING.md, never a hand written one;
  it returns errors with positions and never panics, pinned by a property test
  over arbitrary bytes. Parsing never happens on the request path; the request
  path serves stored, already compiled bytes.
- **Contrast and colour vision checks run on save and warn, never block.**
  The checks of "Colour and contrast" run on the rendered result against
  the demo content (part (f)) in light and dark: the warning names the
  specific failing pair ("Link text on the page background is 3.1 to 1 in
  dark mode; 4.5 to 1 is needed. Selector `.entry a`, line 42.") and the
  checks it ran. Jeremy ruled that owners may break their own look; a
  warning is saved with the revision and shown again on the history list, and
  Save still succeeds.
- **Safe mode.** `?theme_safe=1` on any page of the site, honoured only for a
  signed in user who holds a theme permission on that site (checked
  server side; anyone else gets the normal page), renders the base theme with
  the owner's `[defaults]` but without the owner's CSS and templates, with
  `Cache-Control: no-store, private` and a visible banner with a link back.
  The customise screen links to it, and the editor shows it whenever a save
  produced a warning or a template notice. A broken theme can always be fixed
  because the editor itself is an admin page, which never loads the site CSS or
  templates (Fact 6).
- Owner CSS is linked only by the public layout. Admin pages (which never load
  the site sheets, Fact 6), the account pages and mail do not link it.

**Owner template rules (Tera).**

- Overrides only of templates the base theme or the kernel offers, **by name**
  (the registry's template list); a name outside the list is refused on a
  save. A new template name cannot be added. (Inactive overrides left by a base
  switch, and those an import keeps, stay in the files and are never rendered.)
- **Autoescape is always on** and cannot be switched: `{% autoescape false %}`,
  and any `safe` filter or `safe` test in an owner template, are refused on
  save (the kernel's own `| safe` rule, "SAFE" comments, stays for kernel
  templates). The kernel's own sanitised values arrive already marked.
- **No `include`, `import` or `extends` outside the site's own theme chain**
  (site theme, then its base chain, then stock), resolved by registry name,
  never by path; `..`, absolute paths and any other site's names are refused.
- **No access to other sites' data.** The render context is exactly the one
  the kernel passes to the template today; part (o) adds no variable, no
  function, no filter, and a template cannot call a function that takes a
  tenant argument. Template functions that reach the database are the
  kernel's existing ones, which already resolve against the request's site,
  and a two site test gives each site a distinct template marker and distinct
  data sentinels, requests both hosts in both directions, also after the
  caches are warm, and asserts that neither the other site's marker nor its
  data ever appears.
- **Limits Tera can enforce.** Tera renders synchronously and cannot be
  interrupted, so the time limit is a **static work bound** checked on save
  plus a watchdog, not a timer alone. The bound: the deepest nesting of `for`
  along the include, macro and call graph (a macro or include inside a loop
  adds its own loops) is at most 2; every `range()` argument is an integer
  literal at most 1,000; a loop over a context list counts as 1,000; `macro`
  recursion is refused. Work per template is then at most about 10^6 loop
  bodies times the template's bounded size, which finishes in well under a
  second, and a fixture of two nested 1,000 loops that emits nothing pins it.
  At run time the override renders on the blocking pool with a short
  deadline; on expiry the request answers with the base template at once, the
  revision's override is switched off on that node until the next save
  (a circuit breaker, so a bad override costs one deadline, not one per
  request), and at most a fixed number of override renders run at once per
  node, the rest using the base. The owner template set is
  built with an allow list of functions and filters: the built in `get_env`,
  `get_random` and `now` are not registered for it, so an override cannot read
  the process environment, and it adds no function of its own. The limits are
  checked on save: source size per template, nesting depth of `if` and `macro`
  (8), and the loop bound above.
  After each render the output is checked against 1 MB (the render writes
  into a bounded buffer that stops at the limit). On breach the request renders
  the base template instead, a notice (`role="status"`, shown to users who hold
  the template permission) names the override, and the breach is logged against
  the revision. The breaker's trips are recorded against the revision so the owner is told on
  the editor.
- A template that **fails to compile is refused on save** with the Tera error
  and the line. Compile includes resolving every `include` and `extends`, and
  checking each variable path against the context's known names when the
  name is known (an unknown one is a warning, not a refusal, because contexts
  vary by page).
- Templates are Trovato specific. The design says so plainly in the export
  (below) and on the editor screen.

**History and undo.** A "History" list on the editor: revision number, author,
time, note, the base theme's name, and any warnings. Per revision a **diff per
file** (unified, text only; an image shows its media id and name). **Restore**
any revision writes it as a **new revision** (note "Restored revision 14"); no
revision is ever edited, and only retention removes one, and undoing the restore is another
restore. **No silent overwrite**: every save carries the revision the editor
began from; if the live revision moved since, the save is refused and the
screen shows the other person's change (author, time, note and the diff
against what the owner began from) and offers "Save on top of it" as a new
revision (which then contains both sets of changes only if the owner merged
them by hand; the diff makes that visible) or "Discard mine". The refusal is
the compare and swap on the pointer, so two saves in one second cannot both win.

**Authorization covers the whole difference.** Every save, restore and
import is checked against the live revision, file by file: adding, changing or
deleting `static/css/` files needs `edit site theme css`, and doing so to
anything under `templates/` needs `edit site theme templates`. A restore or an
import whose full replacement drops or alters a file the actor may not edit is
refused whole, naming the file. The permission matrix tests removal and
replacement as well as addition.

**Switching the base theme** keeps the owner's CSS and templates, and says which
no longer apply: the screen lists every template override whose name the
new base does not offer (it stays in the revision, inactive, and applies again
if the owner switches back) and every `var(--…)` token the new base's
token sheet does not define (found with the parser above) and every class
selector that names a class found in no template of the new base's chain
(read from the class attributes of the chain's template sources), shown as
"may no longer match", a warning and not a verdict, since a selector can match
markup the sheet never mentions. Defaults the
new base cannot hold fall back to its own, named in one sentence each.

**Export and import.** The site theme exports as **one archive** (a `.zip`,
built by `trovato theme export <site>` and the editor's "Download my theme"
button): the theme folder as it is, plus `manifest.json` naming the base theme
and its version (`base_theme`, `base_version`, the kernel version, the revision
number and hash), and the media it references **exported by id and file**
(`media/<id>-<name>` with the id, MIME type, alt text and dimensions in the
manifest). The CSS and images are plain files a person can reuse anywhere
(Trovato says so on the export screen); **templates are Trovato specific**
(Tera over Trovato's context) and the manifest's `templates` list says which
files they are. The export is built from the live revision (or a chosen one);
the export of a revision with warnings carries them in the manifest.

Import (`trovato theme import <site> <archive>` and "Upload a theme") onto any
Trovato install creates the site's theme as a **new revision** (note "Imported
from <archive name>", the manifest's revision named), validated by the same code
as a save, so an archive from another install cannot skip a check. It **refuses,
with the reason**, what the target lacks: a base theme that is not installed
(naming it and its version), a font the target does not have (naming the
font), a media file whose type, size or dimensions fail part (j), an archive
past the size limits, an entry with an absolute path or `..` (never extracted
to disk: entries are read in memory by name), a symlink, more than 500 entries,
and a template override whose name is not a valid template name (an
override the target's base merely does not offer is kept **inactive**, as when
switching base, and listed; kernel template names count as offered). A refusal
writes nothing: import is all or nothing, in one transaction. The import runs
the owner's permissions on the full difference from the live revision
("Authorization covers the whole difference"), so an archive without
templates cannot remove existing overrides unless the importer may edit them.

**Operator themes and promotion.** Operator deployed child themes
(`themes_extra`, part (b), the "Inheritance" section) stay for themes an
operator offers to several sites. They **become the same folder format** as a
site theme (`theme.toml`, `static/`, `templates/`), so an owner's theme can be
**promoted** to an offered one (`trovato theme promote <site> <machine name>`
writes the revision as a folder under `THEMES_DIR` and the operator offers it)
and an offered one can be **copied back** into a site as its site theme (a new
revision). Promotion is an operator action on the operator's disk and review;
a site's own revisions never write there.

**Limits.** One place, one constant each, tested:

| Limit | Value |
|---|---|
| CSS per file | 64 KB |
| Theme total (CSS plus templates) | 128 KB |
| Template overrides per theme | 40 |
| Revisions kept per site | 200 |
| Archive | 10 MB compressed and 40 MB unpacked (counted while reading, so a bomb stops early), 500 entries, media within part (j)'s caps |
| Output per template, `range()` bound, `for` nesting, `if` and `macro` nesting | 1 MB, 1,000, 2, 8 |
| Revision note | 200 characters |

**Safety, summed.** A site's CSS and templates reach only its own host's pages
and render context. Nothing in the site theme can name another site's data, add
a script (a `<script>` element, an `on…` attribute, a `javascript:` URL, a `<form>` whose `action`, or a
control whose `formaction`, is not a literal path on the site's own host (any
Tera expression in either attribute is refused), `<base>`, `<meta http-equiv>`, `<iframe>`,
`<object>` or `<embed>` in an override is refused on save, because the
content security policy does not cover `form-action` or `base-uri`; the
sandbox suite pins each), or
load a third party resource. The same checks run on the HTML rendered from
the demo content (part (f)) at save, so markup assembled through expressions
and includes is checked as output, not only as source. For a site with a live
override, (o3) adds `form-action 'self'` and `base-uri 'self'` to the content
security policy of its public pages, so the browser enforces what the check
claims; a header test pins it, and a browser level test (where the repository's
harness allows one) tries a submit to another origin. Template overrides are the one new place an owner
writes code, which is why they sit behind their own permission that nobody holds
by default.

**Tests (all in the parts below).** The injection property test of part (c)
extended to the site theme's `site.css` (a hostile value never reaches
the token sheet, and owner CSS is appended after it, never inside it); CSS
parser refusal fixtures (syntax error, off host `url()`, `@import`, a very long
line); a Tera sandbox suite (`get_env`, `autoescape`, `safe`, escape out of the chain, a
tenant leak between two sites, an oversize output, a huge `range()`, a compile failure); the
permission matrix (no permission, CSS only, template only, both, a network
administrator); a revision immutability test (no code path updates a row; a
trigger refuses it in the migration); the concurrent save test; the restore
test; export, then import onto a second `TestApp` site, then equal compiled
sheets, also after switching bases so inactive overrides round trip; and an accessibility test that every new screen meets the rules of
"Picking and customising" and that every warning names its pair and its
location.

#### Part (o) plan

| Part | Builds | Size | Waits on | Gate |
|---|---|---|---|---|
| (o1) = BG90b | The store: the two tables, the revision model, the live pointer, reading and compiling through part (c), the controls (part (k), (l)) writing into it, the first read migration of existing settings with per theme kept settings and the legacy row sync, the bounded pointer invalidation, the BG57 inventory rows, the media references of part (j) | about 2 hours | (k), (l), (j); BG27ka (the customise screen, for the controls to write through) | store and compile tests, the revision immutability test, the first read migration test, the mixed version test, the retention test over 200 restores, the 10,000 site pointer move measurement, the retained media test, a site move test that carries the theme, the part (c) injection test unchanged |
| (o2) = BG90c | The CSS editor: `edit site theme css`, the general CSS parser (a crate, never panicking) and parse on save, the off host refusals, limits, contrast and colour vision warnings, safe mode, history list with diffs, restore, the concurrent save refusal | about 2 hours | (o1); BG27ka | the parser fixtures, the permission matrix for CSS, the warnings test naming the pair, the safe mode test, the concurrency test, keyboard and screen reader checks of the editor |
| (o3) = BG90d | Template overrides: `edit site theme templates` (nobody by default), the Tera sandbox rules with the static work bound, watchdog and breaker, the form and CSP checks, the whole difference authorization, render limits with the base template fallback and notice, compile on save, the base switch listing | about 2 hours | (o1), (o2); BG27ka | the sandbox suite, the cross site leak test, the limits tests (output cap, `range()` bound, nested silent loops, nesting), the permission matrix for templates, the notice's `role="status"` check |
| (o4) = BG90e | Export and import: the archive, the manifest, `trovato theme export` and `import`, promotion to and from `themes_extra` folders, the refusals | about 2 hours | (o1); (o2), (o3) for their file kinds | the archive round trip test, a refusal fixture for each item of the import list, an archive with a zip slip, an import onto an install without the base theme, the promotion round trip |

BG27ka is the customise screen: (o2) and (o3) need it for their editors to sit
on, and (o1) needs it for the controls to write through. Each part stays under
two hours; if (o1) runs long the plan splits it at the migration (store and
compile first, the controls and the first read migration second), and (o3)
splits at the base switch listing. The order is fixed: (o1), (o2), (o3), (o4).
Each is a pull request of its own and none changes the plugin contract, the
WIT surface or the manifest: they add kernel tables, permissions, routes and
CLI subcommands, which is addition.

### What this design chose not to build

- A theme marketplace. Owner CSS, template overrides and theme archives are
  built by part (o), under their own permissions and sandbox rules.
- Owner JavaScript, and CSS or templates that load a third party host.
- Per page or per post theme choice, per user themes, scheduled themes.
- A settings vocabulary per theme (every theme reads one kernel schema).
- Gradients, shadows or animation as owner settings.
- Owner font upload (see Site fonts for the position). A font outside the
  bundled set reaches a site only by operator install.
- A WYSIWYG page designer.
- Hashed renamed static files (the manifest scheme in `static_files.rs`
  stays unused; a query version is enough and never 404s).

## The seven themes

Each theme is original to Trovato: no layout, artwork or code is taken from
any theme surveyed above or from the legacy blog themes in other
repositories. Every theme offers Atkinson Hyperlegible Next and the system
stacks in its font lists. Palettes below give the key OKLCH values; every other token is derived
from them in the palette's own hue: `--surface` page L -0.02 (light) or
+0.03 (dark); `--surface-quote` and `--surface-code` page L -0.035 or +0.05;
`--surface-header` equals `--surface` (same polarity, like every surface)
unless a theme section says otherwise; `--text-muted` and `--text-faint` on
the text to page line at the lightness giving 5:1 against `--surface-code`;
`--border` at 3:1 against `--page`; `--ok`, `--warn`, `--error` at hues 145,
75, 25; `--diff-add`, `--diff-del` as surface tints at hues 145 and 25 with
lightness 0.03 apart. Part (d)
encodes them and its tests decide the final numbers (a value that fails a
test is moved, not the test).

No two themes share a default post list style, so no two share both the
default list and the front page signature. The signature belongs to the theme,
not the list style: Bolina's strip and Rivista's lead and Manuale's project landing
stay above whichever `post_list` is chosen, Cronaca's aside lives in its sidebar, and Pietra's,
Foglio's and Pellicola's signatures are their default list and change with it.

| Theme | For | Default post list | Front page signature |
|---|---|---|---|
| Bolina | Sailing, travel and outdoor logs | `log` | the latest position strip |
| Pietra | Home and family journals | `full` | the whole latest story |
| Cronaca | Technical news | `dense` | lead plus most discussed |
| Foglio | Writers who want only words | `titles` | titles grouped by year |
| Rivista | Group and multi topic blogs | `sections` | lead story over sections |
| Pellicola | Photography | `grid` | the edge to edge grid |
| Manuale | Open source projects and documentation | `cards` | the project landing |

**Renamed:** the working name **Galleria** is replaced by **Pellicola**
("film"). Galleria is the name of a long established JavaScript image
gallery library, a product in exactly this theme's domain, so a photography
theme of the same name would be confused with it. The other five working
names (Bolina, Pietra, Cronaca, Foglio, Rivista) found no clash with a known
theme or product: "Rivista" appears only as the Italian translation of
vendors' themes named "Magazine", not as a product name.

### Bolina: a logbook

*For sailing, travel and outdoor blogs.* A bolina is the close hauled point of
sail: steady progress against the wind.

- **Type:** headings Atkinson Hyperlegible Next (semibold, slightly open
  tracking, never all caps); body Literata. Dates, places and conditions in
  `font-variant-numeric: tabular-nums`, so a column of dates aligns.
- **Post list `log` (default):** one row per entry, like a ship's log: date
  (with weekday), place (from a place field when the content type has one,
  else the first category), conditions (an optional short field: "NW 15 kn,
  slight sea"), title, and a small square thumbnail at the row's end. On
  phones the thumbnail moves above the title and the three data cells become
  one line. Also offered: `cards`, `full`.
- **Front page signature, the latest position strip:** a full width band
  above the log with the most recent entry's place, date and its photo
  *beside* the text on desktop (photo at the inline start, 3:2, half the
  band) and *above* the text on phones (never under it), then the log.
- **Posts:** text at the `line_length` measure (default `medium`); photographs break out to a wide
  column (`min(100%, 72rem)`), captions below in muted text; an optional map
  link (a plain link to the place on an OpenStreetMap URL, built from a
  validated latitude/longitude field, never an embedded map, so no third
  party request) under the title.
- **Header styles:** `plain` (site name and navigation on the page colour),
  `photo` (header image *above* the name, full width, name and navigation on
  the solid header surface below it).
- **Palettes:**
  - *Bonaccia* (calm): light page `oklch(0.985 0.006 230)`, text
    `oklch(0.27 0.03 240)`, accent `oklch(0.50 0.11 230)` (sea blue); dark
    page `oklch(0.21 0.025 240)`, text `oklch(0.93 0.01 230)`, accent
    `oklch(0.78 0.09 220)`.
  - *Maestrale* (crisp): light page `oklch(0.99 0.003 250)`, text
    `oklch(0.24 0.02 255)`, accent `oklch(0.47 0.15 260)`; dark page
    `oklch(0.19 0.02 255)`, text `oklch(0.92 0.008 250)`, accent
    `oklch(0.80 0.10 255)`.
  - *Tramonto* (dusk): light page `oklch(0.975 0.012 80)` (sand), text
    `oklch(0.28 0.03 260)`, accent `oklch(0.52 0.12 40)` (burnt orange);
    dark page `oklch(0.22 0.03 265)`, text `oklch(0.93 0.015 80)`, accent
    `oklch(0.80 0.10 60)`.
- **Layout ideas:** sidebar `none` (default) or `right` (trip index: a list
  of trips by category with entry counts). No decoration beyond one thin rule
  between log rows.

### Pietra: a family journal

*For home and family journals with long personal stories.*

- **Type:** headings Fraunces (soft, low contrast optical size, weight 600);
  body Source Serif 4 at the `line_length` measure (default `medium`), density `airy` by default (line
  height 1.7).
- **Post list `full` (default):** each story in full on the front page, with
  one lead photo above the title, the byline (avatar, author name, date) under
  the title, then the whole body; a "Comments (n)" link at the end. Also
  offered: `cards`, `titles`.
- **Front page signature, the whole latest story:** the newest story
  in full as the first thing on the page, then older stories in full below,
  paged; with two authors the byline makes each story's voice clear.
- **Bylines with avatars:** a 2.5rem round avatar (the user's picture, or
  their initials on a palette surface, never a generated face), the name in
  the body face's semibold, the date in muted text.
- **Comments as a conversation:** each comment on a soft `--surface` card
  with the avatar to the inline start and the name as the heading; replies sit
  inside their parent's card, indented by the avatar's width, at most three
  cards deep; below 30rem replies are not nested inside cards but stack as
  sibling cards indented 1rem per level (cap 3), with "In reply to <name>" above
  the body; from depth 4, replies stack as sibling cards at the depth 3
  indent with "In reply to <name>" above the body, on every width; the reply form is labelled "Reply to <name>". No vote counts, no badges.
- **Header styles:** `centered` (name and slogan centred over a thin rule,
  default), `photo` (a wide header image with the name below it).
- **Palettes:**
  - *Travertino* (warm stone): light page `oklch(0.975 0.01 85)`, surface
    `oklch(0.955 0.014 80)`, text `oklch(0.29 0.02 60)`, accent
    `oklch(0.50 0.12 40)` (terracotta); dark page `oklch(0.22 0.015 60)`,
    text `oklch(0.93 0.012 85)`, accent `oklch(0.78 0.10 45)`.
  - *Cotto* (fired clay, warmer): light page `oklch(0.97 0.016 60)`, text
    `oklch(0.30 0.03 40)`, accent `oklch(0.47 0.13 32)`; dark page
    `oklch(0.21 0.02 40)`, text `oklch(0.93 0.014 60)`, accent
    `oklch(0.79 0.10 40)`.
  - *Oliveto* (olive and stone): light page `oklch(0.975 0.008 110)`, text
    `oklch(0.28 0.025 120)`, accent `oklch(0.46 0.09 130)`; dark page
    `oklch(0.21 0.015 120)`, text `oklch(0.93 0.01 100)`, accent
    `oklch(0.80 0.09 125)`.
- **Layout ideas:** one column only (no sidebar option); photos inside a
  story at the text width with an option for a two photo row
  (`figure.pair`, two images side by side above 40rem, stacked below).

### Cronaca: technical news

*For technical news sites: dense, precise, long threads.*

- **Type:** one family for headings and body, Public Sans (compact, high
  x-height), so the second web family can be **JetBrains Mono** for code
  (`font_code = "jetbrains-mono"` in Cronaca's `theme.toml`),
  quoted mail and diffs. Body at `text_size` 1.0, density `compact` by
  default (line height 1.55, still above the 1.5 floor).
- **Post list `dense` (default):** a compact index: title (link), one line
  summary, then a meta line (author, date, category, "n comments"), no images,
  rows separated by a hairline. Also offered: `titles`, `cards`.
- **Front page signature, lead plus most discussed:** two columns above
  60rem: the dense list of recent articles, and an `aside` "Most discussed
  this week" (by comment count, a gather) to the inline end; one column with
  the aside after the list on phones.
- **Code:** `--surface-code` blocks with a visible border, horizontal scroll
  inside the block only (never the page; an overflowing block gets
  `tabindex="0"`, `role="region"` and an `aria-label` naming it, so a keyboard
  can scroll it), `tab-size: 8` (kernel code uses
  tabs), line wrapping off with a "Wrap lines" toggle in a later part.
  Code, diff and quoted mail blocks break out of the text measure to
  `min(100%, calc(80ch + 2rem))` measured in the monospace face, so an 80
  column patch line and a 72 column mail line fit without scrolling on a
  desktop. The overflow `tabindex` is set by the server from the longest
  line's length against the narrowest layout (any line over 20 columns, tabs
  expanded at 8: what fits at 320 CSS pixels at the largest text size),
  never measured by script, so a block that scrolls only on a phone or at
  400% zoom still takes keyboard focus. Inline
  code on a tinted surface with 0.1em padding.
- **Quoted mail:** each quote depth gets its own inline start bar *and* the
  text keeps or gains its `>` markers (the markup from the mail import keeps
  them; for HTML blockquotes a `::before` of `content: "> " / ""` per level, the empty alternative text
  so a screen reader does not say "greater than" at every level), so
  depth never relies on colour.
- **Diffs:** a `diff` code block (by its language class) shows added lines on
  a tinted surface and removed lines on another, **with their `+` and `-`
  markers kept visible** in the text, and the hunk header (`@@`) in muted
  text. The tints differ in lightness as well as hue (checked under the colour
  vision simulations).
- **Comments that stay legible deep in a thread:** a thin rule per level
  instead of large indents: 0.75rem per level, capped at depth 6 on desktop
  (as the part (a) depth classes) and 3 below 30rem; every reply's heading
  holds its author and time followed by "re: <name>", naming the parent's
  author (this also serves as the "In reply to" text below 30rem). The
  `<details>` wraps only the replies, so the top comment stays visible when
  collapsed. A disclosure per top level
  comment (`<details open>`, open by default, works with scripts off)
  whose summary is state neutral ("Thread by <name>, n replies"), so the
  native expanded state is what a screen reader announces.
- **Header styles:** `bar` (a solid `--surface-header` masthead, default;
  Cronaca's palettes set `--surface-header` 0.06 OKLCH lightness off the page
  in their own hue, darker in light mode and lighter in dark mode, inside the
  polarity bounds, with a 1px `--border` rule under it),
  `plain`.
- **Palettes:**
  - *Terminale* (neutral): light page `oklch(0.985 0 0)`, text
    `oklch(0.22 0.01 260)`, accent `oklch(0.50 0.15 340)` (magenta, so
    Cronaca's default is not one more white page with a blue link); dark page
    `oklch(0.20 0.01 260)`, text `oklch(0.92 0.005 260)`, accent
    `oklch(0.80 0.10 340)`.
  - *Carta* (newsprint): light page `oklch(0.965 0.012 90)`, text
    `oklch(0.24 0.015 80)`, accent `oklch(0.47 0.13 25)` (oxblood); dark
    page `oklch(0.21 0.012 80)`, text `oklch(0.92 0.012 90)`, accent
    `oklch(0.78 0.10 30)`.
  - *Fosforo* (phosphor, dark by design but with a light mode): light page
    `oklch(0.98 0.01 150)`, text `oklch(0.23 0.02 160)`, accent
    `oklch(0.45 0.11 155)`; dark page `oklch(0.19 0.02 160)`, text
    `oklch(0.91 0.04 150)`, accent `oklch(0.82 0.14 150)`.
- **Layout ideas:** sidebar `right` (default) or `left` holds the "Most discussed this
  week" aside followed by the category list; `none` drops both and the index
  runs full width; tables full width with sticky header cells inside a scroll box (`tabindex="0"`, `role="region"`,
  `aria-label` from the table caption).

### Foglio: a single sheet

*For writers who want nothing but the words. The reference theme (part
(f)) and the fastest page on the network.*

- **Type:** by default **no web fonts at all**: headings and body in
  `system-serif` (`ui-serif, Georgia, Cambria, "Times New Roman", serif`),
  meta in `system-sans`. An owner may switch the heading face, the body face
  or both to bundled families; the two family cap applies as in every theme.
- **Post list `titles` (default):** date and title, one line each, nothing
  else. Also offered: `full`.
- **Front page signature, titles grouped by year:** the site name, its
  slogan in muted text, then every post title under a year heading (`h2`),
  paged by count (30 titles a page), the year headings kept across pages.
- **Posts:** one column at the `line_length` measure (default `medium`), title, date, body. Headings in
  the body only change weight and size. No decoration: no rules, no cards,
  no shadows, no header image option.
- **Header style:** `plain` only. No sidebar.
- **Palettes:**
  - *Bianco* (white paper): light page `oklch(0.995 0 0)`, text
    `oklch(0.22 0 0)`, accent `oklch(0.45 0.13 260)`; dark page
    `oklch(0.19 0 0)`, text `oklch(0.92 0 0)`, accent `oklch(0.80 0.09 255)`.
  - *Seppia* (sepia): light page `oklch(0.965 0.02 85)`, text
    `oklch(0.27 0.03 60)`, accent `oklch(0.46 0.10 45)`; dark page
    `oklch(0.21 0.015 60)`, text `oklch(0.91 0.02 85)`, accent
    `oklch(0.79 0.08 60)`.
  - *Inchiostro* (ink blue): light page `oklch(0.985 0.005 250)`, text
    `oklch(0.25 0.04 260)`, accent `oklch(0.46 0.12 280)`; dark page
    `oklch(0.20 0.03 260)`, text `oklch(0.92 0.015 250)`, accent
    `oklch(0.80 0.08 280)`.
- **Budget:** under 25 KB total transfer for a post with no images (HTML,
  `base.css`, theme sheet and site sheet gzipped), checked in part (f).

### Rivista: a magazine front page

*For group and multi topic blogs: sections, featured stories, clear
hierarchy.*

- **Type:** headings Newsreader (display optical size, weight 700, tight
  leading); body Public Sans. Section labels in small caps of the body face
  (uppercase with 0.08em letter spacing and a rule on the inline start side,
  Rivista's mark; not synthesised small caps), never colour only.
- **Post list `sections` (default):** posts grouped under section headings
  (one per category, the four
  categories with the most recent posts; choosing sections is a later BL candidate), each section a row of three items
  (image above title, then summary and byline) from 60rem, two a row from
  40rem, one column on phones. Also offered: `cards`, `dense`.
- **Front page signature, lead story over sections:** the newest promoted
  ("sticky") story, or the newest story when none is sticky, as a large lead (image on the inline start half, headline
  and summary on the other half, on desktop; stacked on phones), two
  secondary stories beside or under it (title and summary, no image), then
  the sections, which leave out the lead and the two secondary stories so
  no story appears twice.
- **Hierarchy:** three clear heading sizes only (lead, section, item); a
  single accent used for section labels' rules and links.
- **Header styles:** `masthead` (centred name large, navigation under it on
  a rule, default), `compact` (name left, navigation right, one row).
- **Palettes:**
  - *Edicola* (newsstand): light page `oklch(0.99 0.002 90)`, text
    `oklch(0.20 0.01 270)`, accent `oklch(0.50 0.18 27)` (red); dark page
    `oklch(0.20 0.01 270)`, text `oklch(0.93 0.004 90)`, accent
    `oklch(0.75 0.13 27)`.
  - *Notturno* (night): light page `oklch(0.98 0.006 270)`, text
    `oklch(0.24 0.03 275)`, accent `oklch(0.48 0.14 290)`; dark page
    `oklch(0.19 0.03 275)`, text `oklch(0.92 0.01 270)`, accent
    `oklch(0.80 0.10 290)`.
  - *Primavera* (spring): light page `oklch(0.985 0.01 130)`, text
    `oklch(0.25 0.02 150)`, accent `oklch(0.47 0.11 165)`; dark page
    `oklch(0.20 0.02 150)`, text `oklch(0.92 0.01 130)`, accent
    `oklch(0.80 0.10 165)`.
- **Layout ideas:** sidebar `none` (default) or `right` (latest from each
  author); featured images `on` by default.

### Pellicola: photography first

*For photography blogs: the pictures lead, the text stays quiet.*

- **Type:** headings and body Public Sans, headings at a light weight (400);
  grid captions in the muted colour at body size. One web family.
- **Post list `grid` (default):** an edge to edge grid of photos
  (`grid-template-columns: repeat(auto-fill, minmax(min(100%, 18rem), 1fr))`,
  no gaps wider than 0.25rem, full bleed to the viewport edges), each tile a
  link whose accessible name is the post title. Tile focus is drawn inset as a two
  tone ring on a `::after` overlay of the tile link (`position: absolute;
  inset: 0; pointer-events: none`, painted above the image) carrying
  `box-shadow: inset 0 0 0 2px var(--text), inset 0 0 0 4px var(--page)`,
  plus `outline: 2px solid transparent; outline-offset: -2px` on the link so
  forced colours still draw a ring; never an inset `box-shadow` on the link
  itself, which the image paints over. So it meets 3:1 on any photo and is
  never clipped at the viewport edge. **Titles are always shown,
  below each image**, in a caption area of at least one line that wraps and is never truncated,
  with 0.5rem inline padding so it never touches the screen edge, in palette text colours
  that meet 4.5:1, never over the photo. (Revealing them on hover was
  considered and refused: the space is reserved anyway, hidden titles make a
  grid hard to scan, and a caption hidden with `display` or `visibility`
  would leave the link nameless.) Tiles have a fixed 3:2 aspect ratio with
  `object-fit: cover` so the grid never shifts as images load; the post page
  shows the whole photo. Also offered: `full`.
- **Front page signature, the edge to edge grid:** the site name small in
  the header, then the grid and nothing else above the fold.
- **Posts:** the photo first, as wide as the viewport allows within its
  aspect ratio (no crop) and at most 90vh tall, caption and text below at the `line_length` measure
  (Pellicola's default `narrow`);
  galleries as a vertical sequence, not a carousel.
- **Header style:** `minimal` (name and a `<details><summary>Menu</summary>` disclosure holding
  the navigation, which works with scripts off; default), `plain`. No sidebar.
- **Palettes:**
  - *Camera oscura* (darkroom; Pellicola's `[defaults]` sets this palette,
    and `line_length = "narrow"`; its scheme default is `device` like every
    theme, so a reader on a light device sees the light mode until the owner
    fixes `dark` or the reader picks it): dark page
    `oklch(0.19 0.005 260)`, text `oklch(0.90 0.005 260)`, accent
    `oklch(0.82 0.06 85)`; light page `oklch(0.97 0.003 260)`, text
    `oklch(0.24 0.005 260)`, accent `oklch(0.45 0.08 80)`.
  - *Baritata* (baryta paper, warm white): light page
    `oklch(0.975 0.008 85)`, text `oklch(0.26 0.01 70)`, accent
    `oklch(0.45 0.06 60)`; dark page `oklch(0.20 0.008 70)`, text
    `oklch(0.91 0.008 85)`, accent `oklch(0.80 0.06 70)`.
  - *Ardesia* (slate): light page `oklch(0.96 0.008 240)`, text
    `oklch(0.24 0.02 250)`, accent `oklch(0.47 0.09 220)`; dark page
    `oklch(0.21 0.008 250)`, text `oklch(0.91 0.01 240)`, accent
    `oklch(0.80 0.07 220)`.
- **Neutral surfaces:** palettes keep chroma under 0.01 on page and surface,
  so the frame never tints a photograph's perceived colour.

### Manuale: a project's manual

*For open source project and documentation sites: a project front page, docs
read in order, code first, news.* A manuale is a handbook. Three facts
below changed when it was built (the block's `tabindex`, the news pager and
where "On this page" sits on a phone): see "Part (m), last third".

- **Type:** headings and body Public Sans, code **JetBrains Mono**
  (`font_code = "jetbrains-mono"` in Manuale's `theme.toml`), density
  `regular` by default (line height 1.6). One family for text and one for
  code, so the two family cap holds with the web monospace loaded: Public
  Sans roman and italic and JetBrains Mono roman are 34, 36 and 93 KB, 163 KB
  in all, Cronaca's load, declared as Manuale's `font_budget_kb` with the
  reason "a web code face for a code first theme", since it is over 120.
  **Inter was considered and refused.** Its SIL OFL 1.1 licence is allowed,
  but the budget counts the body roman and italic plus the web code face
  against the 250 KB cap and forbids local subsetting, and Inter 4.1's
  shipped WOFF2 (`web/Inter-Regular.woff2`, 111,268 bytes, and
  `web/Inter-Italic.woff2`, 117,700 bytes, measured 2026-12-14; the variable
  files are 352,240 and 387,976 bytes) come to 112 and 118 KB, so with
  JetBrains Mono's 93 KB the theme would load 323 KB. The stock theme's
  `static/fonts/inter/` files do not help: they are per script subsets of
  the variable roman as Google Fonts served them, with no italic, and a base
  theme takes upstream files as shipped.
- **Post list `cards` (default):** the shared teaser on a `--surface` card,
  title, summary and byline, as "Settings schema" describes `cards`; with
  `featured_images` `off` (Manuale's default) the cards carry no image. Also
  offered: `dense`, `titles`. No other theme defaults to `cards`.
- **Front page signature, the project landing:** in order, each block left
  out when its source is empty, never an empty box:
  1. the site's name large (`h1`) with its slogan under it;
  2. the first two links of the site's main menu as buttons, the first
     filled with the accent (`--on-accent` text) and the second outlined in
     the accent, side by side and wrapping onto two rows when they do not
     fit; one link gives one button;
  3. a "Documentation" grid (`h2`, then a list of cards in
     `repeat(auto-fill, minmax(min(100%, 16rem), 1fr))`): one card per top
     level entry of the site's `docs` menu, its title as the link and the
     linked item's summary under it (no summary, no line);
  4. the latest posts (`h2` "News") in the chosen `post_list`, paged.
- **Docs pages** (an item the `docs` menu links to, however the reader
  came to it; markup is BG46b's, built as three tiles Manuale places
  through its `[[tiles]]`, see "Part (m), second third"):
  - a navigation sidebar, `<nav>` labelled "Documentation", holding the
    `docs` menu as a nested list, the current page's link carrying
    `aria-current="page"` and every ancestor of it open (a `<details open>`
    per entry with children, so the tree works with scripts off);
  - an "On this page" contents list built from the body's `h2` and `h3`
    (each heading without an `id` gets one the server derives from its
    words, `#getting-started`, added after the sanitizer; an `id` the
    heading has is kept), shown only when the page has at least three of them: at
    the inline end from 75rem, and below that as a closed `<details>` with
    the summary "On this page" above the body;
  - previous and next links at the end of the body, in the `docs` menu's
    depth first order, each naming its page ("Previous: Install"), left out
    at either end.
- **Code:** blocks on `--surface-code` with a 1px `--border`, horizontal
  scroll inside the block only (never the page), and the same keyboard rule
  as Cronaca's overflowing blocks (`tabindex="0"`, `role="region"` and an
  `aria-label` from the locale strings naming the block by its language,
  "Rust code", or "Code" when it names none; the server adds these to every
  block, since it cannot know which will overflow);
  `tab-size: 4`; tokens in the palette's classed token colours ("Code token
  colours"), so highlighting follows the mode and never carries meaning
  alone. Inline code on the tinted `--surface-code` with 0.1em padding.
- **Header styles:** `compact` (default: the name at the inline start, the
  navigation and the language switcher at the inline end, one row that
  wraps; sticky only from 64rem, where the row has a fixed height and the
  navigation scrolls inside it rather than wrapping, and `scroll-padding-top`
  on the root equals that height so an anchor lands below it; under 64rem it
  wraps freely and is not sticky), `plain` (name and
  navigation on the page colour, not sticky).
- **Sidebar:** `left` (default, "Before the text": the docs tree), `right`
  ("After the text"), `none` (the tree moves into a closed `<details>`
  "Documentation" above the body). Pages outside the docs show no tree and
  their text takes the whole content width, whichever value is set. The
  `docs` menu is the owner's: they add links to a menu named `docs` in the
  menu screen; Manuale places the three docs tiles naming it the first time
  a site uses the theme (BG46b), and with no `docs` links the front page's
  grid, the tree and the previous and next links are left out.
- **Featured images:** `on` or `off`, default `off`.
- **Bilingual:** every label ("Documentation", "On this page", "Previous",
  "Next", "News") comes from the locale strings; the language switcher sits
  in the header on every width; navigation has no fixed widths, so long
  Italian labels ("Documentazione", "In questa pagina") wrap rather than
  overflow at 320 pixels.
- **Palettes:**
  - *Lavagna* (slate, the default): light page `oklch(0.985 0.004 240)`,
    text `oklch(0.23 0.02 250)`, accent `oklch(0.48 0.10 200)` (teal); dark
    page `oklch(0.20 0.015 250)`, text `oklch(0.93 0.008 240)`, accent
    `oklch(0.80 0.09 195)`.
  - *Quaderno* (exercise book): light page `oklch(0.98 0.008 95)`, text
    `oklch(0.25 0.02 265)`, accent `oklch(0.47 0.12 300)`; dark page
    `oklch(0.20 0.015 265)`, text `oklch(0.93 0.01 95)`, accent
    `oklch(0.80 0.09 300)`.
  - *Officina* (workshop): light page `oklch(0.975 0.006 70)`, text
    `oklch(0.24 0.012 60)`, accent `oklch(0.50 0.12 60)`; dark page
    `oklch(0.20 0.01 60)`, text `oklch(0.93 0.008 70)`, accent
    `oklch(0.80 0.11 75)`.

  Every other token is derived by this section's rules; a value that fails
  part (d)'s checks moves in BG46c, never the check.
- **Distinct from Cronaca at a glance:** the two share faces, so layout
  tells them apart: Manuale opens on the project's name and buttons over a
  grid of docs cards, Cronaca on a two column dense index with a solid
  masthead; Manuale's docs pages keep a navigation tree beside the text,
  which no other theme has.

### How the seven stay distinct at a glance

| | Bolina | Pietra | Cronaca | Foglio | Rivista | Pellicola | Manuale |
|---|---|---|---|---|---|---|---|
| First thing seen | position strip | a whole story | two column index | title list by year | lead story | photo grid | project name over a docs grid |
| Images on the list | small square | one lead photo | none | none | per item | everything | none by default |
| Faces | Atkinson + Literata | Fraunces + Source Serif | Public Sans + JetBrains Mono | system serif | Newsreader + Public Sans | Public Sans | Public Sans + JetBrains Mono (Cronaca's faces, told apart by layout) |
| Default density | regular | airy | compact | regular | regular | regular | regular |
| Colour temperature | cool sea | warm stone | neutral | paper | bright, red accent (Edicola) | neutral grey | cool slate, teal accent |

## Tests and CI for later parts

Each guard below is proved by breaking it once in its part (the guard's
assertion is shown failing in the pull request, then restored).

| Part | Guard (broken on purpose once) |
|---|---|
| (b) | A value outside bounds is refused on write; a stored out of bounds value reads as the default (validation on read). An unknown key in the settings JSON is refused on write; on read it is ignored and logged once. |
| (b) | A site with no `theme_settings.*` row renders the theme's defaults even when the default tenant has a row (no default tenant fallback). |
| (b) | `theme_default` outside `themes_offered` plus `themes_extra` is refused on write and rendered as `theme_network_default` on read; an uninstalled theme likewise. |
| (b) | `themes_extra` written by a site role is refused (the key is outside the site role allowlist constant); written by a network administrator, accepted. |
| (b) | An `extra_only` theme is refused on write and never listed for a site whose `themes_extra` does not name it, with `themes_offered` missing. |
| (b) | `base` cycle refused; depth over 3 refused; unknown base refuses the child; `base = "../x"` refused without a path join. |
| (b) | Site isolation: site A's settings never render on site B, by host, in one process, through the per tenant theme map, run with the page and edge caches on. Part (b) does not wait for hosted tenancy's cache work: any in-process page or render cache a themed page passes through is keyed by tenant id (part (b) adds the tenant to the key where it is missing), and when `TENANT_RESOLUTION_METHOD=header` the edge cache layer adds `Vary` on the tenant header, so a cache hit never serves one site's theme on another's request. |
| (b) | A site's save bumps the whole kind `Themes` generation: another server renders it without a restart (it rebuilds its whole map from the theme keys); withdrawing `theme_network_default` from `themes_offered` renders `stock` on every site that relied on it. |
| (c) | CSS injection property test (above); HTML injection through alt text renders escaped. |
| (c) | Stylesheet cache key: a request for site B's hash on site A's host gets A's sheet with `private, max-age=300` and inserts nothing; a malformed hash is 404; no response on the route sets a cookie; a stale hash after a kernel change is never `immutable`. |
| (d) | Accent adjustment: for 24 hue inputs and every palette, the adjusted accent meets 4.5:1 and 3:1 against every surface in both modes; a deliberately unreachable input falls back to the palette accent. |
| (d) | Colour vision (Machado 2009, severity 1.0, linear RGB, plus Brettel 1997 tritanopia and achromatopsia) and the dark mode floors (L ≥ 0.18, text L ≤ 0.95, 7:1 to 15:1, APCA Lc ≥ 75). |
| (d) | The reader control: no flash of the wrong scheme (with a stored choice the first paint already has that `data-scheme`; with none, no attribute and the owner's or device scheme), and with scripts off the control stays hidden. |
| (d) | Owner scheme against reader choice (none stored, light, dark, device) and device mode (3 × 4 × 2): "Device" follows the device even on a site fixed to the other mode, and with none stored the page follows the owner's setting; every colour property `base.css` reads (every `var(--x)` except `--radius*`, `--shadow*`, `--transition*`) is set by every palette in both modes, and every pair it draws meets its threshold. |
| (e) | The licence check script fails on each fixture; the two family cap is refused on write. |
| (e) | `static/fonts/metrics.toml` matches the font files it describes (the test recomputes the overrides from each file). |
| (j) | Upload ownership: a deleted media item, an SVG, an oversized image, another person's unpublished media and a media item of another site (by id guess and by replay) are each refused; a dark mode without a dark logo renders the name as text. |
| (j) | Serving: an unreferenced `Permanent` file stays 404 to anonymous; the current logo is 200 on its own site's host and 404 on another site's host; a replaced logo stops being served. |
| (k) | The customise screen: every control reachable and operable by keyboard, no control change announces anything except through the one status region, which speaks only for an adjusted accent, own colours moved or refused, a code font switch, and Save, Discard or Reset, axe clean. |
| (l) | The frame override stays on one route; the preview stylesheet is never public (anonymous gets 403), never cached (`no-store`), never in the memory cache. |
| (l) | `?path=/user/tokens`, `/admin`, `//x` and `/_theme/preview.css` are each refused by the preview route. |

**The `Theme accessibility` CI job (part (f)),** Playwright in
`tests/theme-a11y/` (Node, like `tests/admin-a11y/`), against a server seeded
with the demo content, for every theme, every palette, light and dark:

- axe with the `wcag2a`, `wcag2aa`, `wcag21a`, `wcag21aa`, `wcag22aa` tags,
  zero violations, on the front page, a post with images and a deep comment
  thread, a code heavy post, a category page, search, login and register;
- reflow at 320 by 256 CSS pixels (no horizontal scroll of the page, WCAG
  1.4.10);
- text spacing (WCAG 1.4.12 bookmarklet values injected: no clipped text);
- focus: tab through, every focus visible, never covered by a sticky header;
- forced colours (`forcedColors: 'active'`): controls and focus still
  visible, no information lost;
- reduced motion: no transition or animation longer than 0.01s;
- off origin requests: the run records every request; any host other than the
  server fails the job;
- structure: one `h1`, landmarks, skip link first, comment lists nested,
  `lang` and `dir` present, no caption repeated as alt, no text box over an
  image;
- large print: at 200% text size (`--text-scale` 1.25 and browser zoom 160%),
  no overlap and no clipped text.

**Performance budget (part (f)):** per theme, stylesheets at most 30 KB gzip
(`base.css`, the theme sheet and the site sheet together); web fonts at most
120 KB or the declared budget; cumulative layout shift at most 0.01 measured
normally **and** with every font request delayed 3 seconds (route
interception), on the front page and a post. The compiled per site sheet is
at most 4 KB gzip (8 KB raw) and compiles in under 5 ms. The `Theme accessibility` job is
in jobs by theme and part ("The parts of a theme's checks", below), each under the existing 30 minute job limit,
and fails a page that takes over 30 s of checks.

**Demo content (part (f)):** a seed command (`trovato generate --demo
themes`) with five sites: three mirroring the reference readers, and two for
  the themes they do not cover (a photography site with 24 photo posts in
  landscape, portrait and square; a magazine with three authors, four
  categories and one sticky lead). Each theme's gallery screenshots use the site its
  signature is for. Foglio uses the family journal, which therefore has more
  than 30 posts dated across at least three years. The accessibility pages
  are that site's pages plus the kernel news site's code heavy post and the
  family journal's six deep thread, rendered in the theme under test. The three reference
  sites are a log with places,
conditions and wide photos; a family journal with two authors, avatars, long
stories and a family comment thread six deep; a kernel news site with code,
quoted mail three levels deep, a diff and a 40 comment thread. Photos are
original or CC0, stored with their source in `assets/demo/SOURCES.md`.

## Part (a): what this run built

- `static/css/base.css`: the kernel component sheet, now holding the comment,
  pager, gather chrome and list, empty state, form input, login card and
  account page rules, the page layout's main column and sidebar, the menu's
  closed state, the body field label rule and the search box layout, plus
  the classes replacing inline styles, all through
  custom properties declared in its `:root` with today's values. The bare
  `a { text-decoration: none }` and its `a:hover` underline are gone from it.
- `static/css/theme.css`: only the stock look and its font import.
- `templates/base.html`: `theme.css` linked only when `theme_name()` is
  `stock`.
- `crates/kernel/src/theme/engine.rs`: the `theme_name()` Tera function, the
  stock template set answering `stock` and each theme's set its machine name.
- Public user templates and `comments.html`: no `style=` attribute left;
  script toggled `display: none` is the `hidden` attribute; the indent is
  `comment--depth-N` (capped at 6, `comment--deep` beyond).
- `static/js/passkey-login.js`, `passkeys.js`, `account-recover.js`: set
  `hidden` (and a class for the created method buttons) instead of inline
  styles.
- Tests: the inline style guard (and its self test), the script guard, the
  depth class render test, the stock only `theme.css` link test, and the
  guard that the page layout and menu state rules sit in `base.css`.
- Contact sheet with the pixel diff results: `docs/images/bg27a/contact-sheet.png`.

## Part (b): what this run built

**Facts rechecked on `origin/main` at `d22d9158` (2026-12-03).** Unchanged
from the list above except: hosted tenancy part 2 (BG4d, PR 429) landed, so
`crate::tenant_scope` now scopes every `host` mode request to its site, and
the theme scope layer (`middleware::scope_theme`) runs inside
`resolve_tenant`, so it reads the request's content scope (`tenant_scope`)
there: the site in `host` mode, the default tenant otherwise. It does not
read `TenantContext`, which `header` mode fills from a request header the
edge cache does not vary on. Site roles (BG4i) are still not merged, so no route lets a
site role write a key; `SiteConfig::get_for_tenant` still falls back to the
default tenant; `CacheKind::Themes` already existed and is the one bumped.

- `crates/kernel/src/theme/settings.rs`: the kernel schema. Closed enums for
  `scheme`, `line_length`, `density`, `sidebar`, `header_style`, `post_list`,
  `featured_images` and the fonts; `text_size` as six fixed steps;
  `ThemeSettings::validate` (strict, `deny_unknown_fields`) and
  `ThemeSettings::read` (per field, unknown keys ignored, each issue logged
  once at `warn`); the stored envelope `{ "v": 1, "values": {…} }`.
- **Fonts, provisionally.** The font table holds provisional upper estimates
  of each face's roman and italic WOFF2 size, so the budget check works now;
  part (e) ships the files, measures them and replaces the numbers. The two
  family cap counts the theme's web `font_code` when it has one (parsed from
  `theme.toml` here), so a heading and body pair that with the code face
  would load three web families is refused on write; with only the two
  owner fields and no web code face the cap cannot be exceeded.
- `theme.toml`: `for`, `base`, `extra_only`, `font_budget_kb` (at most 250,
  with `font_budget_reason` when over 120), `font_code`, `[options]`,
  `[defaults]`, `[[palettes]]` (id and name only; the token sets are part
  (d)'s). A value outside the kernel enum or an invented option does not
  parse, and the theme is skipped with a warning as before; more than three
  structural values, a default outside its own list, or a bad `base` refuses
  the theme with its reason, listed on the appearance screen.
- `crates/kernel/src/theme/registry.rs`: `base` resolved through
  `discover()`'s list only; cycles, depth over 3, an unknown, malformed or
  refused base refuse the child; a child narrows options, adds palettes and
  changes defaults and may not add an option. Templates and static files
  fall back along the chain to stock.
- `crates/kernel/src/theme/choice.rs`: the per tenant theme map, the three
  step resolution, the whole map rebuild, and `choice::write`, the one write
  path with every check above (site role allowlist, network only keys only on
  the default tenant, `theme_css.*` refused, offered and installed themes,
  `extra_only`, settings validation). `SiteConfig::get_own_for_tenant` and
  the allowlist constants `SITE_ROLE_KEYS` and `SITE_ROLE_KEY_PREFIXES`.
- The engine's render scope carries the site the request's content is
  scoped to (`tenant_scope`, set in `host` mode), or the default tenant; it
  is never taken from the `header` mode tenant header, which the edge cache
  does not vary on. Outside any scope the stock theme renders with stock
  defaults. Every `site_config` write to a theme key, through any path (the
  site config model, a config import), bumps `Themes` as well as
  `SiteConfig`. The password reset and admin
  welcome mails, which are spawned after the response, carry the request's
  site into their task.
- **Not built here:** a per site theme in `header` mode (a `header` mode
  page renders the default tenant's theme, as its content is the default
  tenant's; no in-process page or render cache exists for a themed page to
  pass through, so none needed a tenant in its key); no route or screen writes a
  site's theme keys yet (the customise screen is part (k), site roles BG4i).

## Part (c): what this run built

**Facts rechecked on `origin/main` at `f9d349a9` (2026-12-04).** As the task
stated: `theme/settings.rs` holds the closed schema with
`ThemeSettings::validate` and `ThemeSettings::read`; `theme/choice.rs` holds
the per tenant map, its whole rebuild on a `Themes` bump and `choice::write`,
which already refused `theme_css.*`; `asset_version()` appends the kernel
version; `theme.css` and theme static files were linked with no version;
`build_asset_manifest` and `register_asset_url_function` in
`routes/static_files.rs` had no caller outside their tests (still true of
both; the hashing they share, now `content_hashes`, is what `theme_asset()`
uses). Nothing had changed since part (b).

- `crates/kernel/src/theme/compile.rs`: the compiler and its `COMPILER`
  constant (1). The typed value functions: `TextSize::css()`
  (`--text-scale`, 1 to 1.25), `LineLength::measure()` giving a `Measure`
  whose `css()` is `45ch`, `62ch` or `75ch` (`--measure`),
  `Density::spacing()` giving a `Spacing` of body line height and gap
  multiplier (`--leading` and `--space-scale`: 1.7 and 1.25, 1.6 and 1, 1.55
  and 0.75), and `FontId::stack()` (`--font-heading`, `--font-body`), a
  `&'static str` system stack; `--font-code` is the `ui-monospace` stack.
  `format!` is used on integers only; the font stacks are the only strings,
  and they are the kernel's.
- **The extension point part (d) fills.** `compile()` writes one `:root`
  rule from `root_declarations()`, where part (d) adds the `var()` and
  `color-mix()` aliases of the palette tokens, then whatever
  `scheme_blocks()` returns, which is nothing now. `RULE_COUNT` is 1 and a
  test asserts it, so part (d) raises it on purpose. A part (c) sheet has no
  colour, no `@media`, no `color-mix()` and no `--on-accent`; another test
  says so.
- **Size and speed.** The default sheet is 390 bytes raw, 222 gzip; the
  largest of all 4,374 combinations of the compiled settings is 397 bytes,
  and the slowest compile 23 microseconds in a debug build.
- **Web faces compile to their system fallback** (a serif face to the serif
  stack, a sans face to the sans stack) until part (e) bundles the files and
  adds `@font-face`.
- **No visible change.** `static/css/base.css` declares the seven properties
  in its `:root` with the values the kernel defaults compile to (a test holds
  the two together), and no rule in it reads them, so a page with no saved
  settings, the stock theme included, looks the same; the parts that build
  themes read them. Body line height in `base.css` stays 1.5 while
  `--leading` says 1.6 for that reason.
- `crates/kernel/src/theme/choice.rs`: a `theme_settings.<machine name>`
  write stores, in the same transaction, `theme_css.<machine name>` =
  `{ "sha256", "compiler", "settings_rev" }`, the revision one more than the
  stored one. `store_recompiled` is the compare and swap: it writes only where
  the stored `settings_rev` is the one compiled and the stored `compiler` is
  at most its own, and changes nothing when the row already holds the same
  value. With no row (settings saved before this part) it inserts one at
  revision 0, which any later save's revision 1 replaces and no recompile at
  0 can then overwrite. The theme map reads the `theme_css.*` rows in its
  one query, `theme_css.*` is a theme key (a write through any path rebuilds
  the map), and each site's entry carries its `SheetRef`: the hash, the
  revision, and whether the row needs storing. No per tenant generation was
  added.
- **Changed from the design: which hash the map carries.** The design has
  the map carry the stored hash and repair it when a request finds the
  recompile hashes differently. The map carries the hash of this binary's
  own compilation of the settings it holds, always, and takes only the
  revision from the stored row; a row that does not hold that hash from this
  compiler (another compiler wrote it, settings were saved with no row, or a
  config import wrote an old row back beside other settings) is marked and
  brought up to date by the compare and swap on the first request for the
  sheet. The stored hash alone could not be trusted: an import that wrote
  `theme_css.*` back beside different settings left pages linking, and the
  memory cache serving as `immutable`, the old sheet. It costs one compile,
  a few microseconds, per site per map rebuild, and still reads no row per
  render. So no page links a hash this binary serves only as `private`, and
  during a hand-over each binary links the hash it serves as `immutable`.
  The repair is requested on the first request for the current sheet
  whether or not its bytes are already in the memory cache, once per site
  per map (a failed store is tried again by a later request), and a store
  does not rebuild the map, since the map already links the stored hash. A
  linked hash that is not what this binary compiles, which the map no
  longer produces, is served `private` and stores nothing.
- `crates/kernel/src/theme/sheet.rs`: the memory cache, `(tenant_id,
  sha256)` to bytes, least recently used out past 4,096 entries. Bytes are
  inserted only under the hash computed from them and their own site, so an
  entry never answers for another site or other bytes, and a save touches
  no entry. `answer()` decides the response: the current hash `public,
  max-age=31536000, immutable`; anything else the site's current sheet with
  `private, max-age=300`, cached only under its own hash.
- `crates/kernel/src/routes/theme_sheet.rs`: `GET /_theme/{name}`, mounted
  with the static router, so `main.rs` and the test app both have it. The
  site is the request's render scope (its `tenant_scope` in `host` mode, the
  default tenant otherwise), the same one `base.html` links for. A name not
  matching `^[0-9a-f]{64}\.css$` is 404; `/_theme/` with no name is the
  trailing slash redirect, never a sheet. The handler never touches the
  session, and the session index layer skips `/_theme/` as it skips probes,
  so a session that has just signed in is not registered on a stylesheet
  request. Should a layer still add `Set-Cookie` (the session layer clearing
  an unknown session cookie does), the response extension
  `CacheControlIfSetsCookie` makes the edge cache layer send `private,
  max-age=300`. `_theme` is in the reserved path list, and `/_theme/` is
  exempt like `/static/` from redirects, maintenance mode, the installation
  check, the required action gate and language prefixes (`/_theme` itself
  and paths under `/_theme/`, not a path such as `/_themes` that only
  begins with the same letters), and is counted in
  the rate limiter's static bucket.
- `templates/base.html`: after `base.css` (and `theme.css` for the stock
  theme, now with `?v={{ asset_version() }}`), `theme_stylesheets()` links
  each theme's own `static/css/<machine name>.css` along the `base` chain,
  farthest base first, where the file exists; then `site_stylesheet()` links
  `/_theme/<sha256>.css`. Both are Tera functions the engine registers:
  `theme_stylesheets()` per theme's template set, computed at start (empty
  for stock), and `site_stylesheet()` reading the shared theme map for the
  render's site (empty with no site in scope and on `/admin`). No inline
  style or script was added. A theme that replaces `base.html` links what it
  wants, as before. Since B538 the stock `base.html` links
  `site_stylesheets()` (`theme::engine::site_stylesheets`), by part:
  `base`, `theme_css` (stock only), `chain` and `site`, the same URLs in
  the same order and the same bytes around them as before. The page builder
  canvas links the same sheets as one list for the site's front end,
  `canvas_stylesheets()`, with `page-builder.css` after it.
  `theme_stylesheets()` and `site_stylesheet()` remain for a theme's own
  `base.html`; the canvas does not follow such a template, only the
  sheets of the theme's chain.
- `theme_asset(path=…)`: `/static/themes/<machine name>/<path>?v=<hash>`,
  the first 16 hex characters of the content hash of the file that URL
  serves, computed at start along the theme's chain with `content_hashes`
  (the hashing `build_asset_manifest` now shares, without its renamed file
  names), so no versioned URL ever 404s. A path the theme's chain does not
  have (a stock file it falls back to) is versioned by the install's version
  (the kernel's version number before BG30q); a
  path with `..` anywhere, an empty or `.` segment, a leading `/` or a
  character outside letters, digits, `.`, `_`, `-` and `/` is a render
  error, so `theme_asset` takes only a path the static route serves. The stock template set has no theme
  static files, so there it is an error too.
- Tests: the compiler's unit tests (typed values, every combination under
  5 ms and 8 KB, a pure function of the typed values, the defaults equal to
  `base.css`'s, one rule and no colour, the file name pattern), the CSS
  injection property test (4,096 cases of arbitrary JSON with `}`, `;`,
  `</style>`, `url(`, `@import`, `\`, NUL, newlines and Unicode escapes:
  refused, or only `[a-z0-9#%.,()\-:;{}\s]` besides the font stacks, one
  rule, byte for byte the compilation of the validated settings and of the
  compiled fields alone), the cache and serving decision tests, the map's
  hash choice, and `crates/kernel/tests/theme_sheet_test.rs` end to end in
  `host` mode with the `bg27c_themes` fixtures (`mast`, and `keel` based on
  it).
- **Not built here:** palettes, accent, contrast and the scheme blocks
  (part (d)); web fonts (part (e)); uploads and the alt text escaping guard
  (part (j), where alt text lives on media items); the customise screen and
  preview (parts (k) and (l)).

## Part (d), first half: what this run built

**Facts rechecked on `origin/main` at `21912ea9` (2026-12-09).** As listed
for part (c): `Palette` held an id and a name, `ThemeSettings.accent` an
`#rrggbb` or `None`, `compile.rs` had `RULE_COUNT` 1, `COMPILER` 1 and an
empty `scheme_blocks`, and the kernel had no colour math. No shipped theme
declares a palette; only the `bg27b_themes` fixtures and unit test
manifests do.

- `crates/kernel/src/theme/colour.rs`: `Oklch` and `Oklab`, conversions
  to and from linear sRGB (Ottosson's matrices), gamut check and chroma
  reduction (`fit_gamut`, lightness and hue kept), WCAG 2 relative
  luminance and contrast, APCA Lc (APCA W3 0.0.98G-4g, the SA98G
  constants), OKLab distance, and `Vision`: typical, protanopia,
  deuteranopia and tritanopia (Machado, Oliveira and Fernandes 2009,
  severity 1.0, on linear RGB), tritanopia (Brettel, Viénot and Mollon
  1997, folded into linear RGB from DaltonLens-Python's model, whose output
  the tests check against) and achromatopsia (luminance only). Each matrix
  is a constant with its source.
- **Token format.** Each `[[palettes]]` table holds `light` and `dark`
  tables (`light = { page = "oklch(0.985 0.005 230)", … }`, or
  `[palettes.light]`, the same TOML) with all fifteen tokens: `page`,
  `surface`, `surface-quote`, `surface-code`, `surface-header`, `text`,
  `text-muted`, `text-faint`, `border`, `accent`, `ok`, `warn`, `error`,
  `diff-add`, `diff-del`. A value is `oklch(L C H)` in plain decimals, `L` 0
  to 1, `C` 0 to 0.4, `H` 0 to 360, parsed into numbers at discovery; the
  string goes no further, so nothing written in a manifest can reach a
  stylesheet.
- `crates/kernel/src/theme/palette.rs`: `Tokens`, `Palette` (moved from
  `settings.rs`, which re-exports it) and the rules, checked at discovery
  in both modes for a child's palettes and its base's alike. The theme is
  refused, with the palette, the mode, the rule and the numbers, when a
  palette lacks a token set or a token, writes a value any other way, or
  has: a token outside the sRGB gamut (added here, since contrast of a
  colour no screen shows means nothing); a light surface, `--surface-header`
  included, under relative luminance 0.5, or a dark one over 0.05; in dark
  mode `--page` lightness under 0.18, `--text` lightness over 0.95, body
  text on `--page` or `--surface` outside 7:1 to 15:1 or under APCA |Lc| 75;
  in any vision body text under 7:1 on `--page`, `--surface` or either diff
  tint, muted or faint text under 4.5:1 on `--page` or `--surface`, or
  `--ok` and `--error`, or `--diff-add` and `--diff-del`, closer than OKLab
  distance 0.08; or its own accent failing an accent rule.
- `crates/kernel/src/theme/accent.rs`: `adjust(palette, accent)`, a pure
  function giving per mode the accent as `Oklch`, `--on-accent` (`--text`
  or `--page`, whichever has more contrast on the fill, at least 4.5:1),
  whether it differs from the owner's colour, and a fallback reason. It
  moves OKLCH lightness only, in steps of 0.001 outwards from the owner's
  to the first lightness at which the accent reaches 4.5:1 on every surface
  of the mode (so UI parts their 3:1) and `--on-accent` 4.5:1 on it, in
  every vision, then halves the last step ten times towards the owner's,
  so it lands within about a millionth of the nearest passing lightness;
  with none, the palette's own accent and the reason. Under the polarity
  rule black on a light palette and white on a dark one always pass, so an
  owner's colour is always reachable on a palette discovery accepts; the
  fallback covers a palette built some other way.
- **Stored and derived.** `ThemeSettings` stores the owner's accent as
  chosen (`#rrggbb`, or empty for the palette's own) and nothing derived;
  the adjusted accents are computed from the palette and that input
  wherever they are needed (the compiler, the customise screen). This
  replaces the earlier "returns the value to store (part (d) adds the
  adjusted accent)"; `ThemeSettings::validate` and `choice::write` are
  unchanged, since adjustment never refuses.
- **Speed.** In a release build on the Mac Studio, `adjust` takes 82
  microseconds on average over the 24 hue inputs and the three fixture
  palettes, 369 at the slowest, and 230 when one mode tries every
  lightness and falls back; checking a palette takes about 8. So the
  second half can call it once per site per theme map rebuild without a
  cache; nothing calls it yet.
- **Fixtures.** `bg27b_themes/harbour` declares `bonaccia` (cool, a blue
  accent) and `burrasca` (warm, a brick accent), and `cove` adds `secca`
  (green), each passing every rule; the unit tests read their palettes from
  those files. Body text APCA Lc on `--page`: 99.4, 99.0, 98.9 in light
  mode and -89.6, -87.6, -89.7 in dark.
- **Not built here (the second half, BG27db):** compiling the tokens and
  the adjusted accent into the per site sheet (the `:root` aliases of the
  component properties and the scheme blocks), raising `RULE_COUNT` and
  `COMPILER`, the `base.css` replacements (`--control-border`,
  `--button-secondary`, the focus ring, `--gradient-hero`), `scheme.js`,
  the reader control and `data-scheme-default`. Until then no page or
  stylesheet changes.

## Part (d), second half: what this run built

**Facts rechecked on `origin/main` at `b326bafb` (2026-12-10).** As the
first half left them: `compile(&ThemeSettings)` wrote one `:root` rule,
`RULE_COUNT` 1, `COMPILER` 1, `accent::adjust` and `Palette` as described
above, no caller of either outside their tests. `base.css` also reads
`--white` (the lightbox, with a white fallback) and `--primary-darker` (the
primary button's hover, falling back to `--gray-900`), neither declared in
its `:root`; both are colours a palette must set, so the sheet sets them.

- **The compiler takes the palette.** `compile(settings, palette)`, where
  `palette` is a `SheetPalette`: the theme's palette the settings chose
  (`ThemeSchema::palette`) with the owner's accent adjusted to it
  (`accent::adjust`), `None` for a theme without palettes, whose sheet is
  byte for byte the part (c) sheet (one rule, no colour, whatever scheme or
  accent is stored). The adjustment is most of the cost, so the theme map
  keeps it (`SiteTheme::palette`): a rebuild (`build_map_reusing`, which
  every save runs while holding `ThemeEngine::lock_applying`) reuses a
  site's from the map before when its palette and accent are unchanged, and
  sites with the same theme, palette and accent share one; the sheet route
  reuses the map's. Colours are written by `Oklch::css()` with every number
  exact (`format!` on `f64`), so an adjusted accent at 4.5:1 stays on its
  side of the threshold. A token keeps four decimal places when it is read
  (`Oklch::parse`), however many a theme writes, so every check runs on the
  colour the sheet holds and the longest palette sheet, every token at four
  places and the accent at full precision, is 6,136 bytes.
- **What a palette sheet holds.** `:root`: the part (c) settings, then the
  colours of the mode it shows (its `color-scheme`, the fifteen tokens with
  `--accent` the owner's adjusted accent, `--on-accent` and `--on-danger`,
  each `var(--text)` or `var(--page)`, whichever has more contrast), then
  the component aliases of "Colour and contrast", declared once. Only the
  tokens and the derived values repeat per mode.
- **Selectors** (kernel `&'static str`, so the injection test's character
  set gained nothing: OKLCH and `color-mix()` are written in it already, and
  `[`, `]`, `=` and `@` only ever come from these constants). Following the
  device: `:root` light with `color-scheme: light dark`; `@media
  (prefers-color-scheme: dark) { :root:not([data-scheme=light]) }` dark;
  `:root[data-scheme=dark]` dark; `:root[data-scheme=light]` only
  `color-scheme: light` (its tokens are already on `:root`). A fixed scheme:
  `:root` that mode; `:root[data-scheme=<other>]` the other; `@media
  (prefers-color-scheme: light) { :root[data-scheme=device] }` light and the
  same for dark. Light on a fixed light `:root` needs no
  `:root[data-scheme=light]` rule: `:root` already says `color-scheme:
  light`. So every palette sheet has four rules, `RULE_COUNT` is 4, and
  `COMPILER` is 2, so `store_recompiled` repairs every stored hash.
- **Changed from the design.** `--primary-50` (the pager link's hover fill,
  with accent text on it) is `--page`, not the surface with accent mixed in:
  the adjusted accent is only just 4.5:1 on the surfaces, so any accent in
  the fill takes the pair under. `--primary-light` is the mix, since
  `base.css` now reads it only for the default of `--focus-ring`, which the
  sheet sets to the accent. `--primary-darker` is the accent (a primary
  button keeps its fill on hover).
- **`base.css`** gained, in its `:root`, each defaulting to the property
  its rule read before, so stock (whose `theme.css` sets `--gray-200`,
  `--gray-300`, `--gray-900` and `--primary-light`) and any theme without
  palettes draw exactly as before: `--control-border` (text input, select
  and textarea borders, `var(--gray-200)`), `--button-secondary`
  (`.button--secondary`, `.btn--secondary:hover`, `var(--gray-200)`),
  `--button-secondary-hover` (`.button--secondary:hover`,
  `var(--gray-300)`: one property for both would have changed stock's
  hover), `--focus-ring` (the input focus shadow, `var(--primary-light)`),
  `--on-danger` (`.button--danger` text, `var(--on-primary)`), `--skip-link`
  (`var(--gray-900)`) and `--hero-fill` (the hero lens behind its image,
  `var(--gray-900)`), and `--button-hover-opacity` (`.btn:hover` and the
  login button's hover, `0.9`). A palette sheet sets them to `--text-faint`, the text
  mixed into the surface at 8% and 14%, the accent, `--text` or `--page`,
  the accent again (the skip link's text is `--on-primary`, so the accent
  fill keeps it at 4.5:1), a fixed dark `oklch(0.21 0.03 265)`, since the
  hero's text is always white on a black scrim, and `1`: a hovered primary
  button faded to 0.9 over the page takes an accent that is only just
  4.5:1 under it (4.44:1 for one of the 24 hue inputs), and its lift and
  glow still mark the hover.
- **Changed from the design: the skip link.** The design points it at
  `--gradient-hero` and `--on-hero`, but stock's `--gradient-hero` is an
  indigo gradient while its skip link is solid `--gray-900`, so that would
  have changed stock; it got its own `--skip-link` instead.
- **The fixtures' light state colours** were too light to be text (under
  4.5:1 on the page, where `.text-warn` and the account tables draw them):
  `--ok` is now `oklch(0.31 0.06 165)`, `--warn` `oklch(0.48 0.1 70)` and
  `--error` `oklch(0.52 0.18 27)`, and dark `--error` `oklch(0.71 0.16 25)`
  (0.17 in `burrasca` and `secca`), so `.button--danger` text reaches 4.5:1.
  The palette rules now refuse such a palette when its theme loads: in
  typical vision, as the sheet draws them, each state colour at 4.5:1 on
  `--page`, `--surface` and its own message fill (the colour mixed into the
  surface at 10%), body text at 4.5:1 on each notice fill, body text on the
  secondary button's fills (8% and 14%) and muted text on the first, body
  and muted text on `--surface-header` (the hero), and `--text` or
  `--page` at 4.5:1 on `--error` (the danger button's label). The mixes
  are `palette::STATE_FILL`, `BUTTON_SECONDARY` and
  `BUTTON_SECONDARY_HOVER`, and a compiler test checks they are the fills
  the sheet draws. Simulated colour vision stays a body text rule.
- **The page.** `site_stylesheets()` carries `scheme`, the owner's scheme
  when the site's sheet has scheme blocks, from the theme map (no row, no
  cache lookup). Only then does `base.html` put `data-scheme-default` on
  `<html>`, load `/static/js/scheme.js?v=…` in `<head>` without `defer`,
  and add the reader control after `{% block footer %}`: a `<fieldset
  hidden class="scheme-choice">` with the legend "Colour scheme" and the
  radios "Light", "Dark" and "Device", through `t()`. With no palette the
  page is byte for byte what it was. `scheme.js` sets `data-scheme` from
  `localStorage['trovato-scheme']` when it is `light`, `dark` or `device`
  and ignores anything else, then checks the matching radio (with nothing
  stored, the owner's scheme), shows the control and stores a change.
- **Tests.** Unit tests of `compile.rs`, over every palette in the
  repository: every colour `base.css` reads with `var()` (read from the
  file, all but `--radius*`, `--shadow*`, `--transition*`, the spacing
  ones and `--button-hover-opacity`, a number) resolves from the sheet alone in both modes and every scheme, every
  token is concrete per mode, no alias names itself; a table of every pair
  `base.css` draws at 4.5:1 for text and 3:1 for borders and focus, with
  the palette's accent and the 24 hue inputs, and a hovered primary button
  composited at its opacity over the page and a card; the 3 × 4 × 2 matrix of owner
  scheme, reader choice and device, resolving the compiler's own selectors
  by specificity and order; the adjusted accent and `--on-accent` per mode;
  the injection property test with the scheme, palette and accent among
  the generated values. The palettes are those of every theme under
  `themes/`, `crates/kernel/tests/fixtures` and
  `tests/admin-a11y/fixtures/*/themes`. In a debug build the slowest compile
  is 49 microseconds and the slowest accent adjustment 3.0 ms (about 0.4 ms in
  release, BG27da's figure); the largest fixture sheet is 5,615 bytes raw.
- **The privacy notice** (B479p3a). Beside the reader control and like it
  outside the `footer` block, `base.html` links the site's privacy notice when
  the site has one, styled by `.privacy-notice` in `base.css`. The address is
  in the page context as `privacy_notice_href`. A theme that replaces
  `base.html` has to draw the link itself.
- **A theme that replaces `base.html`** gets neither its palette nor the
  reader control unless its template does what the kernel's does: read
  `site_stylesheets()`, link `site.site` after its own sheet, and with
  `site.scheme` set write `data-scheme-default` on `<html>`, load
  `scheme.js` in `<head>` and add the hidden fieldset to the footer. The
  kernel cannot add them to a template it does not render. The `harbour`
  fixture does all of it, and `theme_choice_test` checks that its pages
  link the site's sheet and carry the control.
  `tests/admin-a11y/bg27db-scheme.mjs` checks the same matrix, first paint
  and scripts off in Chromium against a server drawing with the
  `fixtures/bg27db/themes/marina` theme; it is run by hand.
- **Not built here:** images marked as diagrams in dark mode (a block
  editor class and its light backing), a follow up; web fonts (part (e));
  the `Theme accessibility` job (part (f)).

## Part (e), first half: what this run built

The font files, their licences and their measurements. No page loads them
yet: `FontId::stack()` still compiles every web face to its system stack,
and no stylesheet or template changed.

- `static/fonts/<id>/` for each web `FontId`: `roman.woff2`, `italic.woff2`
  (none for JetBrains Mono, the code face, which loads no italic), the
  upstream `OFL.txt` and a `SOURCE.md` naming the upstream URL, version, the
  upstream path of each file (renamed, bytes unchanged) and its SHA-256.
  All seven families are SIL OFL 1.1; Source Serif 4 alone reserves a font
  name ("Source"). `static/fonts/LICENCES.md` has one row per family. The
  stock theme's Inter and JetBrains Mono subsets, already in `static/fonts/`,
  got a `SOURCE.md` and a row too, so the check covers every font the site
  serves.
- Sizes in KB of 1000 bytes, rounded up, against part (b)'s estimates, and
  why each family is variable or static. The variable files are preferred;
  a family is static when its variable files do not fit the most a theme
  may declare (250 KB) for a body face's roman and italic. A static family
  ships one file per face, because the budget counts one roman and one
  italic. The two families the seven themes use only for headings ship the cut
  their theme names: Fraunces 9pt Soft SemiBold (Pietra) and Newsreader
  72pt Bold (Rivista). The body families ship Regular and Italic.

  | Family | Roman KB (estimate) | Italic KB (estimate) | Files and why |
  |---|---|---|---|
  | Atkinson Hyperlegible Next | 49 (38) | 53 (40) | variable `wght`, 101 KB for both |
  | Literata 3.103 | 98 (98) | 99 (104) | static: the variable files are 397 KB each |
  | Source Serif 4 4.005R | 77 (72) | 60 (64) | static, Text optical size: variable 430 and 347 KB |
  | Fraunces 1.000 | 29 (84) | 36 (92) | static: variable 196 and 236 KB |
  | Newsreader | 53 (88) | 56 (90) | static: variable 215 and 240 KB |
  | Public Sans v2.001 | 34 (46) | 36 (48) | static: no upstream variable WOFF2 |
  | JetBrains Mono v2.304 | 93 (54) | none | static: no variable WOFF2 in the release |

  What each theme's defaults load: Bolina 246 KB (Atkinson roman, Literata
  roman and italic), Pietra 166, Cronaca 163 (with JetBrains Mono), Manuale
  163 (with JetBrains Mono), Rivista 123, Pellicola 70, Foglio nothing. The
  first five declare a
  `font_budget_kb` when their parts build them.
- **Language coverage.** No upstream face maps all of Latin Extended A
  (U+0100 to U+017F). A test holds each face to its recorded gaps, so it
  fails when a face loses a letter or a file changes. Every face covers
  Polish, Czech, Slovak, Croatian, Slovenian, Hungarian, Romanian, Turkish,
  Maltese, Lithuanian, Latvian, Estonian, Welsh and every Western European
  language, with the exceptions below. Of the gaps, ŉ is deprecated by
  Unicode, ſ and ĸ are archaic, and Ĳ ĳ are normally typed as I plus J, so
  none of these four affects a current orthography. Languages a family does
  not fully support:

  | Family | Lacks | Languages not fully supported |
  |---|---|---|
  | Atkinson Hyperlegible Next | Ĉĉ Ĝĝ Ĥĥ Ĵĵ Ŝŝ Ŭŭ, Ōō, Ŋŋ Ŧŧ, Ĩĩ Ũũ, Ŗŗ, Ŀŀ, Ĕĕ Ĭĭ Ŏŏ, ĸ ŉ ſ | Esperanto; Māori, Hawaiian, Samoan, Tongan, Tuvaluan and Hepburn romanised Japanese (ō); Northern Sami (ŋ ŧ); Greenlandic's old orthography (ĩ ũ ĸ); Kikuyu and Guarani (ĩ ũ); Latgalian and Livonian (ō ŗ, and Latvian's pre-1946 spelling); Catalan only where l·l is typed as the compatibility letter ŀ rather than l, U+00B7, l; breve vowels of Latin prosody and McCune-Reischauer Korean (ĕ ĭ ŏ) |
  | Source Serif 4 | Ĭĭ, Ĳĳ, Ŧŧ | Northern Sami (ŧ); McCune-Reischauer and Latin prosody (ĭ) |
  | Fraunces | ŉ ſ; italic also đ | in italic, Croatian, Bosnian, Serbian Latin, Northern Sami and Vietnamese (đ) |
  | Newsreader, Public Sans | Ĳĳ ŉ ſ | none |
  | JetBrains Mono | Ĳĳ | none |
  | Literata | ſ | none |

  These statements cover Latin Extended A only: Romanian's ș and ț (Latin
  Extended B) and Vietnamese (Latin Extended Additional) need letters no test
  checks.
- `static/fonts/metrics.toml`: each face's fallback (Arial for the sans
  faces, Georgia for the serif ones, Courier New for JetBrains Mono, the one
  monospace face Windows and macOS both ship) and its `size_adjust`,
  `ascent_override`, `descent_override` and `line_gap_override` as ratios to
  four decimals. `size_adjust` is the face's average Latin advance over the
  fallback's. Both use `xAvgCharWidth` as OS/2 version 1 defined it (the
  lowercase letters and the space weighted by English frequency), which is
  the value Arial and Georgia publish. The face's own later
  `xAvgCharWidth` is skipped because it averages every glyph and so
  measures coverage. The other three are the face's ascender, descender and
  line gap (`ttf-parser`'s, which honours `USE_TYPO_METRICS`) over the
  adjusted em. Only the fallbacks' `unitsPerEm` and average advance enter
  the formula; they are constants with their source in
  `crates/kernel/src/theme/fonts_tests.rs`, and the overrides hold only for
  the face they were computed against, so BG27eb's fallback face names
  `local("Courier New")` for the code face.
- `crates/kernel/src/theme/settings.rs`: the face table charges the
  measured sizes; the budget test's Literata pair is 197 KB.
- `scripts/check-font-licences.sh` (bash 3.2 and later, no Python) walks
  `static/fonts/*/`. It requires `OFL.txt` or `LICENSE` whose terms hash
  (from the licence's first line of terms to the end, whitespace collapsed)
  to OFL 1.1, Apache 2.0, MIT or CC0 (each licence file there is, if more
  than one), with nothing above the terms but lines starting "Copyright", the
  licence's own pointer lines and rules; a copyright line's wording is left
  to people, as it names the holders. It requires
  a `SOURCE.md` holding a matching `sha256sum` line for every `.woff2` and
  naming no missing file, and a `LICENCES.md` row. It refuses any other
  file, hidden ones included, anything beside the families but
  `LICENCES.md` and `metrics.toml`, and any symbolic link, never reading a
  linked `SOURCE.md` or `LICENCES.md`. It runs in `scripts/pre-commit-check.sh` and in the Test
  job (shard 1). `scripts/ci-scripts-test.sh` runs it on a good fixture
  (`scripts/fixtures/fonts/good`) and on thirteen broken copies of it.
- **Tests** (`crates/kernel/src/theme/fonts_tests.rs`, unit tests, no
  database): the face table against the sizes on disk (an italic on disk
  with no size in the table fails), the recorded Latin Extended A gaps,
  and `metrics.toml` against the files; `UPDATE_FONT_METRICS=1` rewrites
  it. `ttf-parser` and `wuff` (which unpacks WOFF2) are dev dependencies
  only.
- **Left for BG27eb:** the `@font-face` rules (`font-display: optional`),
  the metric matched fallback faces from `metrics.toml`, the preload of the
  site's body roman, `--font-code` for a theme's web code face, and
  `FontId::stack()` naming the web family first. The overrides measure the
  regular fallback, so a bold heading face (Fraunces SemiBold, Newsreader
  Bold) falling back to Georgia Bold is matched less closely.

## Part (e), second half: what this run built

The pages now load the bundled fonts. Every fact below was checked against
`main` after BG27ea; where the design above said otherwise, this section is
what the code does.

- **`crates/kernel/src/theme/webfont.rs`** holds one `Family` per bundled font
  and one `Face` per file, all `&'static str` made by one `face!` macro from
  literals: the `@font-face` rule, the fallback rule, the versioned URL and
  the values a test holds to the files. `compile()` takes the theme's
  `font_code` as a third argument (`SiteTheme::code` carries it from the
  theme's schema), writes the rules, then `:root`. `COMPILER` is 3.
- **Emitted rules.** For each file the page can use, once each: the heading's
  roman, the body's roman and italic, and the code face's roman when it loads.
  Each web face is `font-family: "<Family>"`, `font-display: optional`,
  `src: url(/static/fonts/<id>/<file>.woff2?v=<hash>) format("woff2")`. Each
  has a fallback face `"<Family> Fallback"` with `src: local("<Arial, Georgia
  or Courier New>")`, `size-adjust`, `ascent-override`, `descent-override` and
  `line-gap-override: 0%` from `static/fonts/metrics.toml`. An italic file's
  fallback names the italic system face (`local("Georgia Italic")`), and
  Fraunces and Newsreader, whose files are SemiBold and Bold, name the bold
  one, so the fallback of a face is never a different style. The weights are
  the files': Atkinson's variable `200 800`, 600 for Fraunces, 700 for
  Newsreader, 400 for the rest; Atkinson's fallback is declared 400, so a
  bold request is synthesised from Arial. `--font-heading` and `--font-body`
  are `"<Family>", "<Family> Fallback", <system stack>`.
- **URLs are versioned by content**: `?v=` is the first 16 hex characters of
  the file's SHA-256, kept in the table and held to the file by a test, so a
  replaced file fails that test until its hash is updated, and the pages then
  link a new URL a cache has never held (static files are
  `public, max-age=86400`). The static route ignores the query, so a request
  still carrying an old hash gets the current file.
- **`--font-code`** is the theme's web monospace only when the distinct web
  families among heading, body and code number at most two, otherwise the
  `ui-monospace` stack, and its file is then not in the sheet. Write
  validation (`check_fonts`) already refuses a pair that is itself too many.
- **Preload**: `site_stylesheets()` carries `font_preload`, from the same map entry as the
  site's sheet: the saved body face's roman URL, nothing for a system stack,
  the stock theme, outside a site render and in `/admin`. `base.html` writes one
  `<link rel="preload" as="font" type="font/woff2" crossorigin>` before
  `base.css` and nothing otherwise, so a page without one has the bytes it
  always had. A theme that overrides `base.html` adds the same line.
- **Sheet size**: a system stack sheet is unchanged. A face and its fallback
  add about 0.5 KB, and a sheet loads at most three files (a heading roman, a
  body roman and italic; the code face only fits when two of them share a
  family), so the faces add 1.5 KB at most. The largest sheet measured, the
  longest palette tokens over every heading and body pair with and without the
  code face, is 7784 bytes against the design's 8 KB raw, and the slowest
  compile 280 µs against 5 ms
  (`every_valid_setting_compiles_small_and_fast`).
- **Tests**: `compile.rs` (rules, stacks, the two family table over every
  heading and body pair, no `@font-face` on system stacks, the injection
  property test with the rules among the static strings), `webfont.rs` (hash
  against file, overrides against `metrics.toml`), and
  `tests/theme_sheet_test.rs` (the preload and the served file).
  `tests/admin-a11y/bg27eb-fonts.mjs` measures layout shift with every font
  request delayed 3 seconds.
- **Not changed**: stock and every site on system stacks, which compile to
  the same bytes, the customise screen (part (k)), the `Theme accessibility`
  job and the per theme budget (part (f)).

## Part (f), first third: what this run built

**Facts rechecked on `origin/main` at `38fd364c` (2026-12-10).** Two differ
from the task statement. `comment-reply.js` does not insert the reply form
under a comment: it points the page's one form at the comment (`parent_id`)
and focuses its body. `comment-post.js` does not insert a posted comment: it
goes to `/comment/{id}?comment=posted`, which redirects to the comment on its
page of the thread. Both find their markup by class (`.comment__reply-link`,
`data-parent-id`), which the nested thread keeps, so neither changed; a new
`static/js/test/comment-reply.test.js` pins what the reply links do. The
kernel stores no image width or height for a file, and no user avatar.

- **Nested threads.** `elements/comments.html` renders `<ol
  class="comments__list" role="list">`, each comment in an `<li
  class="comments__item">` and each reply in an `<ol class="comments__replies"
  role="list">` inside its parent's `<li>` (`role="list"` because Safari drops
  list semantics under `list-style: none`). The thread stays a flat list in
  thread order in the context, as a site's own `comments.html` reads it;
  `routes::comment::thread_places` gives each comment `replies_follow` (its
  `<li>` stays open around its replies) and `lists_closed` (how many reply
  lists end after it), working from a stack of open depths, so a page of a
  paged thread that starts inside a thread opens its list there.
- **One heading per comment,** `h(3 + depth)` capped at `h6`, holding the
  author, the time and the subject (a `span.comment__subject`, no longer an
  `h3`). The Reply link is named "Reply to <name>" (`aria-label`, through
  `t()`). A comment with no link for the viewer has no empty link list.
  `elements/comment-single.html` (the comment pages) has the same heading at
  `shown_heading`: 2 for the comment a page is about, 3 for a preview.
- **"In reply to <name>"** is in the markup from depth 4 (`in_reply_to`, the
  parent's author, whose name the page already looked up because the parent
  is on the same page), above the body. A reply whose parent is on an earlier
  page says "In reply to a comment on an earlier page"
  (`in_reply_to_earlier_page`) instead: naming that author would be one more
  user lookup per page, and the page makes none beyond its own authors. Both
  are hidden by `base.css` except below 30rem, where the indent now stops at
  depth 3 (6rem), and on `comment--deep` (depth 7 on). Wide screens indent
  as part (a) drew them.
- **`base.css`** also gained `pre { max-width: 100%; overflow-x: auto; }`:
  stock had no rule for code blocks, so the kernel news post scrolled the page
  sideways at 320 pixels.
- **The demo seed,** `trovato generate --demo themes`
  (`crates/kernel/src/generate/demo.rs`), reads `assets/demo/themes.toml` and
  the 40 CC0 photos beside it (`assets/demo/SOURCES.md`). It shares
  `generate`'s rule (`already_generated`): the same marker in `site_config`
  makes a second run a no op, and any other non empty database is refused.
  Accounts, sites, files, posts and comments take ids from their names in
  the file (SHA-256), dates are written there; the five sites are made by
  `create_site_with_id`, the `create_site` path with the id given, and
  `demo.test` as the base domain. Posts are `demo_post`, a network type only
  the seed creates, with
  `field_body`, `field_image`, `field_place`, `field_conditions` (60
  characters), `field_position` (`latitude, longitude`, checked by a
  `pattern` constraint, which the seed runs on every post) and `field_tags`.
  Its `full` and `summary` lenses draw `field_image` with the `image` look,
  since the generated ones draw a File field as a link. Avatars are files
  named in `users.data.avatar` for the themes to read; nothing renders them
  yet. The Italian and Greek posts add the `it` and `el` languages.
- **Tests:** the thread structure, heading, Reply name and "In reply to" unit
  test and the phone cap in the depth class test (`theme/engine.rs`); the
  single comment heading; the seed (`generate_demo_test.rs`: the five sites
  and what each holds, a second run writing nothing, another database
  refused). `tests/admin-a11y/bg27fa/` (run by hand against a seeded server)
  opens each post checking its title and comment count, matches the six deep
  thread's accessibility tree, runs axe on it and the 40 comment thread, and
  checks reflow at 320 by 256 and the phone cap and "In reply to" by width.
  Colour contrast is checked on the comment text at 1440 and 390 apart from
  stock's comment date and link colours, which fail 4.5:1 as on `main` and
  are part (d)'s.

## Part (f), second third: what this run built

**Facts rechecked on `origin/main` at `0eb7b273` (2026-12-14).** As the task
stated: no `themes/` directory, `THEMES_DIR` defaulting to `./themes`, a
`Dockerfile` copying `static/` only, `post_list` drawn by
`display/post_list.rs` with no structural class on `<body>`, and no theme
command. Two differ. The front page listed the 10 newest promoted posts
whatever the list style, so Foglio's year headings showed one year. A
theme may now ask for more with `titles_per_page` in `theme.toml` (at most
50, inherited by a child), used only when the site's list is `titles`;
Foglio asks for 30, and every theme that does not ask keeps 10, so a
third party theme offering `titles` lists what it did. Still no pager. And the
demo has no category page: no gather maps its categories to pages, and
`/blog` is the network's alone, so the job checks no category page yet.

- **Foglio,** `themes/foglio/`: `theme.toml` and `static/css/foglio.css`,
  no template of its own (no page needed markup the kernel does not draw).
  One column at `--measure`, headings and body in `--font-heading` and
  `--font-body` (the system serif by default), meta in the system sans, no
  rules, cards, shadows or gradients (it sets base.css's `--shadow*` to
  `none` and its radii small), links underlined in running text, every size
  in `rem` or `em`, logical properties throughout. Options: `post_list`
  `titles` (default) and `full`, `header_style` `plain`; fonts the two system
  stacks, Atkinson Hyperlegible Next and the four bundled serifs, with
  `font_budget_kb = 200` so Literata can be the body face (197 KB); the
  defaults load no web font. Three things Foglio's sheet does that the kernel
  sheets do not: code blocks wrap (`pre-wrap`) instead of scrolling, since a
  scrolling `pre` is a region no keyboard reaches (axe
  `scrollable-region-focusable`); the lead photo's box is 3:2 before the file
  arrives, since the kernel stores no image size and the text under it moved
  (layout shift 0.08 measured); and a submit button's label is
  `--on-primary`, since `forms.css` draws it white, which a dark palette's
  light accent cannot carry (1.9:1).
- **Palettes.** Bianco, Seppia and Inchiostro carry the design's key values
  (page, text, accent per mode) unchanged and every other token derived by
  the rules under "The six themes". Moved, because a part (d) rule or the
  job refused the derived value:

  | Palette, mode | Token | By the rule | Shipped | Why |
  |---|---|---|---|---|
  | Bianco light | `text-muted`, `text-faint` | `oklch(0.515 0 0)` | `oklch(0.505 0 0)` | 4.37:1 on the secondary button fill |
  | Bianco dark | `text-muted`, `text-faint` | `oklch(0.646 0 0)` | `oklch(0.651 0 0)` | 4.50:1, rounding under, on the same fill |
  | Seppia light | `text-muted`, `text-faint` | `oklch(0.495 0.026 66)` | `oklch(0.49 0.026 66)` | as Bianco light |
  | Seppia dark | `text-muted`, `text-faint` | `oklch(0.66 0.018 78)` | `oklch(0.665 0.018 78)` | as Bianco dark |
  | Inchiostro light | `text-muted`, `text-faint` | `oklch(0.508 0.028 259)` | `oklch(0.503 0.028 259)` | as Bianco light |
  | Inchiostro dark | `text-muted`, `text-faint` | `oklch(0.653 0.02 255)` | `oklch(0.658 0.02 255)` | as Bianco dark |
  | every light set | `diff-add`, `diff-del` | 0.03 apart | 0.09 apart | under 0.08 OKLab apart in achromatopsia |
  | every dark set | `diff-add`, `diff-del` | 0.03 apart | 0.12 apart | as above |
  | Bianco, Seppia, Inchiostro light | `ok` | about 0.49 | 0.35, 0.329, 0.344 | under 0.08 from `error` in deuteranopia |
  | Bianco, Seppia, Inchiostro dark | `ok` | about 0.64 | 0.749, 0.764, 0.766 | as above |

  The state colours are the lightness at hue 145, 75 and 25 nearest the page
  that reaches 4.6:1 on the page, a card and their own message fill: the
  first set stopped at 4.5:1 and Chromium drew the warning message at
  4.48:1.
- **Structural options as classes on `<body>`.** `theme_body_classes()`, a
  Tera function beside `site_stylesheet()`, reads the site's entry in the
  theme map (`SiteTheme::body_class`, worked out when the map is built, so no
  row and no query per render): `theme-sidebar--<v>`, `theme-header--<v>`,
  `theme-list--<v>`, `theme-images--<v>`, one per option the theme declares,
  each from the enum's own `as_str()` (`ThemeSettings::body_classes`). Stock
  declares none, so its `<body>` is byte for byte what it was.
- **`trovato theme set <host> <machine name> [--settings <file>]`**
  (`theme::choice::set_for_host`): the site answering at the host, written
  through `choice::write` as a network administrator, settings first so a
  refused setting leaves the theme as it was, then a `Themes` bump.
- **`screenshot_dark`** in `theme.toml` names the gallery's dark screenshot
  beside `screenshot`; Foglio's two are the family journal at 1440.
- **The `Theme accessibility` job** (`.github/workflows/ci.yml`,
  `tests/theme-a11y/`), one shard per theme in its matrix (`foglio`), 30
  minutes each. It seeds the demo, opens registration, puts every demo site
  on the theme, and checks the family journal's front page, search, login
  and register, the family's six deep thread and Kernel Weekly's code post:
  axe with the WCAG 2.2 A and AA tags, zero violations, in every palette
  (switched with `trovato theme set` between groups), light and dark, at
  390 and 1440; reflow
  at 320 by 256; the structure rules; and the budget on the front page and
  the thread, with the theme's defaults and again with its first web font
  as heading and body, so the font checks see fonts load. A request to
  another host fails whichever check's page made it, so a resource only a
  narrow width or a web font setting asks for is caught too, and a response
  that fails or cannot be read fails the budget rather than count as small.
  A page over 30 s of checks fails. The run's axe and performance tables go to the job
  summary; the results and the front page and thread screenshots are
  uploaded.
- **Measured** (Foglio, Bianco, defaults): stylesheets on first view
  `base.css` 45.5 KB raw, 9.9 gzip; `foglio.css` 7.9, 2.3; the site's sheet
  5.7, 1.3: 13.5 KB gzip against 30. Web fonts none (48.2 KB, Atkinson's
  roman, with the font settings). Layout shift 0 both ways. The post with no
  images: HTML 3.9 KB gzip and the three sheets, 17.1 KB against 25; the
  kernel's scripts add 8.3 KB gzip, which the design's count leaves out.
- **Not built here:** Foglio's `titles` lines carry no date (the kernel's
  `compact` lens draws the title only, for `dense` too); the front page
  pager; a category page in the demo; text spacing, focus, forced colours,
  reduced motion and large print (BG27fc, below).

### The parts of a theme's checks

A theme's checks run in two parts, each a CI job with its own database,
Redis and server, because the specs switch the sites' settings: two workers
on one server would overwrite each other's. `theme-a11y-themes` lists the
themes and holds the number of parts (`PARTS` in `ci.yml`), so a new theme
gets its parts with no edit. `a11y-kernel` builds the kernel once, for
these parts and the Admin accessibility job's
([accessibility.md](../admin/accessibility.md), "In CI"), and a part refuses one
built from another commit than its own checkout's.

`tests/theme-a11y/scripts/parts.mjs` deals the tests out. It asks Playwright
for the theme's list, keeps together the tests that share a `beforeAll` (a
file's outermost `describe`), and gives each group, dearest first, to the
part with the least so far, by the times in `scripts/costs.json`. Those times
only balance the parts: a spec file missing from them still runs. A spec sets
the settings it is checked with, since the part may have run any other before
it.

The last job, `Theme accessibility`, is the one result to look for. It fails
unless every part passed and the parts' own reports hold every test of the
theme's full list exactly once. A pull request checks two standing themes and any
theme it changes, not every theme, and that job names what was left to `main`;
one whose every changed file is on the list of paths proven unable to change a
theme skips the parts, and that job passes and says so
([testing-ci.md](../testing-ci.md#what-a-pull-request-may-skip)).

What the time went on, measured on GitHub's runners on 2026-12-22 (Rivista,
1,276 s of browser checks): 538 s changing the settings, 65 times, since each
change started a kernel for every site and each start parsed every template
once for each installed theme; and the focus check, which takes two pictures
at every tab stop and waited two frames of the browser's 60 a second for
each. One `trovato theme set` now sets every site, given only the theme and
its bases, and the browser draws a frame when one is asked for.

### Running the job against your own theme

The job is plain Playwright against a seeded server, so a self hoster runs
it on a child theme the same way CI does. From the repository root, with
PostgreSQL and Redis running and the theme's directory under a `THEMES_DIR`
entry:

```sh
cargo build -p trovato-kernel --bin trovato
export DATABASE_URL=postgres://…/theme_check TENANT_RESOLUTION_METHOD=host \
    THEME=mytheme THEME_A11Y_PASSWORD=anything TROVATO=target/debug/trovato
tests/theme-a11y/scripts/seed-site.sh
target/debug/trovato serve &          # PORT 3000, or set THEME_A11Y_PORT
cd tests/theme-a11y && npm ci && npx playwright install chromium
npm test                              # THEME_SITE=family overrides demo_site
                                      # (npm test is every part, one after another)
node scripts/summary.mjs              # the axe and performance tables
```

The demo site whose front page, search and account pages are checked is the
theme's `demo_site` (`sailing`, `family`, `kernel`, `photos`, `magazine` or
`venue`), or its base's; `THEME_SITE` overrides it, and a theme with neither
stops the run naming the key to add. The theme is found as the kernel finds it,
in each `THEMES_DIR` entry with a later one winning, and its palettes, fonts,
defaults and font budget are read from its `theme.toml` and, for what a
child leaves out, its base's. `THEME_PALETTES` (`bianco,seppia`) narrows
the palettes checked. The database must start empty, as the seed refuses
one that is not.

## Part (f), last third: what this run built

**Facts rechecked on `origin/main` at `a893b501` (2026-12-15).** As BG27fb
left them: the job's one shard (`foglio`), its six pages, `trovato theme
set` between palette groups, and the settings bounds in
`theme/settings.rs` (`text_size` six steps 1.00 to 1.25, `line_length`,
`density`, the theme's fonts, `scheme`, `palette`, `accent` as `#rrggbb`).
Two things the checks needed were missing. The demo's posts had no link in
their text, so nothing tested an underline in running text; the deep
thread's post now links "the fig tree" to the post of that name. And the
site's own rate limits (`search` 20 a minute, `register` 3 an hour) refuse
a run that opens search several hundred times and registers on every
pass, so the job's seed config raises both for the throwaway site. Neither
the `[BG101]` regions nor the `[BG100]` menus were on `main`; the checks
run on the six pages as they are.

Every check runs on every page in every palette, light and dark, at 390 and
1440, unless it says otherwise; `eachView` in `specs/demo.mjs` is that loop.
Each test carries its view, and the job summary counts outcomes from
Playwright's JSON report, one table row per check, palette, mode and width,
so a page that fails to open, or that requests another host, counts as a
failure.

- **Text spacing** (WCAG 1.4.12, `text-spacing.spec.mjs`). In a context
  with `bypassCSP` (the sheet is inline), the W3C bookmarklet's values
  (line height 1.5, letter spacing 0.12em, word spacing 0.16em, paragraphs
  2em apart). Before and after, the elements that clip their overflow and
  whose `scrollHeight` passes `clientHeight` by more than 1, and each pair of
  sibling boxes that overlap (an inline box by its line fragments, from
  `getClientRects()`); a fault only after the sheet fails. A box clipped to
  1px (visually hidden text) is skipped.
- **Focus** (WCAG 2.4.7, 2.4.11, 2.5.8, `focus.spec.mjs`). From the top of
  the page, whatever a form focused on load, Tab until focus leaves the page
  or comes round; every visible control Tab can reach (a radio through any
  one of its group) must have been reached, so a trap fails. Each control's boxes grown by 8px are shot focused and
  then blurred, animations off; the pixels that change must be at least
  twice the summed perimeters of its client rects, a 2px ring. A control
  clipped to 1px is judged by its `label`. The point at the middle of its
  first rect must hit the control or something inside it (no sticky header
  over it). Its target (its label's, when it has one) is at least 24 by 24,
  except a link in running text (the block round it has words outside its
  links), which WCAG exempts.
- **Forced colours** (`forced-colours.spec.mjs`). `forcedColors: 'active'`,
  the focus walk again, then every visible button, input, select and
  textarea (its label when clipped) has a border on every side or an
  outline at least 1px wide. A checkbox or radio whose `appearance` is
  `auto` is drawn by the system and exempt, and every one with no class of
  the theme's (the kernel's are `form-` ones) must be such.
- **Reduced motion** (`reduced-motion.spec.mjs`). `reducedMotion:
  'reduce'`; no element or `::before` or `::after` has a transition, or an
  animation that names one, longer than 0.01s.
- **Large print** (`large-print.spec.mjs`). `text_size` 1.25 and browser
  zoom 160% on a 1280 by 800 window: an 800 by 500 viewport at 1.6 device
  pixels each. Reflow and text spacing again.
- **Colour not alone** (WCAG 1.4.1, `colour-not-alone.spec.mjs`). Every
  link in running text, inline or inline block, is underlined. An element in a state differs
  from its plain state by `font-weight`, `text-decoration-line`, a border or
  outline width or style, `::before` or `::after` `content`, an icon child,
  or its text; colour, size and opacity do not count. The current menu link
  is compared with every other link of its menu, and the front page must
  mark one; every control, disabled already or not, is compared with itself
  disabled and enabled, and anything `aria-selected`, `aria-pressed` or
  `aria-invalid` with itself without the state. The register form
  submitted with mismatched passwords must show words in a message that
  were not on the page before, and submitted valid its success notice. The demo pages carry
  no `aria-selected` or `aria-pressed` item, and no field the kernel marks
  `aria-invalid`; the check judges them where a page has them.
- **The option sweep** (`sweep.spec.mjs`). Each option alone, the rest the
  theme's defaults: text size 1.00 and 1.25, each line length and density,
  each font as the heading and, apart, as the body face (but the face's
  default, which every other option has), each scheme and palette, and
  accents `#ff0000`, `#80ff00`, `#00ffff` and `#8000ff`, a quarter of the
  wheel apart. On the front page, the thread, a listing (search) and login:
  axe at 1440, then reflow and text spacing at 320 by 256. The fonts and palettes come from the theme's manifest, so a later
  theme's part adds its shard and gets the sweep with it. Of the six text
  sizes only the ends are swept, and of the accents four hues.
- **The checks' own tests** (`checks.spec.mjs`). Small pages written to
  fail a check, each next to the same page put right: a keyboard trap, two
  small links in a menu, an inline block link in a sentence with no
  underline, a current link marked by colour beside a bold one, a button
  disabled in the page and greyed only, and a kernel checkbox drawn by the
  theme under forced colours. Each faulty page must fail with its fault
  named, and each right one pass.
- **Screenshots** for the contact sheet, kept with the job's results: the
  login page in forced colours with a link and then a button focused, the
  thread under deuteranopia (CDP `Emulation.setEmulatedVisionDeficiency`,
  shots only), and the thread in large print, each in light and dark.
  `docs/images/bg27fc/foglio.png` is the sheet.

**What the checks found, and the fixes** (in `static/css/base.css` unless
named, so for every theme):

| Check | Found | Fix |
|---|---|---|
| Reduced motion | the kernel's 0.15s and 0.2s transitions on comments, fields and buttons ran regardless | a `prefers-reduced-motion: reduce` block holds every transition and animation to 0.01s and turns off smooth scrolling |
| Focus | a 2px ring at 2px offset round a rounded button changes fewer pixels than the button's own 2px perimeter (490 of 508 on "Sign in") | the kernel ring is 3px; stock's own sheet keeps its 2px, so stock looks the same |
| Focus | Tab scrolls a control just into view, so the ring below it was off screen | `scroll-margin-block: 1rem` on `:focus-visible` |
| Focus | Foglio's site name 17px tall, the login page's "Forgot password?" 17px | both `inline-block` at least 1.5rem tall (`foglio.css`, and `base.css` for the login link) |
| Focus, on CI only | with Linux's system serif an inline link is 20px tall, so Foglio's title links, the comment login prompt and the search filter's checkbox label were small targets | in `foglio.css`, a link or label on a line of its own is `inline-block` at least 1.5rem tall |
| Forced colours | the submit buttons and the search "Apply" button have no border, so with their fill gone they were bare text | under `forced-colors: active` every button has a 1px `ButtonText` border |
| Colour not alone | every field and button disabled looked the same but for its colour | a disabled control (not a native checkbox or radio) has a 1px dashed outline inside its edge |

Text spacing, large print, the underlines, the current menu link and the
form messages passed as they were.

**Shard time.** One shard still fits, so the job is not split: on CI the
`foglio` shard ran 20 minutes in all (building the kernel with a cold cache
8.7 of them), the browser checks 10 of them, against the 30 minute limit;
on a Mac Studio the 736 browser tests take 9.3 minutes. A failing
test costs more than a passing one (Playwright starts a new worker, which
sets the sites' settings again), so a run with many failures can pass the
limit; the first CI run here, with 96, did.

## Part (m), first third: what this run built

**Facts rechecked on `origin/main` at `475638f1` (2026-12-14).** Three differ
from the task statement. No theme ships in the repository yet (there is no
`themes/` directory, so Cronaca, part (g), is not on `main` and its code
block rules are left to it); the palettes the tests cover are the fixtures'
and the browser checks'. The `Theme accessibility` CI job is part (f)'s and
is not on `main` yet. syntect's default syntaxes have no TOML, so a fenced
`toml` block stays escaped plain text, with no language class.

- **The design:** "Manuale: a project's manual" under "The seven themes",
  Manuale's rows in the two tables, part (m) in the parts table, and "Code
  token colours" under "Colour and contrast". Inter 4.1's upstream WOFF2
  was measured for the Type line (`Inter-4.1.zip`, SHA-256
  `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`).
- **One code block function.** `content::block_render::code_block` draws
  the block editor's code block and every fenced Markdown block that names
  a language (`theme::engine::highlight_fences`, after `markdown_events`,
  before the sanitizer): `<pre><code class="language-<name>">` when
  syntect knows the lowercased name and it matches `[a-z0-9+#-]{1,32}`
  (`theme::is_language_name`), so the class is always one of syntect's own
  names and never a string a writer typed; the code as syntect's
  `ClassedHTMLGenerator` spans with the `tok-` prefix when syntect knows the
  language, and `html_escape` otherwise. One Markdown render highlights at
  most 64 KiB of fenced code (`HIGHLIGHT_BUDGET` in `theme/engine.rs`); a
  fence that does not fit in what is left keeps its block and class around
  escaped plain text, which bounds a render's highlighting at about what
  the old inline highlighting took for one 71 KB file. The old
  path wrapped an `InspiredGitHub` `<pre style="background-color:#ffffff">`
  inside the block's own `<pre>`, every token a `style=` attribute; the
  site's `style-src 'self'` policy blocks those, so browsers drew that
  code unhighlighted all along (the before screenshots show it), with an
  indent from the nested `<pre>`. Both are gone. Code text is escaped by
  the same `Escape` syntect used before.
- **The Markdown allowlist** (`theme::engine::is_allowed_class`) keeps
  `language-<name>` on `code` for a language syntect knows and
  `tok-[a-z-]+` on `span`, and nothing else:
  the Prism and highlight.js classes and the language class on `pre` it
  kept before are removed, which `sanitizer_policies.txt` records. The
  `filtered_html` format's own allowlist is unchanged.
- **Colours:** `Tokens::code_lightness_chroma` and `Tokens::comment_percent`
  (`theme/palette.rs`) search on a 0.0001 grid, so what is checked is what
  the sheet writes, and check every surface; `compile.rs` writes `--code-l`
  and `--code-c` in each mode block, `--code-comment` once on `:root` and
  `--code-keyword` as an alias of `--accent` (about 200 bytes on the
  largest sheet, which stays under 8 KB). `base.css` holds stock's values,
  its keyword a fixed indigo because `theme.css`'s `--primary` reads only
  4.27:1, and the scope to role map under `pre`. The sheet's bytes change, so
  `compile::COMPILER` is 4 and a stored hash from 3 is replaced on first
  serve.
- **Tests:** classed spans and no `style=` on both paths, an unknown
  language as escaped text with no class on both paths, a fence info string
  such as `rust,ignore` read as its first word, the highlighting budget,
  and the Markdown class allowlist as a table (`theme/engine.rs`); a
  language that is not a name, or that syntect does not know, naming no
  class (`content/block_render.rs`); every role on every surface for every
  palette, accent and mode, and for stock with and without `theme.css`,
  and highlighted Rust resolved against `base.css`'s map as a browser
  resolves it, so each token takes its role's colour (`theme/compile.rs`).
- **Speed** (an 1,831 line Rust file, fastest of seven, release build):
  highlighting it with the inline styles took 50.9 ms and classed 32.4 ms;
  as Markdown, which was not highlighted before, 0.7 ms before and 48.8 ms
  after, most of the rest the sanitizer reading the larger markup. The
  classed markup is 2.7 times the inline markup's bytes before compression.

## Owner palettes, part one: what this run built

**Facts rechecked on `origin/main` at `eb290c31` (2026-12-16).** As the
sections above describe them, with these differences from the task: the
only shipped theme is Foglio (`bianco`, `seppia`, `inchiostro`), stock originally had
no palettes; the site role allowlist is by key
(`SITE_ROLE_KEY_PREFIXES` = `theme_settings.`), not by option, so a site
role already writes every option in its settings and nothing was added for
`custom_palette`; no owner facing route writes theme settings yet
(`choice::write` takes the site explicitly); and `[options]` narrows lists
only, with no boolean, so a child cannot turn `custom_palette` off and it is
on for every theme with palettes.

- **`custom_palette`** (`theme/settings.rs`): `CustomPalette { page, text,
  accent }`, `deny_unknown_fields`, each `#rrggbb` lowercased, `""` for off
  and stored so, as `accent` is. `ThemeSettings::validate` refuses anything
  else, colours that cannot be made readable, and any on a theme without
  palettes, with the field `custom_palette`; a theme's `[defaults]` may not
  name it. `read` checks the shape only: the map derives a site's palette
  once and keeps it while its colours are unchanged (`build_map_reusing`),
  as it does the adjusted accent, so a read does not derive it again.
- **`theme/derive.rs`:** `derive(&CustomPalette) -> Result<Derived,
  String>`, `Derived { palette, moved }`, the step table above as two
  constants of one struct, the accent adjusted by `accent::adjust` and every
  rule checked by `Palette::check`. The derived palette's id is `own
  colours`, which no theme palette may hold, as its space is not allowed in
  one.
- **Compiling:** `SheetPalette::new` takes the derived palette when the
  settings hold one that derives, else the chosen theme palette. Stock now uses the same path.
  `build_map_reusing` keys its shared palettes by theme, palette, accent
  and own colours, and keeps a site's derived palette across rebuilds while
  they are unchanged. `SheetPalette` also holds the code colours'
  lightness and chroma for each mode, so a rebuild that keeps it searches
  for neither again. With `custom_palette` unset every sheet is byte for
  byte what it was, so `COMPILER` stays 4.
- **Derivation of every shipped palette** (light page, text, accent as
  `#rrggbb`): every one passes as given, nothing moved.

  | Palette | Page | Text | Accent | Result |
  |---|---|---|---|---|
  | Foglio `bianco` | `#fdfdfd` | `#1b1b1b` | `#26529c` | passes |
  | Foglio `seppia` | `#faf3e5` | `#312317` | `#854324` | passes |
  | Foglio `inchiostro` | `#f8fafd` | `#162235` | `#4c4d99` | passes |
  | fixture `bonaccia` | `#f7fbfd` | `#162631` | `#0f5c80` | passes |
  | fixture `burrasca` | `#fbf8f3` | `#2a1f19` | `#9d3013` | passes |
  | fixture `secca` | `#fafbf3` | `#1f2a1c` | `#146d34` | passes |

- **Tests:** every repository palette's own colours derive unmoved, and
  twelve owner inputs across the hue wheel pass, move with their sentence,
  or are refused (`theme/derive.rs`); the stored shape and every refusal
  (`theme/settings.rs`); both modes compiled with no owner string in the
  sheet, and the injection property test with own colours among its inputs
  (`theme/compile.rs`); a derived palette kept across a rebuild
  (`theme/choice.rs`); a site's own colours reaching its sheet only, a
  refused write, and off giving the very sheet it had
  (`tests/theme_choice_test.rs`).
- **Screenshots** (`docs/images/bg87a/palettes.png`): the theme demo
  seed with own colours written through `trovato theme set --settings`,
  on Foglio, the one shipped theme with palettes: three inputs as given and
  one adjusted (`#ffb3c6` asked, `#ffd3dd` used, beside each other), light
  and dark at 1440 and 390, the top of each front page (the full pages
  were checked by eye and with axe).
- **Not built here (BG87b):** the "Your own colours" control on the
  customise screen and its preview.

## Part (k), first half: what this run built

The gallery and the Colours group of the customise screen, for a site's
owner. The Type, Layout and Header and images groups (the second half, below) and the live
preview (part (l)) are not built: this screen saves, and Discard returns the
controls to the saved values.

- **Who may use the screens.** A network administrator (`administer
  themes`) or a member holding the `owner` role on the request's site
  (`admin_customise::require_themer`), checked on every route; anyone else
  is refused. `administer themes` is a network only permission, so an owner
  never holds it: the check is the role, and no permission was added. The
  writer is `Writer::NetworkAdmin` or `Writer::SiteRole` to match, so the
  site role allowlist (`SITE_ROLE_KEYS` and its prefix) still decides what
  an owner may store.
- **One write path.** "Use this theme", Save, Save and use this theme and
  Reset are each `choice::write` (`theme_default`, `theme_settings.<theme>`),
  so the screen stores exactly what `ThemeSettings::validate` returns. A save
  sends the settings already stored with the screen's three options (scheme,
  palette, accent) replaced, so what the screen does not own is kept. Reset
  writes `{}`: every option back to the theme's default.
- **The gallery** (`/admin/appearance`) lists `choice::available_stored`:
  `themes_offered` plus the site's own `themes_extra`, never another site's
  `extra_only` theme, and the same list guards the customise routes and the
  screenshots (`/admin/appearance/<theme>/screenshot`, `?mode=dark` for the
  dark one). A card shows both screenshots, the name, the `for` line, "Loads
  N KB of fonts" when the defaults load more than the default budget
  (`font_kb` of the defaults), Customise and Use this theme. A network
  administrator also keeps the default and administration theme form, and
  the cards of themes that failed to load.
- **The Colours group.** Palettes are radio buttons whose label is the
  palette's name, with a swatch of its page, surface, text and accent in both
  modes drawn as SVG (a presentation attribute, so no inline style). The
  accent is a radio group of up to three suggestions (the palette's own,
  stored as `""`, and other palettes' accents in the mode the scheme shows)
  and "Your own colour" with a colour input; each always carries its hex and
  its plain name (`theme/colour_name.rs`, 32 names, nearest by OKLab distance,
  each passed through `t()`). When `accent::adjust` moves the accent, the
  asked colour and the shown one sit side by side with their hex values and
  one sentence; when no lightness is readable the sentence says the palette's
  own accent is used. The scheme is Device, Light or Dark.
- **Action bar.** Sticky, with `scroll-padding-bottom` on the root: Save (or
  "Save and use this theme" beside "Save for later" when the theme is not the
  site's own), Discard and "Reset to theme defaults", which opens a
  confirmation (a second form, so Enter in the controls never resets).
- **The status region.** One `role="status"` element, empty on load. The
  outcome of a post arrives as a redirect key (`said=saved|used|discarded|
  reset`, mapped to fixed sentences, never echoed) which `customise.js` puts
  in the region; without the script a `<noscript>` paragraph shows it. A
  change of palette, scheme or accent fetches `/admin/appearance/customise/
  accent`, an HTML fragment rendered from the same template as the page, and
  the region receives only the sentences it holds, so an unadjusted choice
  clears it. The script creates no live region and calls no `alert`.
- **Tests.** `theme_gallery_test` (the offered list, Use this theme, a save
  equal to what `validate` returns, Save and use, Reset and Discard, another
  site's owner refused, CSRF on every post, the one status region and the
  script's guard); `colour_name` unit tests; the `Theme accessibility` job's
  `owner-screens.spec.mjs` signs in as the family journal's owner and runs
  axe, reflow, focus, forced colours and text spacing on both screens in both
  modes at 390 and 1440, then a keyboard run.

## Part (k), second half: what this run built

BG27kb. The Type, Layout and Header and images groups of the customise
screen. Each option is a group of radio buttons that carry their names in
text; an option with fewer than two values in the theme draws nothing.

- **Type.** Heading font, Body font and Text size. Each font is named in its
  own face, from `static/css/admin-font-specimens.css`, which only this screen
  links and `fonts_tests` writes from the rules the pages use. In a theme with a
  web code font the text and the headings start as one choice, "Text font",
  and Heading font waits under More, where its first value is "Same as the
  text"; once the two are saved apart, both show.
- **The code font.** When the heading, the body and the code font make more
  than two web families, a save stores `system_code_font` and the screen says
  the one sentence: beside the fonts, and in the status region when a font is
  chosen and when the choice is saved. A pair over the theme's font budget is
  still refused, in plain words, with the controls as posted.
- **Layout.** List of posts, Sidebar and the sticky bar; Line length and
  Spacing under More. The thumbnails are the symbols of one file,
  `static/images/layout-thumbnails.svg`, named `<option>-<value>`.
- **The sidebar** is one control for both sidebar regions, whose names it
  takes from the theme's declared regions. It moves no tile: `none` reads "In
  the main column", since its tiles are still on the page. On a site whose default language
  reads right to left the sides read "Before the text" and "After the text"
  and the thumbnails are mirrored, whatever language the owner uses. Where the
  second sidebar goes is the theme's: under the first (Bolina, Rivista) or
  across the page (Cronaca, Manuale). Manuale keeps its page contents, in
  `sidebar_second`, beside the text under every value.
- **Header and images.** Header and Photos in lists of posts belong to the
  screen's form. The images are part (j)'s own form, which posts to its own
  route and comes back here. They save on their own, only for the theme the
  site wears, and Reset keeps them.
- **Tests.** `theme_gallery_test` (what each theme offers, the text sizes in
  words, the code font, a pair over the budget, every option stored);
  `theme_uploads_test` (an upload and a refused one from this screen);
  `owner-screens.spec.mjs` (every group open with a refused image, and two
  runs with the keyboard); `structure.spec.mjs` (with the sidebar `none`, the
  sidebars stand in the main column).
- **Not built here:** choosing an image the site already has. The live preview's frame is
  part (l).

## Owner palettes, part two: what this run built

**Facts rechecked on `origin/main` at `dbbc0b75` (2026-12-18).** As the
sections above describe them, with these differences: Foglio is still the
only shipped theme with palettes, so the second theme in the screenshots is
the `harbour` test fixture (Lakeside's `base.html`); `theme::derive` returns
its sentences in `Derived::moved` without saying which colour each is for,
so the screen pairs colours by comparing hex values and lists the sentences
after the pairs.

- **The control.** In the Colours group, after the palette swatches,
  "Colours from" is a radio pair, "The theme's palettes" or "Your own
  colours". The second shows three colour inputs, Page, Text and Accent,
  each labelled with its plain colour name and hex in text, prefilled from
  the chosen palette's light tokens. The show and hide is CSS (`:has()` on
  the checked radio), so it works without the script. While own colours are
  on, the accent group is hidden and a save stores `accent` as `""`: own
  colours carry their own accent, and another on top would hide it.
- **One write path.** A save sends `custom_palette` (the three colours, or
  `""` for the theme's palettes) with the screen's other options through
  `choice::write`, so what is stored is what `ThemeSettings::validate`
  returns. "The theme's palettes" and Save clears it; `palette` was kept, so
  the palette the owner had returns. Discard and Reset are unchanged.
- **Adjusted and refused.** The accent fragment
  (`/admin/appearance/customise/accent`) also renders the own colours: for
  each colour `derive` moved, the asked and the used colour side by side in
  the accent comparison's markup, then `derive`'s sentences, which the
  script puts in the one status region as it does an adjusted accent. A set
  `derive` refuses shows the reason there. A save `choice::write` refuses
  redraws the screen with the colours as posted and "Nothing was saved."
  and the reason in the status region (422); nothing is written.
- **Tests.** `theme_gallery_test`: own colours stored as `validate` returns
  them; an adjusted set shows both colours and the sentence before saving; a
  refused set keeps the saved value and shows the reason; switching back
  clears them; another site's owner is refused and CSRF is required on the
  new fields and the fragment. The `Theme accessibility` job's
  `owner-screens.spec.mjs` runs its checks with own colours on, both modes,
  390 and 1440, and a keyboard run that chooses own colours, enters a pink
  page the kernel lightens (asserting the sentence), saves and switches back.
- **Screenshots** (`docs/images/bg87b/own-colours.png`): the Colours group
  with own colours at 390 and 1440 in both modes, one adjusted set, and the
  family demo's front page after saving on Foglio and on `harbour`, light
  and dark, with a labelled tile in each of the twelve standard regions.
- **Focus not covered.** The action bar wraps to three rows at 390, taller
  than the 6rem of `scroll-padding-bottom` it had, so the job found a focused
  scheme radio under it; the padding is now 11rem.
- **Seen, not changed here.** The top bar and hero bands draw
  `--hero-fill`, a fixed dark fill the compiler keeps in both modes for the
  hero lens, so they stay dark on every palette and on own colours (the
  tiles inside them take the owner's surfaces). `harbour` links stock's
  sheet; stock's footer now reads its palette (below). The fill is not a palette
  colour.

## Part (g), first half: what this run built

**Facts rechecked on `origin/main` at `f315ca23` (2026-12-21).** As the
sections above describe them, with these differences. `[BG101]` is on
`main` (Cronaca inherits the twelve standard regions); `[BG100]` is not, so
Cronaca styles the menus the page has today and none of the six standard
menus. The `Theme accessibility` matrix is discovered from `themes/`
(BG106g), so the `cronaca` shard needed no workflow edit, only
`demo_site = "kernel"`. The kernel news demo had one post a week and no
categories, so no week held more than one discussed post. The front page's
list carried no comment counts, and a `dense` row (the `compact` lens) drew
its linked title only. `filtered_html` dropped `<caption>`.

- **Cronaca,** `themes/cronaca/`: `theme.toml`, `static/css/cronaca.css`
  and one template, `templates/lens/compact.html`, because a `dense` row
  needs markup the kernel's one line row does not have: the title as the
  kernel draws it, then a line of summary and the meta line (author, date,
  "n comments", each left out when the post has none, separated
  by a dot a screen reader reads as a comma). Public Sans for headings and
  body, JetBrains Mono for code (`font_code`); density `compact` (line
  height 1.55). The newest row's title is larger (the lead), rows sit
  between hairlines under a heavy rule, and the summary is one line from
  40rem, two on a phone. Labels (the aside's, a sidebar tile's title) are
  small capitals of the body face after a short accent bar. Tables take the
  column's whole width while text keeps its measure (a field's own children
  are held to it, a table's scroll box is not), inside their scroll box
  (below) with at most 70vh of height. Only the header row is sticky: a
  `thead`, or a first body row of header cells only, painted
  `--surface-header`, so a row's own `th` scrolls with it and nothing
  overlaps.
- **Options:** `post_list` `dense` (default), `titles`, `cards` (no image:
  Cronaca does not list `featured_images`); `header_style` `bar` (default:
  the masthead on `--surface-header` with a 1px `--border` rule under it and
  a 0.25rem accent rule over it) or `plain` (the page colour); `sidebar`
  `right` (default), `left`, `none`. From 60rem the `sidebar` region sits at
  the inline end (`right`) or start (`left`) of the index and
  `sidebar_second`, when it has tiles, on the other side, whether or not
  the `sidebar` has any (the start with `right`, the end with `left`); with
  `none` the index runs the full width and the tiles of both follow it. Below 60rem both follow the content at its full width. Grid areas exist only for a region that has
  tiles, so an empty one leaves no column.
- **Most discussed this week** (`signature = "most_discussed"`,
  `settings::Signature::MostDiscussed`). The gather system cannot count a
  week's comments without a query of its own, so the aside uses the stored
  `item.comment_count` and the post date: the front page's
  `list_promoted` now selects `comment_count` in the same statement
  (`Item::list_promoted_counted`), and the aside is the rows the page draws
  (the front page's item count, 10 by default) written in the last seven days with at least one comment, most
  first, newest first among equals, at most five, each linked with its
  count, in an `ol` under an `h2`, first in the `sidebar` region before its
  tiles. With `sidebar` `none` there is none. The rows are this site's only
  (`list_promoted` is tenant scoped) and the viewer's only (the list's access
  filter ran first). A post the list does not draw is never counted: on a
  site writing more posts a week than the front page shows, or with sticky
  posts holding some of its places, the aside can miss one. Ranking the
  whole week instead needs either a query of its own or an access check of
  rows the page does not draw, which decision 1 does not allow, so it is
  left for a later part.
- **The stored count is published comments.** (Since BG11 part 9 the column is
  gone: `comment_count` is the `public` count of `item_aggregate`.) `item.comment_count` had
  counted every comment row whatever its status, so a post with pending or
  spam comments outranked a discussed one. A migration
  (`comment_count_counts_published`) makes the trigger count status 1 only,
  following a status change, a move between items and a delete, and
  recounts every item once. The column and its readers are unchanged, so
  the previous release keeps working on the new schema.
- **Comment counts and the brief.** A list row (`listing::Row`) carries
  `comments`, from `list_promoted` or a gather row's `comment_count`. Under
  a theme with the `most_discussed` signature a `dense` list draws each row
  with a `brief` (`display::brief`): the summary
  field's text, else the body's, read in every shape a stored text takes
  (`{value, format}`, `{value}` or a bare string, the same reader the look
  uses), as plain text cut at 200 characters, the author's name and the
  count; the date is the row's `log`. It has no category: a category's
  label costs a `category_tag` read the front page's statement counts do
  not have, so the category on the meta line waits for a cached label.
  The count map is built only under that signature. Any other theme's
  `dense` list (Rivista's) builds no brief, as before.
- **Tables in text, every theme.** `display::format::scroll_tables` puts
  each outermost table of formatted text in
  `<div class="table-scroll" tabindex="0" role="region" aria-label="…">`,
  named by its own caption (a nested table's caption never names its
  parent), or "Table" without one; `base.css` scrolls it on its own
  (`overflow-x: auto`). It reads the HTML once from start to end, however
  deep the tables nest, and returns text with no table as it came. `filtered_html` keeps `<caption>` (code and
  a migration for an unedited stored row).
- **Font budget:** `font_budget_kb = 195`. The defaults load 163 KB (Public
  Sans roman 34 and italic 36, JetBrains Mono roman 93); Atkinson
  Hyperlegible Next, which every theme offers, as heading and body beside
  the code face loads 195 KB. Atkinson beside Public Sans makes three web
  families with the code face, which a write refuses ("Site fonts"), so the
  option sweep now pairs a face the family cap refuses beside the system
  stack, as it already did for one the budget refuses.
- **Palettes.** Terminale, Carta and Fosforo carry the design's key values;
  the other tokens are derived by the rules above, `--surface-header` 0.06
  lightness off the page in its own hue (darker in light, lighter in dark),
  and the state colours start from the values Foglio and Rivista shipped.
  Moved because a part (d) rule refused them:

  | Palette, mode | Token | Derived | Shipped | Why |
  |---|---|---|---|---|
  | Carta light | `text-muted`, `text-faint` | 0.50 | 0.482 | under 4.5:1 on the secondary button fill |
  | Carta light | `ok`, `warn`, `error` | 0.35, 0.50, 0.527 | 0.329, 0.496, 0.511 (Foglio Seppia's) | `error` under 4.5:1 on its message fill; `ok` under 0.08 from `error` in protanopia |
  | Carta dark | `text-muted`, `text-faint` | 0.66 | 0.665 | under 4.5:1 on the secondary button fill |
  | Carta dark | `ok`, `warn`, `error` | 0.754, 0.651, 0.665 | 0.764, 0.661, 0.675 | `warn` under 4.5:1 on its message fill |
  | Fosforo light | `text-muted`, `text-faint` | 0.50 | 0.495 | under 4.5:1 on the secondary button fill |

- **The demo:** the kernel site (Kernel Weekly) gained eight categories, a
  "Topics" index tile in its sidebar, five posts in its newest week with one
  to six comments (one holds a captioned benchmark table), and
  `recent = true`: its posts move by whole days so the newest is from the
  day before the demo is written, keeping their spacing and times of day,
  since "this week" is the current one.
- **The job:** a `cronaca` shard on the kernel site. The structural sweep
  now runs the focus check beside axe for every structural value, both
  modes, at 390 and 1440, for every theme. `most-discussed.spec.mjs`, for a
  theme with the `most_discussed` signature: the aside sits at the inline
  end beside the list at 1440, at the inline start with the sidebar left,
  after the list at 390 and 900, and is gone with the sidebar off. The
  structural sweep's 390 and 1440 passes also check reflow.
  `table-scroll.spec.mjs`, for every theme: the benchmark table's box is
  focusable, a region named by the caption, reflows, and scrolls with the
  arrow keys when it overflows; on Cronaca the table is wider than the
  text's measure and only its header row stays put when the box scrolls.
- **What the structural focus check found elsewhere.** With `post_list`
  `cards`, a card's image link drew its focus ring outside the image, where
  the card (`overflow: hidden` in `base.css`) clipped all of it but one
  edge; `base.css` now draws that ring inside the image, in every theme.
  Bolina's latest entry photo link was an inline box around a block image,
  so its ring went round empty line boxes and showed nothing; it is a block
  now. Neither changes a page at rest.
- **Tests:** `tests/most_discussed_test.rs` (this site's five most
  discussed posts of the week, most first, on either side; none older than
  a week, none without comments, none of another site's; none with the
  sidebar off, and a post with only pending comments never listed); the
  stored count through publishing, spam, an edit and deletes in the same
  file; Cronaca's palettes, signature, faces, budget and code face
  in `registry.rs`'s `the_shipped_themes_load_whole`, two table cases in the
  look catalogue, `display::format` (outermost tables only, each named by
  its own caption, siblings, an unclosed table, a multibyte caption, 500
  levels of nesting), `display::brief` (every stored text shape), and the
  recent demo shift in `generate::demo`.
- **Screenshots:** `docs/images/bg27ga/cronaca.png` (front page and a post
  in each palette, light and dark, at 1440 and 390; each sidebar value, each
  header style and the other two lists at 1440),
  `docs/images/bg27ga/cronaca-regions.png` (a labelled tile in every
  standard region, light and dark, at 1440 and 390) and
  `docs/images/bg27ga/foglio-vs-cronaca.png` (Foglio and Cronaca front pages side by
  side, light and dark).

## Part (g), second half: what this run built

Code, patches, quoted mail and long threads. As "Cronaca: technical news"
describes them, with the choices below.

- **One pass over sanitized HTML, every theme** (`content::readable`): the
  last step of a text format's pipeline (`FilterPipeline::process`, so item
  text, comments and a plugin's `filter-text` alike) and of
  `content::render_blocks`. It runs after sanitizing because no format's
  allowlist would keep what it adds, and it writes only fixed markup and a
  language name (`theme::is_language_name`). Text with no `<pre` and no
  `<blockquote` comes back as it was.
  - A `<pre>` with a line over 20 columns takes `tabindex="0"`,
    `role="region"` and an `aria-label`: "Patch", "Code: c" by its language,
    or "Code". Tabs run to the next multiple of 8, an escaped character is
    one column and a wide character two (`unicode-width`, already in the
    tree).
  - Each line of a `language-diff` or `language-patch` block is a
    `<span class="diff-line">`, with `diff-line--added`, `--removed` or
    `--hunk` by its first character, which stays in the text. The `---` and
    `+++` lines that name the files are plain, as are the message before a
    mailed patch's first hunk and its `-- ` signature; the line counts in a
    hunk's header tell them from a change that reads the same. The line
    break, a newline or a `<br>`, stays outside the span, so a copied patch
    still applies. A patch whose own markup crosses a line break is left as
    it was, and so is one past the 2,000 patch lines a text marks up: a blank
    line costs its writer a byte and the page 31. `code_block` no longer passes a
    patch through syntect, whose spans cross lines and had no colours of
    their own.
  - A `<blockquote>` is classed `quote-depth-1` to `quote-depth-6`, a deeper
    one as the sixth, before any class of its own.
- **Other themes** keep how they draw all three: the only change a reader
  meets is that a block with a long line is a tab stop with a focus ring,
  whether or not that theme wraps it, and that `base.css` draws code left
  to right on a right to left page too, where a patch's marker had moved to
  the other end of its line. A `<pre>` that holds no `<code>` and no patch
  follows the page. The page builder's rich text does not
  pass through a text format, and gets none of this.
- **Cronaca's CSS.** Code, patches and quoted mail take
  `min(100%, calc(80ch + 2rem))` in the code face. A block's inline padding
  is 0.5rem, so a line of 80 columns fits beside a patch's marker. Only a
  region stops wrapping, so a block no keyboard can reach never scrolls, and only on a
  screen, so print wraps. A patch's tints run the width of its longest line. A quote's bar is 0.25rem
  at the first depth and 0.125rem below it, with a `>` beside it on the
  quote's first line (empty alternative text), so quotes that open together
  read `> > >`.
- **Threads.** Each reply list adds 0.75rem and a hairline, to depth 6, or 3
  at 30rem and below, in place of the kernel's cards. CSS cannot put an
  element around the replies, so the kernel's `elements/comments.html` gains
  three optional includes, as it has for Pietra's avatar, and Cronaca fills
  them rather than copy the whole template: `comment-re.html` (in the
  heading: "re: " and the parent's author, or "re: a comment on an earlier
  page"), and `comment-replies-start.html` and `comment-replies-end.html`
  (`<details class="comment-thread" open>` with the summary "Thread by
  <name>, n replies", around the reply list and not the comment). The count
  is the replies on this page (`routes::comment::threads`, no query). A
  thread that started on an earlier page has no disclosure on this one.
- **The demo:** the kernel site's code heavy post gained context lines, an 80
  column line in its patch, and a quote three levels deep.
- **The job:** `code.spec.mjs`, for every theme: the regions are named,
  focusable and scroll with the arrow keys, every patch line has the class
  its marker calls for, and the quotes carry their depth; on Cronaca the patch
  fits at 1440 and scrolls at 390, and each quote has its bar and `>`.
  `threads.spec.mjs`, for Cronaca: the rules per depth, the line length and
  "re:" across the 40 comments, and the disclosure from the keyboard with
  scripts off.
- **Screenshots:** `docs/images/bg27gb/cronaca.png`.

## Part (i), first half: what this run built

**Facts rechecked on `origin/main` at `46c4a96c` (2026-12-19).** As the
sections above describe them, with these differences. The front page lists
`list_promoted` in `sticky DESC, created DESC` order, so its first row is
already the newest sticky story, else the newest; the lead takes the list's
first three rows and adds no query. `[BG101]` is on `main` (every theme
inherits the twelve standard regions); `[BG100]` is not, so Rivista styles
the menus the page has today and none of the six standard menus. The
magazine demo had ten posts over four categories, which left no category
with three stories after the lead three, so no section could fill a row.

- **`signature = "lead"`** in `theme.toml` (`settings::Signature`, a closed
  enum, inherited by a child like `titles_per_page`;
  `ThemeEngine::current_signature`). On the default front page
  (`routes/front.rs`) the first three rows of the list are drawn above it
  by `post_list::render`, in `<section class="lead-stories">` under a
  visually hidden "Top stories" `h2`: `.lead-stories__lead` holds the
  first, `.lead-stories__more` the next two, and the list's groups are made
  from the rows after them, so none appears twice. The three are drawn
  through the `summary` lens whatever `post_list` the list uses, in the same
  batch as the list (`listing::Options::lead`), so a `cards` or `dense`
  list keeps the lead's shape and runs no extra query. Every title on the page
  is then an `h3` under an `h2` (a section label, or "More stories" for a
  `cards` or `dense` list). A theme without the signature draws exactly what
  it did: the rows, the groups and the heading levels are unchanged.
- **The author sidebar.** With the lead signature and `sidebar` `right`,
  the front page puts "Latest from each author" first in the `sidebar`
  region, before its tiles: each author's newest row of the same list by
  date (the list puts sticky rows first), newest first, linked, under the
  author's name. It is built from rows already loaded, so
  an author whose latest story is not among the front page's ten is not
  named. The sidebar repeats titles from the lead and sections by design:
  it is a list of links by author, not a story.
- **Rivista,** `themes/rivista/`: `theme.toml` and
  `static/css/rivista.css`, no template of its own. Newsreader Bold headlines
  over Public Sans; three heading sizes (the lead and a post's title,
  section labels, every other headline); section labels in capitals of the
  body face at 0.08em with a rule in the accent on the inline start side and
  a hairline above; the accent only there and on links. The lead's photo
  fills the inline start half beside its headline and summary from 48rem
  (`:has()` on the photo, so a lead with none runs its words the full
  width, as it does with `featured_images` `off`); the two stories after it stand beside the lead from 75rem when
  the page has no sidebar, and in two columns under it otherwise from 48rem,
  headline and summary with no photo.
  Sections are a grid, three items a row from 60rem, two from 40rem, one on
  a phone, each label a row of its own; an item is photo, headline,
  summary, then date and byline on one line. `masthead` centres the name
  large over the navigation between a heavy and a hairline rule;
  `compact` puts name and navigation on one row. Either header names the
  site, so the front page's `h1` is visually hidden under both. With a sidebar the page is
  a two column grid from 48rem, the content spanning both rows and the
  second sidebar stacked right under the first;
  on a phone both follow the content. Every standard region has a rule in
  the sheet: tiles are plain words between rules, not cards.
- **Options:** `post_list` `sections` (default), `cards`, `dense`;
  `header_style` `masthead` (default), `compact`; `sidebar` `none`
  (default), `right`; `featured_images` `on` (default), `off`, which hides
  every list's and the lead's photos in the sheet too (the post page keeps
  its own), since the demo's stored `summary`
  lens draws its image whatever the rule. Fonts: Newsreader, Public Sans,
  Atkinson Hyperlegible Next and the two system stacks.
- **Font budget:** `font_budget_kb = 155`. The defaults load 123 KB
  (Newsreader Bold 53, Public Sans roman 34 and italic 36); the sweep sets
  Atkinson Hyperlegible Next as the body under Newsreader, 155 KB.
- **Palettes.** Edicola, Notturno and Primavera carry the design's key
  values and the rest derived by the rules, except these, moved because a
  part (d) rule or the job refused the derived value:

  | Palette, mode | Token | By the rule | Shipped | Why |
  |---|---|---|---|---|
  | Primavera light | `accent` | `oklch(0.47 0.11 165)` | `oklch(0.47 0.095 165)` | the design's value is outside sRGB |
  | Edicola, Primavera light | `text-muted`, `text-faint` | 0.512, 0.507 | 0.502 | under 4.5:1 on the secondary button fill |
  | Notturno light | `text-muted`, `text-faint` | 0.506 | 0.496 | as above |
  | Edicola, Primavera dark | `text-muted`, `text-faint` | 0.653 | 0.658 | as above |
  | Notturno dark | `text-muted`, `text-faint` | 0.645 | 0.65 | as above |
  | every light set | `ok` | about 0.52 | 0.35 | under 0.08 from `error` in deuteranopia (Foglio's value) |
  | every light set | `warn`, `error` | about 0.54, 0.555 | `error` 0.527 (Edicola 0.532); `warn` 0.517 (Notturno 0.50, chroma 0.10) | under 4.5:1 on their message fill; Notturno's `warn` also measured 4.4:1 by axe on the register page's notice |
  | every dark set | `ok` | about 0.61 | 0.749, 0.754 | under 0.08 from `error` in deuteranopia |
  | every dark set | `warn`, `error` | about 0.62, 0.64 | 0.646 to 0.651, 0.66 to 0.665 | under 4.5:1 on their message fill |
  | every set | `diff-del` | 0.03 from `diff-add` | 0.09 (light), 0.12 (dark) | as Foglio: under 0.08 apart in achromatopsia |

- **The demo:** two City stories added to the magazine ("The tram depot
  opens its doors for one weekend", no photo, and "Where the city parks its
  bicycles"), so City has three stories after the lead three.
- **The job:** a `rivista` shard in the `Theme accessibility` matrix, on the
  magazine site. `sweep.spec.mjs` also sweeps every structural value the
  theme's manifest offers, each alone: axe in light and dark at 390 and
  1440, then reflow and text spacing at 320 by 256, so Foglio's shard now
  sweeps its `post_list` and `header_style` values too. A value that
  resolves to the settings already served (the default, alone) waits for
  no change of sheet.
- **Tests:** `tests/lead_stories_test.rs` (the lead is the newest sticky
  story, else the newest; the two after it follow; none appears again in
  the list; two sticky stories lead newest first; a lead with no photo has
  no image box; stock draws none of it; the lead is three summaries under
  `sections`, `cards` and `dense`; the sidebar names each author's newest
  story once even when an older one is sticky, and nothing with the
  sidebar off), Rivista's palettes, signature and default faces in
  `registry.rs`'s `the_shipped_themes_load_whole`, and the job's
  `lead.spec.mjs`, for a theme with the lead signature: a lead with no
  stories after it keeps the whole row at 1440, and with list images off
  the lead's words take its width and no list shows a photo, a list drawn
  outside the front page included.
- **Screenshots:** `docs/images/bg27ia/rivista.png` (front page and post in
  each palette, light and dark, at 390, 800 and 1440; each header style and
  the author sidebar at 1440), `docs/images/bg27ia/rivista-regions.png` (a
  labelled tile in every standard region) and `docs/images/bg27ia/themes.png`
  (the front pages of the themes shipped on `main`, light and dark: stock,
  which has no dark scheme, Foglio, Locanda and Rivista).

## Part (l), first half: what this run built

**Facts rechecked on `origin/main` at `dbbc0b75` (2026-12-18).** As the
sections above describe them, with these differences from the task: the
owner check the customise screens use, `admin_customise::require_themer`,
also admits a network administrator, so "owner" here means either; the
session layer covers `/_theme/`, so the preview routes read the session
without a new layer, while the session index and required action layers
skipped the whole prefix and now skip only the hashed sheets
(`theme_sheet::is_public_sheet_path`): a preview is an owner's page, so a
revoked session is ended there and a password change that is owed blocks it; and BG101's
regions are on `main`, so a render's regions come from its theme. Merged
with `0e99f5e5` (BG87b): a preview carries own colours too, as Save does.

- **`POST /admin/appearance/preview`** (`routes::admin_customise`): the
  customise form's fields (`theme`, `palette`, `accent`, `accent_custom`,
  `scheme`, `colours` and the three own colours), the token in `X-CSRF-Token` (`require_csrf_header`: spent like
  any other, and the answer carries the next one for the following preview
  or the Save), from a network administrator or the request site's
  owner. The theme must be in the site's
  `available_stored` list (another site's `extra_only` theme is 404, as on
  every customise route), and the settings are what a save would store: the
  saved ones with the screen's options replaced (`Wanted::values`,
  shared with Save), checked by `choice::check_settings`, the offered and
  installed check and `ThemeSettings::validate` that `choice::write` now
  calls too. The result goes to the session under `theme_preview.<tenant>`
  as `{ "theme", "settings" }`, the settings as `to_stored` writes them, and
  the answer is 204. Nothing is written to `site_config`. Save, Save and use
  this theme, Discard and Reset each remove the key; logout flushes the
  session.
- **`GET /_theme/preview`** and **`GET /_theme/preview.css`**
  (`routes::theme_sheet`, routed before `/_theme/{name}`): the requester
  must pass the same check for the host's site (the render scope's tenant,
  as the hashed sheet uses), so anonymous, another site's owner and a
  session from another host get 403. A `path` in the page's query is 404
  until `?path=` is built, and so is the page reached as the configured
  front page, so `/` falls back to the stock front page and is never
  framed. The previewed theme is the session's
  value read back through `ThemeSettings::read`, or the site's saved theme
  when there is none. The stylesheet is `compile()` of it on every request,
  `Cache-Control: no-store, private`, and never enters the memory cache; the
  public `/_theme/{sha256}.css` answers only from the map, so the hash of a
  preview's bytes gets the site's own sheet as `private`.
- **The page.** The stock front page handler's body is
  `front::render_front_page`; the preview calls it inside
  `theme::in_preview`, a task local holding the previewed `SiteTheme`.
  Every lookup a front end render makes of its site's theme (the template
  set, settings, body classes, front page listing, stylesheets and regions)
  goes through `engine::with_site`, which answers with the preview's entry
  inside that scope and the map's otherwise, and `site_sheet_url` links
  `/_theme/preview.css` there. So the preview is drawn by the same page path
  and tiles as `/`, and a tile in a region the previewed theme does not
  declare is left out and kept, as a theme switch does. The response carries
  `no-store, private`, which the page and edge caches never store, and no
  inline style.
- **The one frame override** is as designed: `FramePolicy` in
  `security_headers.rs`, a private field and the `pub(crate)` constructor
  `FramePolicy::same_origin()`, called once, by `preview_page`.
  `inject_security_headers` removes it from the response's extensions and
  passes it to `apply`, which then sends `SAMEORIGIN` and the second policy
  `SecurityHeaders::from_lookup` builds once by replacing
  `frame-ancestors 'none'` with `'self'` in the assembled policy, report URI
  and report only mode kept. A response that is not a success is never framed,
  so an error page that replaces a failed preview keeps `DENY`. Every other
  response's headers are unchanged; a unit test checks that the preview page
  is the one caller of `FramePolicy::same_origin()`.
- **Not built here (BG27lb):** `?path=`, link rewriting in the preview, and
  the frame on the customise screen. A site whose `site_front_page` names a
  path previews the stock front page (its promoted items) until then. The
  preview renders in the site's default language, since `/_theme/` is
  outside language negotiation.
- **Tests** (`tests/theme_gallery_test.rs`, whose app now loads
  `bg101_themes` too): a preview checked like a save and kept only in the
  session, with its sheet never on the public URL nor in the memory cache;
  both preview routes refused to anonymous and to another site's owner; the
  preview page as the front page in the unsaved theme, its regions the
  previewed theme's, with `SAMEORIGIN` and `frame-ancestors 'self'`; every
  route the source registers, requested with an owner session that holds a
  preview, sending `DENY` and `frame-ancestors 'none'`
  (`route_walk::registered_routes`, the walk `permission_route_walk_test`
  already used, now in `tests/common/route_walk.rs`); Save, Discard and logout ending the
  preview; and the preview post in the cross site and CSRF tests. The
  `security_headers.rs` unit tests cover the override, a route set
  `X-Frame-Options: SAMEORIGIN` overwritten with `DENY`, and report only mode
  keeping the report URI. Further tests: `?path=` refused, the preview
  configured as the front page leaving `/` unframed, and a session whose
  index entry is gone ended on its next preview request; logout is checked
  with the signed out session's own cookie. `theme_sheet_test` no longer expects
  `/_theme/preview.css` to be 404.

## Part (h), first half: what this run built

**Facts rechecked on `origin/main` at `f72830d7` (2026-12-21).** As the
sections above describe them, with these differences from the task. Bolina
(part (h), second half) landed first, and the `Theme accessibility` job now
finds its shards from `themes/*/theme.toml`, so Pietra's shard needed no
workflow edit. BG101's regions are on `main` and BG100's menus are not, so
Pietra styles the twelve standard regions and leaves menus as they are. A
list row's template had no author or date, so the `full` list drew no
byline at all; the kernel keeps no picture of an account (the demo's
`users.data.avatar` is a file id no page reads); and the front page's rows
carried no comment count until Cronaca (BG27ga) made `item.comment_count`
count published comments and loaded it with the list.

- **Bylines for every theme's rows.** `listing::render_row` gives a row
  template `author` (the name and, for a viewer who may see profiles, the
  page), `item.created` and `item.comment_count` (published comments, when
  the list loaded the count), all already on the row: the front page loads
  its authors in one lookup for the whole list, so no statement is added.
  A theme that does not read them draws exactly what it drew.
- **A comment avatar hook.** The kernel's `elements/comments.html`
  includes `elements/comment-avatar.html` with `ignore missing` at the
  start of each comment; the kernel ships none, and the include trims its
  whitespace, so stock and every other theme render byte for byte as
  before.
- **Whom a shallower reply answers.** The thread's context now gives every
  reply its parent's author (`in_reply_to`, or `in_reply_to_earlier_page`)
  from depth 1, not only from depth 4, read from the comments already on
  the page with no lookup. The kernel's template still prints it from
  depth 4, and after it includes `elements/comment-in-reply-to.html` with
  `ignore missing`, trimmed as the avatar hook is, for a theme that says it
  sooner.
- **One parse fewer for each theme's templates.** Every theme loads the
  stock templates again under its own, and `build_tera` parsed each file
  once to name a file that does not parse (B138) and again to load it (a
  display template a third time, for its lint). It now loads first and
  parses file by file only when loading fails, with the same errors;
  building the shipped themes' engines took 1.2 s instead of 2.6 s in a
  debug build. A fifth theme had made each `trovato theme set` in the
  Theme accessibility job about 4 s slower on CI, 62 times a shard, and
  pushed Bolina's shard to its 30 minute limit; with the change the
  command uses 1.6 s of debug CPU with five themes, against 2.6 s with
  four before.
- **Pietra,** `themes/pietra/`: `theme.toml`, `static/css/pietra.css` and
  nine template files. `macros/pietra.html` holds the avatar (the writer's
  initials, first and last word, on `--surface-quote` in a 2.5rem circle,
  hidden from assistive technology, which reads the name beside it) and the
  byline (avatar, the name in the body face's semibold, linked when the
  viewer may see profiles, the date in muted text with a `datetime`).
  `lens/full--in-list.html` is a story in the `full` list and
  `lens/full.html` the story on its page (`lens/full--blog.html` includes
  it, since the kernel's own `full--blog.html` would otherwise win for a
  `blog` post), sharing `lens/_photo.html` and `lens/_body.html`: for a
  `stack` lens the `field_image` field drawn first as the lead photo, then
  the title, the byline and every other part of the lens; any other layout
  is drawn by the kernel's `lens/_regions.html`, its photo in its own
  region. A story without `field_image` has no photo slot, and an image in
  its body stays where the author put it, so no image shows twice. The post
  page keeps the kernel's read count and log cell hook. A list story with
  published comments ends with "Comments (n)", the thread heading's own
  words, linking to `#comments` on its page; a story with none has no link,
  since the row does not know whether its type takes comments. Nor has a
  story whose thread is not shown (comments hidden by the item or its type,
  or the comments plugin off): the kernel gives such a row no
  `item.comment_count`, read from the cached type with no statement added.
  `elements/comment-avatar.html` puts the avatar beside each comment,
  `elements/comment-in-reply-to.html` says whom a reply at depths 1 to 3
  answers, and `comment-page.html` is the kernel's comment pages with the reply page's
  heading "Reply to <name>" and the form in a `section` labelled by it.
- **The front page** keeps the kernel's `full` list: sticky stories
  first, then the newest, each whole, up to the listing's limit and with no
  further pages, as the promoted list is under every theme. The
  `centered` header names the site, so the front page's own `h1` is kept for
  assistive technology but not shown. `photo` draws as `centered` until the
  site uploads a header image (part (j)).
- **The lead photo** keeps its own ratio and is never cropped: it is fitted
  (`object-fit: contain`) inside a box the width of the text and 3:2, at
  most 70vh tall. The kernel stores no image size, so a box the photo's own
  shape could not be drawn before the file arrives, and the job's layout
  shift limit (0.01) would fail; a landscape photograph fills the box.
  The words under it (title, byline, body) are at the site's measure
  (`line_length`), centred in the column the photo spans.
  `featured_images` off hides the photo in lists only; the story's page
  keeps it, as the setting's contract says. No class names the content
  type: the kernel's lenses add `--<type>` suffixes, Pietra's do not.
- **Comments as a conversation.** Each comment is a grid: the avatar at
  the inline start, the name, date and words beside it. Above 30rem a
  comment to depth 2 is a `--surface` card holding its replies, indented
  by the avatar's width and set off by a hairline, so a reply sits inside
  the card it answers; a depth 3 comment is a card of its own inside its
  parent's, and every deeper reply a sibling card under it at the same
  indent with the kernel's "In reply to <name>" above its body, which
  Pietra shows at every width. At 30rem and below no card holds another:
  each comment is its own card, indented 1rem a level up to depth 3, and a
  reply at depths 1 to 3 says "In reply to <name>" above its body too
  (hidden above 30rem, where the card it sits in says it). A reply whose
  parent is on an earlier page of the thread has no such card, so its "In
  reply to a comment on an earlier page" shows at every width. A comment's
  links wrap, so all three stay inside the narrowest nested card. This is the
  kernel's nested list with CSS (`:has()` on the depth classes), so a
  screen reader still hears each reply's level.
- **No sidebar option.** Tiles placed in `sidebar` or `sidebar_second`
  come after the story as soft cards, the first region then the second; a
  page with none has nothing there. Every other region is a card or a quiet
  centred band on the palette's surfaces, in both modes.
- **`figure.pair`**, two photographs side by side above 40rem and one over
  the other below, each 3:2, the caption under both.
- **Fonts.** Fraunces headings (roman, 29 KB) over Source Serif 4 roman and
  italic (77 and 60 KB): 166 KB. `font_budget_kb = 190`, so an owner may
  also set Atkinson Hyperlegible Next headings over Source Serif 4 (186 KB),
  which the token sweep checks. Fraunces ships one weight, so the comment
  heading, which holds the date, is in the body face.
- **Palettes.** Travertino, Cotto and Oliveto carry the design's key values
  (Travertino's own light surface included) and every other token derived
  by the rules under "The seven themes"; `--warn` and `--error` at the
  lightness giving 5:1 on `--surface-code`, `--warn` at chroma 0.106 in the
  light sets (0.105 in Cotto) and 0.12 in the dark, `--error` at 0.16.
  Moved, because a part (d) rule refused the value:

  | Palette, mode | Token | By the rule | Shipped | Why |
  |---|---|---|---|---|
  | Travertino, Cotto, Oliveto light | `text-muted`, `text-faint` | L 0.502, 0.499, 0.500 | L 0.492, 0.489, 0.490 | 4.45, 4.47, 4.45:1 on the secondary button fill |
  | Travertino, Cotto, Oliveto dark | `text-muted`, `text-faint` | L 0.668, 0.661, 0.661 | L 0.673, 0.666, 0.666 | 4.46, 4.48, 4.47:1 on the same fill |
  | every light set | `ok` | about `oklch(0.495 0.11 145)` | `oklch(0.34 0.105 145)` | as Bolina: under 0.08 from `error` in protanopia |
  | Cotto light | `ok` | `oklch(0.34 0.105 145)` | `oklch(0.33 0.103 145)` | still 0.079 from `error` in protanopia; chroma to the gamut |
  | every dark set | `ok` | about `oklch(0.645 0.12 145)` | `oklch(0.78 0.12 145)` | as Bolina: under 0.08 from `error` in deuteranopia |
  | every light set | `diff-add`, `diff-del` | 0.03 apart | 0.09 apart | as Foglio: 0.03 apart leaves `diff-del` out of gamut |
  | every dark set | `diff-add`, `diff-del` | 0.03 apart | 0.12 apart | as Foglio: 0.012 apart in protanopia |

- **The job.** The `pietra` shard runs every check of the job on the
  family journal (front page, search, login, register) and the shared
  thread and code pages, in the three palettes, light and dark, at 390 and
  1440; the structural sweep covers `post_list`, `header_style` and
  `featured_images`. `conversation.spec.mjs`, in the `pietra` shard only,
  checks the six deep thread: a reply to depth 3 inside its parent's card
  at 1440, every card a sibling at 390, no card past the screen's edge at
  either width, "In reply to" shown from depth 4 at both and from depth 1
  at 390, and the owner's three links inside each card at 481; then the
  story page's words at the narrow and wide measures, and its lead photo kept with `featured_images` off while the front page's are
  hidden.
- **Tests.** `theme/pietra_tests.rs` (Pietra loads with its options,
  palettes and font budget; the byline draws the avatar, the writer and the
  date in every story template; a story without `field_image` has no lead
  photo and no image twice; each comment carries its writer's initials; the
  reply page holds its form in the section "Reply to <name>" names; a reply
  at depths 1 to 3 says whom it answers; a list story with comments links
  to them and one without does not; a story page shows its read count; no
  class names the content type), which builds Pietra's templates once a process and keeps its
  helpers' names its own so the flake gate selects only the theme tests,
  and `display/catalogue_tests.rs` (a row template reads `author`,
  `item.created` and `item.comment_count`).
- **Not built here:** the header image (part (j)); a picture for an
  account (the demo's `users.data.avatar` is a file id, and drawing it
  would need its file looked up on every page that shows the writer); a name on the inline reply form,
  which the kernel's `comment-reply.js` labels with the comment's id for
  every theme; Pietra's styling of the six standard menus, which BG100
  adds to every theme when it lands.

## Part (h), second half: what this run built

**Facts rechecked on `origin/main` at `98e7c2e3` (2026-12-19).** As the
sections above describe them, with these differences from the task: Foglio
was then the only shipped theme, and Locanda and Rivista landed beside
this work, so Bolina is the fourth shard of the `Theme accessibility` job;
BG101's regions are on `main` and BG100's menus are not, so Bolina styles
the twelve standard regions and leaves menus as they are. The demo's
sailing log had no categories, so it had no trips for a trip index; the
seed now gives it three.

- **The log cells, for every theme.** `display::log::Log` holds what a log
  entry shows beside its title: the date (`YYYY-MM-DD`), its weekday and the
  date as the render's language writes it, the place (`field_place`, else
  the item's first category the viewer may read), the conditions
  (`field_conditions`) and a map link. Every list row's template
  (`listing::render_row`) and the post page get it as `log`; a theme that
  does not read it draws exactly what it drew. The category is read only
  for a `log` list with a post that has no place, through the loader
  `sections` already uses (`post_list::shape_groups`): every uuid such a
  post's fields hold is a candidate (a category reference, but also a file
  or a referenced item, since the list has no field definitions to tell
  them apart), and when there is any, one batched `category_tag` read
  loads them, its vocabularies' access decided from the category cache.
  A placeless post holding no uuid costs nothing. So the sailing front
  page, and every page `performance_test` counts, runs no new statement,
  and a Bolina `log` list holding a placeless post with any uuid runs that
  one statement per list. A list that draws no row templates (a feed)
  formats no log. The post page reads `field_place` only, with no
  category fallback, since it makes no term load of its own.
- **The map link** is built by `log::Position`, a private type: `parse`
  takes `field_position` only as two plain decimals (`-?digits[.digits]`)
  separated by a comma, latitude within 90 and longitude within 180, and
  `map_url` writes `https://www.openstreetmap.org/?mlat=<lat>&mlon=<lon>`
  from the numbers, never the text. Anything else (an exponent, `NaN`, a
  sign other than minus, a third number, any other character) is no link.
  It is a plain link: the page asks nothing of another host and the CSP is
  unchanged.
- **The newest post, for a signature.** `post_list::render` returns
  `latest`: the most recently written row (a list puts sticky posts first,
  whatever their age), with its title, address, log and the first `image`
  look its row drew that holds exactly one image (an image URL, a gallery
  or a carousel is none), and no image when `featured_images` is `off`, and the front page puts
  it in the context. The kernel's `page--front.html` and the `full` lens
  templates include `elements/latest-entry.html` and `elements/item-log.html`
  with `ignore missing`: the kernel ships neither, so stock and every other
  theme render as before, and a theme that ships them draws its signature
  and its post log line there.
- **Bolina,** `themes/bolina/`: `theme.toml`, `static/css/bolina.css` and
  three templates. `lens/summary.html` is the log row: the row's fields as
  the kernel draws them, then a line of its log cells, each left out when
  the entry has none (and the line when it has none), with a visually
  hidden "; " between cells so a screen reader pauses where the visible
  "·" or the column stands. Being the theme's `summary` template, every
  summary on a Bolina site carries the log line, but only a `log` list
  lays it out as a row: a summary in any other listing keeps every field
  its lens draws, with the line under them, and a log row keeps its title
  whether its lens draws it as the title or as linked text. On desktop the date
  is a column of its own (weekday over date, tabular figures), the title
  above the place and conditions, the 4.5rem square thumbnail at the row's
  end, one rule between rows; on phones the three cells are one line, then
  the thumbnail, then the title. A row with no photograph has no
  thumbnail track, so its title takes the width. The row's own date, author, teaser text and
  "Read more" give way to the cells. `elements/latest-entry.html` is the
  latest position strip: a band on `--surface` above the log, whichever
  list style is chosen, with the newest entry's photo at the inline start
  (3:2, half the band) beside its place, title, date and conditions on
  desktop and above them on phones, and no photo slot when the entry has
  none. The strip repeats the newest entry, which also heads the log, as
  the design asks. `elements/item-log.html` puts the place, the conditions and the map
  link under a post's title. A post's words sit at `--measure`; its lead
  photo and every figure in its body break out to `min(100%, 72rem)` of the
  main column (a container query, so a sidebar narrows them too), captions
  under them in muted text at the measure. The header is the site's name
  and navigation on the page colour over one rule; `photo` draws the same
  until the site uploads a header image (part (j)). The sidebar option places the
  `sidebar` region: `right` sets it beside the main column from 48rem, the
  second sidebar under the first, and `none` (and every phone) puts both
  after the content at full width; a page with no sidebar tile has no
  sidebar column. The top bar and hero bands are `--surface-header` with a
  rule, so they follow the palette in both modes instead of the kernel's
  fixed dark fill.
- **The trip index** is a tile in the `sidebar` region. The seed gives the
  sailing log three trips (Corsica in May, Gorgona in September, the
  Cyclades in October) and, from a site's `index` label in
  `assets/demo/themes.toml`, a `custom_html` tile listing its categories,
  each linked to its first entry and followed by its number of entries.
  Bolina draws a sidebar list as rows with the count at the end. The tile
  is content, so the sailing site shows it under every theme.
- **Fonts.** Atkinson Hyperlegible Next headings (roman, 49 KB) over
  Literata roman and italic (98 and 99 KB): 246 KB, so `font_budget_kb =
  250`, the most a theme may declare, with the reason in `theme.toml`.
- **Palettes.** Bonaccia, Maestrale and Tramonto carry the design's key
  values and every other token derived by the rules under "The seven
  themes". Moved, because a part (d) rule refused the value:

  | Palette, mode | Token | By the rule | Shipped | Why |
  |---|---|---|---|---|
  | Bonaccia light | `accent` | `oklch(0.5 0.11 230)` (the design's) | `oklch(0.5 0.098 230)` | outside sRGB; chroma reduced to the gamut |
  | Tramonto light | `accent` | `oklch(0.52 0.12 40)` (the design's) | `oklch(0.51 0.12 40)` | 4.42:1 on `--surface-quote` under deuteranopia |
  | Bonaccia, Maestrale, Tramonto light | `text-muted`, `text-faint` | L 0.507, 0.511, 0.501 | L 0.497, 0.501, 0.491 | 4.43, 4.40, 4.44:1 on the secondary button fill |
  | Bonaccia, Tramonto dark | `text-muted`, `text-faint` | L 0.661, 0.668 | L 0.666, 0.673 | 4.47, 4.45:1 on the same fill |
  | every light set | `ok` | about `oklch(0.495 0.11 145)` | `oklch(0.34 0.105 145)` | under 0.08 from `error` in protanopia (Bonaccia, Maestrale), 4.47:1 on its own fill (Tramonto) |
  | every dark set | `ok` | about `oklch(0.645 0.12 145)` | `oklch(0.78 0.12 145)` | under 0.08 from `error` in deuteranopia, 4.48:1 on its fill (Tramonto) |
  | every light set | `diff-add`, `diff-del` | 0.03 apart | 0.09 apart | as Foglio: 0.03 apart leaves `diff-del` out of gamut |
  | every dark set | `diff-add`, `diff-del` | 0.03 apart | 0.12 apart | as Foglio: 0.012 apart in protanopia |

  Each move was checked by putting the rule's value back alone: every one
  is refused by discovery, so none is kept without a failing rule.

- **The job.** The `bolina` shard runs every check of the job on the
  sailing log (front page, search, login, register) and the shared thread
  and code pages, in the three palettes, light and dark, at 390 and 1440.
  The structural sweep (Rivista's, above) covers Bolina's `post_list`,
  `header_style`, `sidebar` and `featured_images` values. A face the
  font budget refuses beside the theme's other default face (Source Serif
  4 headings over Literata come to 274 KB) is a pair no owner can save, so
  the token sweep sweeps it beside the system stack instead. With a fourth
  theme's checks the shard ran past the job's 30 minutes: 57 settings
  changes each set the three demo sites one after another, about 15 s a
  change in CI. `useSettings` now sets the sites at once, which took the
  shard from 18.3 to 10.3 minutes locally for every theme's checks.
- **Tests.** `display/log.rs` (each cell read and a missing one left out,
  the place falling back to the category; the map link from every valid
  position and from no malformed one, a hair past either limit included),
  `display/post_list.rs` (the strip's post is the newest, not a sticky one
  listed first; its photograph is one image drawn by the `image` look),
  `display/catalogue_tests.rs` (a row
  template reads `log`), `theme/bolina_tests.rs` (Bolina loads with its
  options, palettes and font budget; its log row and strip draw their cells
  and leave out what an entry lacks, the strip's photo first), and the
  job's `log-rows.spec.mjs`, in the `bolina` shard only (a row without a
  photograph has no thumbnail track at 390 and 1440; a linked text title
  stays the row's link; a summary outside the log keeps its fields).
- **Not built here:** the header image (part (j)); Bolina's styling of the
  six standard menus, which BG100 adds to every theme when it lands; the
  first body image as a teaser's or the strip's photograph when a post has
  no `field_image` (above, "Content fields themes read"). The kernel's list
  image rule takes a File field only, for every theme, so that fallback
  changes Foglio's and stock's cards as well and belongs to the change
  that builds it for all of them.

## Part (j): what this run built

BG27j. The logo, the dark mode logo, the header image and the favicon, from
the appearance page to every theme's header. Tests:
`crates/kernel/tests/theme_uploads_test.rs` and
`tests/admin-a11y/specs/theme-images.spec.mjs`.

- **One check.** `crates/kernel/src/theme/uploads.rs` holds the rules for a
  slot (`judge`). Every write runs it inside its own transaction, under the
  site's theme lock, and every read runs it again: the theme map resolves each
  site's images when it is built, so a page shows only images that pass. Whose
  media item it is, beyond being the site's, is asked on a write only.
- **The write paths**, each of which goes through that check: the images form
  (`uploads::save`, by the tool `theme_images_set`); the customise screen's
  Save, Save and use, and Reset; `trovato theme set --settings` (all through
  `choice::write_by`); and a configuration import, for the default site and
  for `--site`, which saves settings that name images after the items they
  may name, and checks only the image settings: the rest is read leniently, as
  before, and a theme not installed yet is not known to lack the header image.
  The customise screen's saves and its Reset keep them.
- **The form** is a section of `/admin/appearance`, "Logo and images", and of
  the customise screen's Header and images group, for the theme the site wears. It posts to `/admin/appearance/images`. The header
  image is there only in a theme that lists `photo`. Uploading one
  also sets the theme's header style to `photo`, the one that shows it; Reset keeps the style with the image.
  Changing only the words describes the same media item again, as a revision, which for an image someone
  else added takes the right to edit it. With the Media plugin
  off there is no type to make an image of, and the section says so.
- **Serving.** A theme image is granted in `ItemService::file_access`, which
  the file route and the image style route ask: the theme map says which files
  may be one, and the rows at that moment say which theme the site wears and
  whether its settings still name the file. The answer also says that the file
  is a theme image, so a download already let through keeps its private
  `Cache-Control` when the logo is replaced meanwhile. So a replaced logo, or
  one of a theme no longer worn, stops at once on every server, and a new one starts on
  another server when that server's map is rebuilt, moments later. A header
  image is served while it is stored for the current theme, also when another
  header style is chosen and no page prints it.
- **Templates.** `elements/site-logo.html` is what the link to the front page
  holds and `elements/header-image.html` is the photo, below the header's own
  rows and its `header` tiles, above `navigation`. A template asks
  `site_images()` for them: `logo`, `logo_dark`, `header_image` and
  `favicon`, each null or `src`, `mime`, `width`, `height` and `alt`. It is
  empty in the administration, which keeps its own mark and favicon. Which of
  the two logos shows is CSS alone, on the same selectors a palette's dark
  colours use.
- **Locanda's front page** leads with a photo of its own, on a ground that is
  dark in both modes. When it has one, the header image is left to the other
  pages, and the header shows the dark mode logo or the name.
- **For part (o).** Its plan counts every retained revision of a site theme as
  a use of an image. This part does not: a replaced media item goes when
  nothing live uses it, and an earlier revision brought back shows no image in
  its place. Part (o)'s editor has to keep what its revisions name before it
  offers a restore.
- **Not built here:** choosing an image the site already has.

## Locanda: a base theme for local venues

*Added by B244a.* For a place people visit: a farm stay, a small hotel, a
restaurant, a shop. Its visitors come with three questions (is it open, where
is it, how do I book) and a fourth that decides them (does it look like
somewhere I want to be). Every theme above leads with a list of posts;
Locanda leads with a photograph and the answers, and keeps the news last.

**Survey.** Read for this design: the sites of small hotels and guest
houses, independent restaurants and Italian farm stays (agriturismi),
looked at on a phone first. Worth copying: one large photograph of the place
before anything else; the opening hours and the address within a thumb's
reach of the top; a booking action that never has to be hunted for, often a
bar at the foot of a phone screen; a short list of rooms or dishes with
prices in plain text; a small gallery. Worth avoiding: a slideshow that
moves by itself and hides the one photo that mattered; text set over a busy
photo with no ground behind it; hours and menus published as images or PDFs
nobody can read or zoom; an embedded map that loads a third party's
scripts and cookies before the visitor has asked for directions; a booking
widget that is the only way to find the phone number. Nothing here is
copied from any of them: the layout, the artwork and the code are Locanda's
own.

**Front page, in order:** the hero (the photo, the site name as the page's
one `h1`, the slogan), then tiles in the `hero` region; a key facts line;
the hours and the address side by side (stacked on a phone); the `content_top`
region, where a venue places its price list and gallery tiles; the latest
news, the promoted items, if there are any; `content_bottom`. Every block is
left out when its source is empty, never drawn as an empty box.

### Decisions

- **Mechanism.** Built like every base theme: `theme.toml` with its options,
  defaults, three palettes and fonts; `static/css/locanda.css`, custom
  properties and component rules; template overrides only where the markup
  must differ (listed under "What B244a built"). No new setting type and
  nothing generated; one new top level manifest key, `lead_photo` (see the
  hero), beside `titles_per_page`.
- **Venue details come from one site variable, `venue`.** The settings
  schema has no free text or URL kind (every setting is an enum, a bounded
  number, a colour or an upload), and adding one is out of bounds, so the
  address, phone, opening hours, key facts and booking link are one JSON
  value in `site_config` under the key `venue`, per site. It joins
  `SITE_SHOWN_KEYS` (read by the query that already loads the site's name
  and slogan on every page, so no statement is added) and `SITE_CONFIG_KEYS`
  (so `trovato config import --site` and `config export --site` carry it).
  The kernel reads it in `theme::venue` into a plain view for templates and
  never passes a stored string to CSS or a class name:

  ```json
  {
    "facts": "Six rooms, breakfast from 7:30, a pool among the olives",
    "address": "Podere Le Fontanelle\nStrada di Vagliagli 12\n53019 Castelnuovo Berardenga SI",
    "phone": "+39 0577 000 000",
    "hours": [{ "days": "Monday to Saturday", "time": "8:00 to 20:00" }],
    "book": { "url": "/book", "label": "Book a stay" }
  }
  ```

  Any text may instead be an object of language codes (`{"en": "…", "it":
  "…"}`), read in the page's language, then the site's default language,
  then the first by language code. A field that is missing, empty or does
  not parse is left out with its block. The book `url` must be a local path (`/`, never
  `//`) or an `https://` or `http://` address; anything else is dropped, so
  `javascript:` never reaches an `href`. The phone's `tel:` and `sms:`
  addresses keep only a leading `+` and digits.
- **Map links, no map.** The address renders as text with two links:
  `https://maps.apple.com/?daddr=<address>` and
  `https://www.openstreetmap.org/search?query=<address>`, the address
  percent encoded (every byte outside the unreserved set) by the kernel, then
  autoescaped by the template. No embedded map, no request to another host
  at page load, no CSP source.
- **The book slot.** When `venue.book` has a usable `url`, a solid accent
  button labelled with its `label` (default "Book", translated) sits at the
  inline end of the header on every page; below 48rem the header button is
  hidden and the same action is the first cell of a bar fixed to the foot of
  the viewport, beside Call and Message cells when a phone number is set.
  Plain links, no script. The two have different accessible names (the bar's
  says it is the quick actions bar's), and the bar is a `nav` labelled
  "Quick actions". Booking takes half the bar; its label wraps to at most
  two lines (longer is cut on screen, the whole label still the link's
  name), and the bar's height scales with the reader's text size, so the
  label never leaves it. With no usable `url` nothing renders. While the bar shows,
  the page keeps its height free at the bottom (`padding-block-end` on the
  body, `scroll-padding-block-end` on the root) so it never covers
  `footer_bottom` or a focused control.
- **The hero.** With `header_style = "photo"` (the default; `plain` turns
  the photo off and keeps the name on its palette band, the page's `h1`)
  the front page opens with one full width photo: the image field of the
  front page's lead item, the newest sticky promoted item, which then leaves
  the news list so its photo is not shown twice. A theme says it draws that
  photo with `lead_photo = true` in `theme.toml`, inherited by a child; only
  then does the `photo` header style lift the lead out of the list, since in
  other themes `photo` means the uploaded header image and their front page
  would otherwise lose its sticky item. The photo is
  60% of the viewport height on a phone and 70% from 48rem, never more than
  85% (`svh` units, so a phone's toolbar does not change it), cropped with
  `object-fit: cover`. The kernel stores no file's width or height, so the
  box is sized by the viewport, never by the image, and nothing moves when
  it arrives. Its foot fades
  through a gradient into a fixed dark ground on which the white headline
  and slogan sit: the gradient is drawn on the photo, the words on the
  ground below it, so the headline keeps at least 7:1 whatever the photo, and
  the job's rule that no text box intersects an image holds (see "Uploaded
  images": no theme places text on a photograph). On the front page the
  header drops its own surface and takes the same ground, so header and
  hero read as one dark block. Without a lead photo the hero is a plain
  palette band with the site name, never a broken image. A carousel gather
  tile placed in the `hero` region renders right after the photo, or as the
  hero when there is no photo. The lead's image is resolved in the listing's
  own file lookup, so the front page runs no extra statement while its list
  shows images (Locanda's `cards`).
- **Price list and gallery.** A price list is a gather of items drawn with
  the `list` spread, each row through Locanda's `compact` lens template for
  items of type `price`, as a definition list: the title (`dt`), then the
  body as its short description and `field_price` (`dd` each). The gallery is
  the kernel's `gallery` spread. Locanda styles both; no plugin, no new
  spread, no new lens.
- **Palettes.** Three original palettes, light and dark each: *Pietrasanta*
  is neutral (a cool grey ground, a deep teal accent), *Cotto* warm (a stone
  ground with a terracotta accent) and *Oliveto* warm (a cream ground with an
  olive accent). Every value passes the part (d) rules in both modes; a value
  that fails is moved and listed under "What B244a built", never the check.
- **Fonts.** Public Sans for body and labels, and for headings by default;
  Fraunces (bundled, 29 KB) or the system serif for a serif heading
  (`font_heading`). Fraunces headings over Public Sans load 99 KB, inside
  the 120 KB budget. The list is Public Sans, Fraunces, the system sans and
  the system serif: every face in it must fit beside the default in either
  role, and Newsreader (123 KB as a heading over Public Sans) and Atkinson
  Hyperlegible Next (136 KB as the body) do not.
- **Regions and menus.** Locanda keeps the standard twelve regions and adds
  none. Each is styled in its character, light and dark, phone and desktop:
  the top bar and hero bands on the dark ground, sidebars as quiet cards that
  stack under the content below 48rem, the footer rows in the footer's
  three column grid beside the address and hours (on every page but the
  front, which shows them in its body), which collapses with no
  empty column when a region is empty. The six standard menus are
  `[BG100]`'s and are not on `main` yet; that run adds them to every theme.
- **A venue site is a child.** A farm stay's own look is a theme with
  `base = "locanda"`: it inherits every option, palette, region and
  template, adds palettes, sets defaults, and overrides only the partials
  it must. The header wordmark is its own partial
  (`locanda/wordmark.html`) so that a child can replace the name with its
  own lettering without copying the header. The test fixture
  `locanda_child` is the worked example.

### What B244a built

**Theme files.** `themes/locanda/theme.toml` (options, defaults, the three
palettes, a 120 KB font budget), `static/css/locanda.css` (14 KB) and these
template overrides, each because the markup must differ, not only its look:

- `page.html`: a copy of stock's, since a theme's template replaces stock's
  of the same name and cannot extend it. It differs in four places: the
  wordmark is the `locanda/wordmark.html` partial, in its own block so the
  slogan beside it is not the sentence the link sits in; the book button
  after the navigation; the address and hours in the footer, in a block
  the front page empties since its body shows them; the quick
  actions bar before the logout form.
- `page--front.html`: extends `page.html` and replaces the hero, content
  (keeping the breadcrumb region's tiles, as stock's page does) and footer
  venue
  blocks with the front page order above.
- `locanda/wordmark.html`, `locanda/address.html`, `locanda/hours.html`,
  `locanda/bar.html`: partials, so the front page and the footer share one
  address and one hours list, and a child replaces one piece without copying
  the page.
- `lens/compact--price.html`: the price row as a definition list, its
  classes fixed in the template, never taken from the item.

**Kernel.** `theme::venue` reads the `venue` site variable into the view the
templates use; `inject_site_context_for` adds it as `venue`. `venue` joins
`SITE_SHOWN_KEYS` and `SITE_CONFIG_KEYS`; a network level `venue` row is
never shown on a site, since a venue is one place. The front page, when the
site's theme declares `lead_photo` (`ThemeSchema::lifts_lead_photo`, carried
in the theme map as `SiteTheme::lead_photo`) and its `header_style` is
`photo`, lifts the lead sticky item out of
the promoted list and resolves its image in the listing's own file lookup
(`also_files` on `display::listing::Options`), so `front_hero` costs no
statement. Should that file prove not to be an image the viewer may be
served, the list is drawn again with the lead in it, so no item goes
missing; only that case pays for a second lookup. No other theme declares
`lead_photo` (Foglio offers only the `plain` header style), so every other
front page is unchanged.

**Palette values moved** to pass part (d), each from the first draft:

| Palette | Mode | Token | Draft | Shipped | Why |
|---|---|---|---|---|---|
| Pietrasanta | light | accent | `oklch(0.45 0.09 200)` | `oklch(0.45 0.07 200)` | outside sRGB |
| Cotto, Oliveto | light | ok | `oklch(0.344 0.108 145)` | `oklch(0.329 0.103 145)` | 4.36:1 on its fill |
| Cotto, Oliveto | light | warn | `oklch(0.51 0.107 75)` | `oklch(0.496 0.104 75)` | 4.36:1 on its fill |
| Cotto, Oliveto | light | error | `oklch(0.525 0.16 25)` | `oklch(0.511 0.16 25)` | 4.36:1 on its fill |
| Cotto, Oliveto | dark | ok | lightness 0.766 | 0.764 | 4.50:1 on its fill, under the rule |
| Cotto, Oliveto | dark | warn | lightness 0.654 | 0.661 | 4.50:1 on its fill, under the rule |
| Cotto, Oliveto | dark | error | lightness 0.668 | 0.675 | 4.50:1 on its fill, under the rule |

**Font bytes.** A pair loads the heading's roman and the body's roman and
italic. Public Sans is 34 KB roman and 36 KB italic: 70 KB by default.
Fraunces headings add 29 KB (99 KB); the system faces add nothing. The
Theme accessibility job's option sweep sets each listed face beside the
defaults, which is why Newsreader and Atkinson Hyperlegible Next, drafted
into the list, left it: beside Public Sans they load 123 KB and 136 KB.

**Demo.** The `venue` site in `assets/demo/themes.toml` (Podere Le
Fontanelle, in English and Italian), its price items (a new `price` item
type in the themes demo) and gallery photos (the demo's existing CC0
photos), two gathers and two tiles under `assets/demo/venue/`, and the
Italian strings in `assets/demo/it.po`. The tiles are placed on the front
page only (`visibility.paths: ["/"]`, which the front page is in every
language), so no other page runs their gathers, and each gather hides its
tile when it has nothing to list (`wrapper.hide_empty`). The venue's facts,
hours, address and booking label are in both languages; its posts, prices
and the tiles' labels are English only, as tile labels have no translation
yet. `tests/theme-a11y/scripts/seed-site.sh` imports the gathers, tiles and
strings after `trovato generate --demo themes`, as `config import` and
`locale import` do for any site.

**Checks.** `locanda_test` (loads, contrast of the headline on the hero
ground, every empty block left out, every standard region on the front page,
map links, a hostile address, the book slot, the demo's tiles front page
only and hidden when empty, a child theme), the `lead_photo` unit test in
`theme::settings`, and the `locanda` shard of the Theme accessibility job,
whose `venue.spec` checks the front page in English and Italian at 320, 390
and 1440, scripts on and off: served in its language, the photo and
headline in view, the book button in view without scrolling, both map
links, the price list and gallery present (and absent from the booking
page), no sideways scroll, the bar never covering the footer, axe in both
modes; and the phone bar at 320 with the largest text, its Italian label
inside the button.

**How a venue becomes a child.** Make `themes/<venue>/theme.toml` with
`base = "locanda"`, a `name`, any palettes of its own and the defaults it
wants; copy only the partials it changes into
`themes/<venue>/templates/locanda/`. The fixture
`crates/kernel/tests/fixtures/b244a_themes/locanda_child/` does exactly
this: one palette (Fienile), Fraunces headings by default, and its own
wordmark partial; everything else is Locanda's. Set the venue's details with
`trovato config import --site <site>` (the `venue` key) and choose the theme
with `trovato theme set`.

## The sticky bar (B547)

The stock theme's header scrolls away with the page, so on a long page a
visitor loses the menu, and sites hand built a bar per page. The stock theme
now has one, off by default.

**What a visitor sees.** Once the header has scrolled out of view, a slim bar
fixed at the top of the window: Menu at its start, Back to top at its end,
and between them whatever the page or a plugin placed in the `sticky_bar`
region (a section menu, the page's title). It is 44 px tall below the narrow
breakpoint (768 px) and 48 px above it. It is fixed, so it moves nothing on
the page when it shows (no layout shift), and it hides again when the header
is back in view. Menu opens the main menu in a panel under the bar (a
disclosure: `aria-expanded`, Escape closes it and returns focus to Menu, a
click outside closes it). Back to top scrolls to the top, smoothly unless the
visitor asked for reduced motion, and moves focus to the page's first
heading. The bar never covers the focused element (WCAG 2.4.11): while it
shows, the page's scroll padding is its height, and focus landing under it,
or a focused element the bar reaches when it grows, is scrolled clear. Without script the bar stays hidden and the header
and its menu are where they always were.

**What a site builder sets.** The customise screen's Layout box, "Sticky bar"
(`/admin/appearance/customise`), which stores the theme setting `sticky_bar`
(`theme::settings::ThemeSettings`, a boolean stored on and off alike,
so an owner's off holds over a theme that defaults it on). A theme may default it on in its `[defaults]`. Tiles are placed in
the `sticky_bar` region like any other region; the kernel draws no region
by a fixed name in Rust, the stock `page.html` does.

**The Menu button** opens the site's `main` menu, the one the header's
navigation draws, in the header or in its tile (`menus_by_name.main`, else the
plugin menu tree). The bar names no menu of its own.

**How a site theme adopts it.**

- A theme whose base is stock and that keeps the stock `page.html` has it
  already: the setting, the region and the styles (`static/css/base.css`,
  through the colour tokens, so a palette's light and dark both apply).
- A theme with its own `page.html` copies the block between
  `{# ═══ Sticky bar ═══` and its `{% endif %}` from `templates/page.html`
  into its header block: the condition (`"theme-sticky-bar" in
  theme_body_classes()`), the `div[data-sticky-bar]` with the two buttons,
  the region include for `sticky_bar` and the `nav#sticky-bar-menu` panel,
  and the `<script type="module" src="/static/js/sticky-bar.js">` line.
  `sticky-bar.js` needs only the markup's data attribute and class names, and
  watches the page's `body > header` (or `.header`).
- A theme restyles the bar through `.sticky-bar`, `.sticky-bar__button`,
  `.sticky-bar__region` and `.sticky-bar__panel`, keeping it at most 44 px
  below the narrow breakpoint.

**The section menu (B626).** A tile of type `section_menu` is a menu of the
sections of the page it is drawn on: one link to each second level heading,
and to each third level one when set to two levels. It needs no menu of its
own and draws on any page its visibility shows it on: an item page, a gather
page, a page a plugin draws, the stock front page's listing.

- *Adding it, with no code.* Structure, Tiles (`/admin/structure/tiles`),
  Add tile: Type "Section menu", Region "Sticky bar" to keep it in view as
  the page scrolls (with the theme setting `sticky_bar` on, Appearance,
  Customise, Layout, "Sticky bar"), or any other region to place it in the
  page, or one of each. "Headings" chooses second level headings only (the
  default) or second and third; "Fewest sections" is the smallest number of
  sections that draws it (default 2; a page with fewer shows no tile at
  all). Content types and Show to narrow it like any tile. Stored as
  `config.max_level` (2 or 3) and `config.min_sections` (1 to 50), checked
  the same way by config import, `trovato import` and a theme's `[[tiles]]`.
- *Headings.* The item route anchors its body as before; a gather page, a
  plugin's themed page and the stock front page hand their body to
  `helpers::inject_site_context_with_sections`, which anchors it
  (`content::headings::PageSections`, the one `anchor_headings` and
  `settle` pair) only when a section menu tile on the page asks. A page
  without one is drawn exactly as before, with no extra work. An id a
  heading already has is kept; an id given that another element of the
  finished page also has is renamed in the heading and in the menu's link.
  With the theme setting `sticky_bar` off, the `sticky_bar` region's tiles
  are not rendered at all (`helpers::inject_site_context_for`), so a
  section menu placed there costs nothing on a page that cannot show it.
- *What a visitor sees.* A `nav` labelled with the tile's label
  (`elements/tile--section_menu.html`, overridable per tile as
  `tile--section_menu--<machine name>.html`). `static/js/section-menu.js`,
  attached only to a page that draws the tile, marks the section whose
  heading most recently passed under the bar's bottom edge (the top of the
  window on a theme with no bar), the last one at the end of the page, with
  `aria-current="true"` and by weight and an underline as well as colour.
  It reads heading positions at most once per animation frame, and then only
  the few a binary search over the headings, which are in page order,
  needs. Choosing a
  link marks it at once and holds the mark through the scroll, so the
  sections in between never flash by; a scroll the visitor takes over marks
  where the page comes to rest. The heading takes focus and ends just clear
  of the bar; with reduced motion the page jumps. Every section menu on a
  page marks the same section, or, in a menu that does not list it (a third
  level heading in a menu of second level ones), the heading it is under. In the bar the menu is one line that scrolls
  sideways when it does not fit, between Menu and Back to top, which stay in
  view at 390 px; the marked link is scrolled into view inside the line, never
  by moving the page, and again when the window is resized. Without script
  it is a plain list of links. The bar stays hidden without script, so a
  bar holding a section menu is drawn a second time in a `<noscript>` under
  the header (`.sticky-bar-noscript`, `templates/page.html`): a menu placed
  in the bar alone still gives a visitor without script its list of links.
- *Styles* are in `static/css/section-menu.css`, attached with the module
  only to a page that draws the tile, so a page without one carries none of
  it (the theme checks hold every first view to 30 KB of gzipped
  stylesheets). They go through the colour tokens, so every built in theme
  and its dark scheme draw it with no change. The sheet is linked after the
  site's own, so a theme that restyles the menu uses a selector at least as
  specific as the sheet's (`.sticky-bar__region .tile .section-menu__link`).
- *A theme with its own `page.html`* gets the menu in the bar by copying the
  sticky bar block above: the `sticky_bar` region include inside
  `.sticky-bar__region` is where the tile is drawn, and the
  `<noscript>` copy after the bar is what a visitor without script reads.
  Anywhere else it needs
  only the region the owner places it in. A theme that overrides the tile
  template keeps the `data-section-menu` attribute on its `nav` and plain
  `href="#id"` links, which is all the module reads.
- *Tests:* `crates/kernel/tests/section_menu_tile_test.rs` (item, gather,
  plugin and front pages, fewer sections than the minimum, duplicate ids, a
  bar that is off, the tile form's two settings saved, shown and refused), the unit
  tests in `content::headings`, `models::tile` and `services::tile`, and
  `tests/admin-a11y/specs/b626.spec.mjs` in a browser at 390 and 1440 px over
  the pages `scripts/seed-b626.sh` writes; screenshots in
  `docs/screenshots/b626/` (`b626-screenshots.mjs`).

## Part (m), second third: what this run built

**Facts rechecked on `origin/main` at `98e7c2e3` (2026-12-19).** BG46a and
BG101 are on `main`; BG100 (menus as configuration) is not, so the docs
tiles are built on today's `menu` tile, which renders any menu by name, and
the small default placement mechanism below is built here. Three facts
differ from the design above, which is amended in place: heading ids come
from the heading's words, not its position (`h-1`); the docs markup is three
tiles an owner places, not partials in Manuale's templates; and a theme, not
the owner, may create the docs placements. Manuale is not in the
repository yet, so its own `[[tiles]]` land with its files (BG46c).
A menu exists only as its links today, so "a `docs` menu Manuale creates
empty" is a tile naming `docs`: it shows as soon as the owner adds links to
a menu of that name.

- **Three displays of the `menu` tile** (`services::tile::DOCS_DISPLAYS`),
  chosen by its config's `display` (the tile form's "Show as"):
  `docs_tree`, `docs_pager` and `page_contents`. Each draws only on a page
  the menu it names links to, judged against the page's requested address,
  its `/item/{id}` and its address in each language, all without their
  language prefix and query; elsewhere it draws nothing at all, not even the
  tile wrapper. The tree and the reading order come from one walk
  (`menu::docs::docs_page`) of the viewer's menu tree the page context
  already holds (`menus_by_name`: hidden links, links the viewer may not
  follow and every link under them already gone, titles localized), so a
  docs tile adds no statement and no cache lookup. The pager follows that
  walk's depth first order, leaving out links to other hosts, and is left
  out when the page has neither neighbour; contents need three headings.
  A docs tile has no `h3` title of its own: each is a `nav` labelled from
  the locale strings ("Documentation", "On this page", "Previous and next
  page"), so the label follows the page's language, and with one tile of
  each display on a page every landmark's label is unique. Templates: `elements/tile--docs_tree.html`,
  `tile--docs_pager.html`, `tile--page_contents.html`, overridable per tile
  as `tile--<display>--<machine name>.html`; the tree's entries come from the
  `docs_items` macro in `macros/menu.html`.
- **Tree markup:** nested `ul`; an entry with entries under it is a
  `<details>` whose `summary` is its title, open when the page being read is
  it or under it, and whose list starts with the entry's own link, so a
  link never sits inside a `summary` (an interactive element in an
  interactive element) and the tree works with scripts off. The current
  page's link carries `aria-current="page"`.
- **Heading anchors** (`content::headings::anchor_headings`): the item route
  passes its rendered item (after every sanitizer, before the comments and
  the page around it) through one function that gives every `h2` and `h3`
  without an `id` one from its text (`deunicode`, lowercase, words joined
  by single hyphens, everything else dropped, `section-<n>` when nothing is
  left, `-2`, `-3` on a repeat), keeps an existing `id` (decoded as the
  browser reads it), never hands out an id the item already has, and
  returns the list the contents tile draws. Once the whole page is drawn,
  `headings::settle` renames any id it gave that another element of the
  page also has (a login tile's `password` field, say), in the heading and
  in every link to it, so no list of the page's ids has to be kept in step
  with the templates. It reads whole tags with quoted attribute values
  honoured, skips comments and raw text elements (`script`, `style`,
  `noscript` and the like), and inserts the attribute
  straight after the tag name, so a heading written inside an attribute is
  never touched and no id can break out of its attribute; the text comes
  from `page_meta::text_of`, so markup never reaches an id.
- **Default placements** (`theme::default_tiles`): `theme.toml` takes
  `[[tiles]]` (`machine_name`, `label`, `region`, `tile_type`, `config`,
  `weight`), checked against the theme's regions when it loads. Writing
  `theme_default` for a site (the customise screen, `trovato theme set`)
  creates each one the site has never been given
  (and has no tile of that name) and records the name in the site's
  `theme_tiles_placed`, in one transaction under a per site lock; a recorded
  name is never placed again, so a tile the owner moved, edited or removed
  stays that way across theme switches. A theme's own tiles only; a child
  does not inherit its base's, but for the standard menus' ([menus.md](menus.md)),
  which every theme has. A site that only inherits the network's
  default theme writes no `theme_default`, so it is given none until its
  theme is chosen; it has the standard menus' tiles from when it was made, or
  from the upgrade.
- **Stock styles** in `base.css`, from the palette's properties only, so
  every theme gets them: plain lists, the current page marked by weight and
  a rule (never colour alone), third level contents indented, the pager as
  two outlined boxes that wrap.
- **The project demo** (`generate --demo themes`, `assets/demo/themes.toml`):
  a seventh site, `progetto`, the invented task runner Canapo: a `main` menu
  ("Get started", "Documentation"), a `docs` menu of ten pages two levels
  deep (a tutorial of four steps), Markdown bodies with TOML, shell and diff
  fences and one long command that scrolls, a block editor Rust and
  TOML code block (a new `field_blocks` on `demo_post`), six news posts, one
  with a photo, and the three docs tiles placed through
  `default_tiles::place`. Italian translations of the two main menu pages,
  three docs pages and two posts are written when the network has the
  content translation plugin's table (the Theme accessibility job's site
  has none, so there those pages are English); the Italian labels are in
  `assets/demo/it.po`, which the job's seed script imports. The page
  addresses use the seed's `alias`, as the farm stay's do. The job checks the reference page (`docs` in `specs/demo.mjs`) like every
  other page.
- **Tests:** `tests/docs_tiles_test.rs` (the tree with the current page and
  its open parent, the pager in depth first order skipping a hidden link and
  another host, contents with three headings and not two, nothing on a page
  outside the menu or for a menu no tile names, any menu name in any region,
  heading ids, the Italian page), `tests/theme_default_tiles_test.rs`, a
  `docs` row in `tenant_isolation_test.rs`'s menus and tiles test, and unit
  tests in `content/headings.rs` and `menu/docs.rs`.

## Part (m), last third: what this run built

**Facts rechecked on `origin/main` at `4983b88b8` (2026-12-23).** BG46a,
BG46b and BG101 are on `main`, BG100 (menus as configuration) is not, so
menus are left as they are. Three facts differ from the design above. The
kernel gives a code block no `tabindex` and no label, so a block that
scrolled would be out of a keyboard's reach: Manuale wraps long lines, as
Cronaca and Foglio do. The front page's list has no pager. And below 75rem
"On this page" follows the body, where its region stands in the document,
rather than opening it.

- **Templates,** each because the markup differs: `page--front.html` (the
  landing); `elements/tile--docs_tree.html` and
  `elements/tile--page_contents.html` (the kernel's lists, each in a closed
  `<details>`); `elements/sidebar-before.html` and `elements/sidebars.html`
  (below); `elements/wordmark.html` (stock's link in a `<div>`, so that the
  slogan beside it is not running text around a link). The rest of the header
  is stock's: the language switcher is a tile in the `header` region, which
  the sheet sets at the inline end.
- **Two pieces of stock's `page.html` are partials now,** so a theme can
  replace one without copying the page, and stock's output is the same
  bytes: `elements/wordmark.html` (the site's name) and
  `elements/sidebars.html` (the two sidebars after the main column). A
  theme that has `elements/sidebar-before.html` draws it before the main
  column. Manuale draws the `sidebar` region there when it holds the docs
  tree, whatever the `sidebar` setting, so the reading and focus order is
  the order on a phone; a sidebar of anything else follows the content.
- **One markup, folded or in a column.** The tree and the contents are
  closed disclosures in the page. Where their region is a column (the tree
  from 48rem with `sidebar` `left` or `right`, the contents from 75rem) the
  sheet shows a plain label for the `summary` and makes
  `::details-content` visible, so nothing depends on a script or is in the
  page twice. A browser without `::details-content` keeps the disclosure in
  the column.
- **The signature `project`** gives the front page `docs_cards`: the top
  level links of the viewer's `docs` menu, each with the first paragraph of
  its page's summary, else of its body, as plain text cut at 200 characters
  (`menu::docs::cards`), read from the first 8 KiB of the text. The pages
  come from the item cache. View access is decided on the page as stored, as
  its own address decides it, and field access on what the translation gives.
  What each link leads to and the translated openings are read once per fill
  of the menu cache, kept in it and counted in its weight, so a warm front
  page runs no statement for the cards. Deciding on a page that may be in a
  group, or that is off Live, takes a statement each time, so its card has its
  title alone, as has a link to anything else or to a page the viewer may not
  read. Posts are drawn one heading level down, under "News". No other theme's
  front page does any of this.
- **The header** `compact` stays in view from 64rem only while it holds one
  row: the name, the slogan (which gives way first), the navigation (which
  scrolls) and the language switcher. The main menu's bar in `navigation` is a
  second such row, `--ma-bar` high, its links under a link beside it. Any
  other tile in the `header` region or in `navigation` makes it as tall as its
  content, so it scrolls away. `scroll-padding-block-start` on the root clears it.
- **Tiles.** `[[tiles]]` places the docs tree, the contents, the pager and
  the language switcher the first time a site uses the theme. As with every
  placed tile they stay with the site: on another theme the docs tiles go on
  showing on docs pages, and the switcher in its header, until the owner
  removes them.
- **Fonts.** Public Sans over JetBrains Mono is 163 KB. The budget is 195,
  as Cronaca's: every theme offers Atkinson Hyperlegible Next, which comes to
  195 KB beside the code face.
- **Palettes** carry the design's key values, the rest derived by the rules
  under "The seven themes". Moved, because a part (d) rule refused the value:

  | Palette, mode | Token | By the rule | Shipped | Why |
  |---|---|---|---|---|
  | Lavagna light | `accent` | `oklch(0.48 0.10 200)` (the design's) | `oklch(0.48 0.08 200)` | outside sRGB; chroma reduced to the gamut |
  | Officina light | `accent` | `oklch(0.50 0.12 60)` (the design's) | `oklch(0.5 0.115 60)` | outside sRGB; the same |
  | Lavagna, Quaderno, Officina light | `text-muted`, `text-faint` | L 0.508, 0.505, 0.502 | L 0.5, 0.497, 0.494 | 4.38, 4.40, 4.39:1 on the secondary button fill |
  | every dark set | `text-muted`, `text-faint` | L 0.653 | L 0.66 | 4.48:1 on the same fill |
  | Lavagna, Quaderno light | `ok` | about `oklch(0.495 0.11 145)` | `oklch(0.35 0.11 145)` | under 0.08 from `error` in protanopia |
  | Officina light | `ok` | about `oklch(0.495 0.11 145)` | `oklch(0.338 0.104 145)` | 4.47:1 on its own fill |
  | every dark set | `ok` | about `oklch(0.645 0.12 145)` | `oklch(0.754 0.12 145)` | under 0.08 from `error` in deuteranopia |
  | every light set | `diff-add`, `diff-del` | 0.03 apart | 0.09 apart | 0.03 apart leaves `diff-del` out of gamut |
  | every dark set | `diff-add`, `diff-del` | 0.03 apart | 0.12 apart | 0.012 apart in protanopia |

  Each was checked by putting the rule's value back alone: discovery refuses
  every one.
- **A project's own site as a child.**
  `crates/kernel/tests/fixtures/bg46c_themes/manuale_child` is the worked
  example, not shipped: a `theme.toml` with `base = "manuale"`, one palette
  beside Manuale's three, `extra_only = true` so that only a site whose
  `themes_extra` names it is offered it, and `elements/wordmark.html` as its
  one template. It has Manuale's options, sheet, landing and docs layout. A
  child is given none of its base's tiles, so it repeats the `[[tiles]]`. To
  make a project's site one: copy that directory into a directory of
  `THEMES_DIR`, rename it, change the palette and the wordmark, offer it to
  the site with `trovato theme offer` and choose it there. `themes/trovato_rs`
  is trovato.rs's: a shipped child, since a hosted network runs the image as it
  is, and offered to that site alone by its `setup.sh`.
- **Page builder blocks** (BG116). Manuale sets the blocks' `--pb-*` colours
  from its palette and draws a Landing page in its own manner: a minimal Hero
  beside an accent rule, feature cards as a large picture over its words (the
  last of an odd number takes a row of its own), compact cards on a rule,
  three to a row or one, and a full width Call to Action as a deep band. A
  footer with a menu is one row from 48rem. In every theme a link standing on
  a section's dark or brand background takes the band's text colour,
  underlined (`axe.spec.mjs`, "block links";
  [before, above, and after](../images/bg116/links-on-bands.png)).
- **The job** finds Manuale by itself. The project site gains a "News" link
  to its front page, so its menu marks where the reader is, and, for a theme
  with the `project` signature, a slogan: Bolina, Cronaca and Rivista set a
  slogan in the line of the site's name, which the check for links in running
  text refuses. `project.spec.mjs` runs for a theme
  with the `project` signature: axe, focus, reflow and text spacing on the
  front page and the reference page at every value of every structural option,
  in English and Italian, light and dark, at 320, 390 and 1440, with scripts
  on and off (axe itself needs them on); the columns; an anchor below the
  header; and the disclosures from the keyboard with scripts off.
- **Tests:** `theme/manuale_tests.rs` (options, fonts and tiles; each
  landing block without its source; the docs page's order and labels; the
  child), `lead_stories_test.rs` (a site with a `docs` menu alone gets the
  grid and the docs layout), `docs_tiles_test.rs` (a card's opening by
  language, translation and access; warm cards run no statement),
  `plugin_access_input_test.rs` (a translation opens no page a plugin
  refuses).

Contact sheets: [Manuale](../images/bg46c/manuale.png),
[its regions](../images/bg46c/manuale-regions.png), the seven base themes and stock in
[light](../images/bg46c/seven-light.png) and
[dark](../images/bg46c/seven-dark.png), and
[the placed tiles](../images/bg46c/docs-tiles.png) on a new site and after
the owner moved one, removed one, changed theme and came back.

## Stock palette aware: what this run built

Stock offers one palette, `stock`. The kernel derives it once from the
original slate page, dark heading ink and indigo link colour. It checks
the result under the same rules as an owner's colours. The footer uses
the text colour as its background and the page colour for its text, so
it keeps the body contrast ratio in either mode. The header mixes its
surface with transparency.

In light mode the palette keeps stock's white cards and header over the
slate page; the derivation would step them darker. The sign in band
reverses the same pair as the footer. Links in running text are
underlined, so colour is not their only signal, and a submit button's
label reads `--on-primary` in both modes. Stock's defaults keep the light
scheme, since stock had no dark mode; an owner or a reader may choose dark,
and the reader's scheme control now shows under stock's footer as it does
under any theme with a palette.

What moved with no own colours, light mode, each value as the browser
draws it, with the alias table (`COMPONENT_ALIASES` in `compile.rs`) entry
it now reads and the rule that sets it:

| Stock name | Before | After | Reads | Rule |
|---|---|---|---|---|
| `--primary`, `-dark`, `-darker` | `#6366f1`, `#4f46e5`, `#4338ca` | `#514fd8` | `--accent` | 4.5:1 on every surface |
| `--primary-light` | `#e0e7ff` | `#e1e6fc` | accent 15% into surface | focus ring tint |
| `--primary-50` (nav hover fill) | `#eef2ff` | `#f8fafc` | `--page` | accent text keeps 4.5:1 on its fill |
| `--gray-100` | `#f1f5f9` | `#ffffff` | `--surface` | surface step |
| `--gray-200`, `--gray-300` (borders) | `#e2e8f0`, `#cbd5e1` | `#8c929d` | `--border` | 3:1 for an edge |
| `--gray-400` | `#94a3b8` | `#424a5b` | `--text-faint` | 4.5:1 for text |
| `--gray-500`, `--gray-600` | `#64748b`, `#475569` | `#363e4f` | `--text-muted` | 4.5:1 for text |
| `--gray-700`, `--gray-800` (body) | `#334155`, `#1e293b` | `#0f172a` | `--text` | 7:1 for body text |
| `--success`, `--warning`, `--danger` | `#10b981`, `#f59e0b`, `#ef4444` | `#06320c`, `#734c00`, `#a12628` | `--ok`, `--warn`, `--error` | 4.5:1 for state text |
| amber `--accent`, `-dark`, `-light` | `#f59e0b`, `#d97706`, `#fef3c7` | `#514fd8`, `#734c00`, `#f1ece6` | accent, warn, warn notice | as above |
| `--teal-dark`, `--teal-light` | `#0d9488`, `#ccfbf1` | `#06320c`, `#e4e9e4` | ok, ok notice | as above |
| `--rose`, `--rose-light` | `#f43f5e`, `#ffe4e6` | `#a12628`, `#f8eae8` | error, error notice | as above |

Unchanged: `--gray-50` (`#f8fafc`, the page), `--gray-900` (`#0f172a`, the
text), white cards and header.

Gradients, each now one token: the brand name, current link and primary
button (`#6366f1` to `#a78bfa`) take the accent; the hero and dark home
panel (`#0f172a` to `#312e81`) take `--text`; the home cards take accent,
warn, ok and error; the messages take their notice fill. The footer
(`#0f172a` to `#020617`) takes `--text`: no token lies beyond the text
colour, and `color-mix()` only blends between two. The body mesh
(`rgba(99,102,241,.08)` and two fainter washes over the page) is gone: it
tints the ground under every body text by an amount no palette rule
checks, which at the 4.5:1 floor for muted text an owner's colours may
reach, and a background image leaves axe unable to decide any text on it.
Text on the hero and home panels that was white at 50 to 80% opacity is
the solid page colour. The contact sheet is
`docs/images/bg87c/stock.png`: main, then the branch with no own colours,
then the four owner sets (with the device's scheme), light and dark at
1440 and 390.

A theme based directly on stock supplies its own palette list because
it replaces the stock stylesheet. Its children still inherit that list.
Compiler revision 5 refreshes cached site sheets.

## Part (o), first code part: what this run built

Every site's look is now one site theme. Migration
`20261231022815_site_theme.sql` adds the two tables of "The site theme (part
(o))", expand only: `site_theme_revision` (a trigger refuses every update) and
`site_theme_live`, the pointer. Both are site tables in the BG57 inventory,
exported by `tenant_id`, and deleting a site deletes them.
`crates/kernel/src/theme/site_theme.rs` is the store.

- **A revision** holds one file, `theme.toml`: `base` (the theme the site
  chose; left out when it follows the network default), `[defaults]` (the
  stored `values` for that theme) and one `[kept.<machine name>]` table per
  other theme it has settings for. A setting holding what TOML cannot (a
  null, a whole number past `i64`) at any depth is left out whole: no reader
  accepts it, so it reads as the theme's default, and a save is never
  refused for it. Dropping only the part TOML cannot hold could make a
  setting valid that was not, and change what the site renders. A look whose
  `theme.toml` would not read back as the same look is refused, so no
  rebuild records it again and again.
- **Every save** of `theme_default` or `theme_settings.*` through
  `choice::write` (the customise screen, the gallery, `trovato theme set`)
  and the network appearance save (`registry::save_active`) records a
  revision in the transaction that writes the row, numbered one past the
  newest one under a lock per site, and moves the pointer. Before it writes,
  the save records any rows written without a revision since the live one,
  so a save on the previous release that no rebuild has read yet keeps its
  own revision. The first save of a site with nothing stored creates its
  site theme.
- **Retention** is applied by the save that records a revision, in its
  transaction: the site keeps its newest 200 revisions and at most 16 MB of
  `files`, whichever is fewer, the oldest deleted first and the live one
  (the newest) never.
- **The theme map** takes each site's look from its live revision: a
  rebuild reads the theme rows and then every live revision, two queries,
  never at a request (plus, for each site whose rows differ, the
  transaction that records them). Pages, the sheet hash and
  `/_theme/{sha256}.css` are compiled and served exactly as part (c) does, so
  a revision's sheet is cached under its own hash and a return to an earlier
  look is served from the same cache entry. The active theme is still the
  base, so the regions, the tile form's choices and every tile placement are
  as before.
- **Existing settings and older servers.** The rows in `site_config` stay in
  step. At each map rebuild, the first one at start included, a site whose
  rows differ from its live revision gets a new one built from the rows: the
  first, for a site that had settings before this release, is noted "Created
  from existing settings"; any later one ("Imported from settings saved
  elsewhere") is a save by a server on the previous release or a
  configuration import. A site with no settings gets nothing until its first
  save. This compares the rows with the revision rather than a `legacy_rev`
  beside the pointer, because `theme_default` and a configuration import
  never bump `settings_rev`; so `site_theme_live` has no `settings_rev` or
  `legacy_rev`.

Not built yet, and left to the rest of (o1): `author_id` (it needs its entry
in the account erasure registry, and the save paths do not pass the
signed in user down yet), `base_version` (a theme has no version today),
media references, the live revision number in the theme map (it carries the
look itself), the pointer move that swaps one map entry instead of
rebuilding the map, and its measurement at 10,000 sites. The history
screen, restore and the compare and swap on the pointer come with (o2).

Cost, still to measure at 10,000 sites with the pointer move: each rebuild
reads and parses every live `theme.toml`, and the first start after the
upgrade records each site with settings in a transaction of its own while
the map waits for it.

Tests: `crates/kernel/tests/site_theme_test.rs` (first save, second save,
immutability, the migration with unchanged compiled sheets under every
kept theme, an older server's save, another site's revision by id, regions,
retention) and the unit tests in `site_theme.rs` (the `theme.toml` round
trip, what TOML cannot hold). The contact sheet
`docs/images/bg90b/unchanged.png` shows a demo site's front page, light and
dark at 1440 and 390, before and after the migration.

## The page's widths (B478l)

A theme may say how wide its page is, so the `sizes` of an image in a grid is
a part of the content and not of the window
([display.md](display.md#4-spreads), "The width of a cell"):

```toml
[page_layout]
content_max = 1152       # the widest the page's container grows, in CSS pixels

[[page_layout.sidebars]]
region = "sidebar"       # one of the theme's regions
width = 256              # what it takes from the content, its gap included
from = 768               # the viewport width it stands beside the content from
from_alone = 640         # optional: the same when no other sidebar holds a tile
column = "end"           # optional: sidebars that name one column share it
when = ["right"]         # optional: the `sidebar` settings it stands beside under
```

These are numbers the stylesheet already holds; nothing is laid out from them.
A sidebar counts only on a page where it holds a tile. `from_alone` is for a
theme whose sidebars wrap: a second one that needs a wider window beside the
first than it does by itself. The table is the
theme's own, never its base's: a child that moves its columns would otherwise
get wrong widths without being told, so one that declares none is measured by
the viewport, which fetches a larger image and never a blurred one. A region
the theme does not have, or a width outside 1 to 8192, refuses the manifest.
Every theme under `themes/` declares its table, and
`theme::page_layout::tests` keeps it so.

A tile's title is `.tile__title` at whatever level the tile chooses, so a
theme styles the class and sets its `font-size`, never `.tile h3`.

## The edit bar (B657)

A theme gets this without asking, and has nothing to add. On the public page
of an item, whoever may edit or translate it sees a slim bar above the page:
View, Edit, Translate and Revisions, then the tabs plugins registered for
`/admin/content/:id`, each only when the viewer may open it. Everybody else
gets the page without a trace of it.

- **Where.** `templates/base.html` draws it outside every block, directly
  after the stage preview banner, so a theme that replaces `page.html`, a
  block or an item template keeps it. A theme that brings its own `base.html`
  draws it only if it copies that part, as with the banner.
- **What decides.** `routes::item_tasks::item_tasks`, called by the item page
  for a signed in viewer. It asks `ItemService::check_access` and the
  permission helpers what the page behind each link asks, on the version of
  the item that page loads, and adds no rule of its own. Edit leads to the
  admin form for whoever that form admits, else to `/item/{id}/edit`.
- **The context.** `item_tasks` is a list of `title`, `href` and `current`,
  and is absent when there is no bar. `title` is an English source for `t()`.
- **The look.** `.item-tasks` in `static/css/base.css`, on the tokens every
  theme sets (`--surface`, `--gray-900`,
  `--text-muted`). It scrolls with the page,
  wraps on a phone, follows the text direction and is left out of print.
- **Caches.** A page with the bar answers a request with a session, which is
  `private, no-store` and never enters the page cache.

`crates/kernel/tests/item_edit_bar_test.rs` draws it under every theme in
`themes/` and follows each link as the viewer it was drawn for.
