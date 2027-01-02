# Media, tiles and menu links as items

Status: design and part plan (BG15a). Part 1, the item reference index
(BG15b), part 2, the media kind and the published image rule (BG15ca and
BG15cb), part 13, the tile kind and its types (BG15n), part 14, tile
placements and their conditions (BG15o), part 18, the menu link kind (BG15s),
part 19, serialized parent changes (BG15t), and part 23, an item's address as
a value of its revision (BG15x), are built, and so is every other part marked
**Built** below; the rest is not yet. Each part in
[the part plan](#part-plan) becomes its own pull request. It builds on
[everything-is-an-item.md](everything-is-an-item.md) (BG11a), whose kinds,
generic field validation, row effects, aggregate store and Kind access step it
uses and does not repeat. Until these parts land,
[Design-Content-Model.md](Design-Content-Model.md) and the admin guides
describe the code as it is, and this document describes the target.

Three things a site builder thinks of as content live outside the item model
today: uploaded files, the tiles placed in a theme's regions, and the links an
editor adds to a menu. None has fields, revisions, per row access, stages that
behave like an item's, or translation; each has its own admin screens, its own
config import shape and its own stage handling. This document moves media,
tiles and editor made menu links into the item model, decides where path
aliases and redirects live, and splits the build into ordered parts.

## Contents

1. [Principles](#principles)
2. [Where `main` stands](#where-main-stands)
3. [What is an item, what is config, what is neither](#what-is-an-item-what-is-config-what-is-neither)
4. [Survey](#survey)
5. [The item reference index](#the-item-reference-index)
6. [Media](#media)
7. [The Media field and the media picker](#the-media-field-and-the-media-picker)
8. [Tiles](#tiles)
9. [Menu links](#menu-links)
10. [Aliases and redirects](#aliases-and-redirects)
11. [Stages](#stages)
12. [Access on every read path](#access-on-every-read-path)
13. [Performance at scale](#performance-at-scale)
14. [Plugin API compatibility](#plugin-api-compatibility)
15. [Upgrades](#upgrades)
16. [What we chose not to build](#what-we-chose-not-to-build)
17. [Part plan](#part-plan)
18. [Later work this plan unblocks](#later-work-this-plan-unblocks)
19. [Where each requirement is answered](#where-each-requirement-is-answered)

## Principles

The five principles of [Design-Overview.md](Design-Overview.md#design-principles)
bind this document. Restated for this scope:

1. **Everything that is content is an item.** A media object, a tile and an
   editor's menu link are items with fields, revisions, access, stages,
   translation, search indexing (where a reader searches for them) and
   tenancy. Definitions are config: media types, tile types, link types, a
   menu, a tile's placement in a region, an image style. Generated runtime
   state is neither: the stored bytes and their storage facts
   (`file_managed`), derivative images, caches, the alias and reference
   lookup indexes.
2. **Best in class.** Each decision below has a survey of the current
   releases of the systems named in [Survey](#survey), names the best
   solution with a source, and takes it unless it says why not.
3. **Every item query is fast at scale.** BG11a's targets (100,000,000 items
   per install) plus 10,000,000 media items, 100,000 tiles and 100,000 menu
   links per install. Keyset pagination only, an index per hot query, and
   page statement counts held by `performance_test`
   ([tracing-and-performance-tests.md](tracing-and-performance-tests.md#7-performance-tests)).
4. **Access applies on every read path**: gathers, search, feeds, sitemaps,
   the JSON API, MCP, the page cache, and here also file and derivative
   serving, tile rendering and menu rendering.
5. **Never build or extend something the plan will throw away.** In
   particular the file based `/admin/media` page (replaced by BG15h), the two
   file pickers and `file_reference` are replaced, not extended.

Kind numbers continue BG11a's: 0 content, 1 comment, 2 tag, 3 form
submission, 4 profile, and here **5 media, 6 tile, 7 menu link**.

## Where `main` stands

Rechecked on `main` at `034ef53c` (2026-12-10). Facts of the brief that
changed or were wrong are marked **changed**.

### Files and media

- `file_managed` (`crates/kernel/migrations/20260213000003_create_file_managed.sql`):
  `id`, `owner_id` (the uploader), `filename`, `uri` (unique), `filemime`,
  `filesize`, `status` (0 temporary, 1 permanent), `created`, `changed`; later
  `tenant_id` (`20260330000007`). **Changed**: it also has `alt_text
  VARCHAR(1024)` (`20260818000001_add_file_alt_text.sql`), NULL for "never
  set" and the empty string for "decorative", edited at
  `/admin/content/files/{id}` through `FileService::set_alt_text`
  (`crates/kernel/src/file/service.rs`). Part 6b moved it to the media item and
  dropped the column. There is still no caption, credit or
  licence, and a file is not a reusable managed object with fields.
- `file_reference(file_id, item_id, tenant_id)`, dropped by part 6b
  (`20260402000002`, `20261120100001`, `20261225000102`): which items
  reference a file, from File field values and from `/files/` paths embedded
  in field text (`crates/kernel/src/content/file_refs.rs`), written on every
  item write. It drives the any referencing rule of `GET /files/{path}`
  (`crates/kernel/src/routes/file.rs`, `ItemService::file_access`): a file is
  served when any item referencing it is viewable, otherwise only to its
  uploader and administrators; and the media scope
  (`MediaViewer`, `MediaScope` in `file/service.rs`).
- Uploads go through `FileService` (`file/service.rs`, `store`,
  `store_within_ceiling`, `upload_for_tenant`) and the `FileStorage` trait in
  `crates/kernel/src/file/storage.rs`, implemented by `LocalFileStorage` and
  `S3FileStorage`. Image derivatives come from `trovato_image_styles` and
  `crates/kernel/src/routes/image_style.rs`.
- **Changed**: there is a media library page, but it lists files, not media:
  `GET /admin/media` (`media_library` in `crates/kernel/src/routes/admin.rs`,
  permission `access files`) shows permanent `file_managed` rows in a grid
  with a type and name filter and an `OFFSET` pager. `GET
  /api/v1/media/browse` (`crates/kernel/src/routes/api_v1.rs`) lists the same
  rows, also by `OFFSET`. Part 7 replaced the page with the media library; the
  browse API is part 8's. **Built since (BG15i)**: it pages by cursor.
- **Changed**: there is a picker, two in fact, both over files:
  `static/js/media-picker.js` (front end) and
  `static/js/admin-media-picker.js` (admin pages, a native `<dialog>` with
  labelled controls), behind the File field widget's "Browse media" button.
  Neither offers media types, allowed types per field, cardinality or a no
  JavaScript path.
- `/admin/content/media` does not exist (true). **Built since (BG15h).**
- `plugins/trovato_media` declares a content type `media` (kind content, with
  `field_file`, `field_alt_text`, `field_caption`, `field_credit`), the four
  per type permissions, a `tap_item_access` granting authors their own
  drafts, and menu entries `/media` and `/admin/media`. **Changed**: `/media`
  is not unserved: the plugin's migration `002_url_aliases.sql` stores a Live
  alias `/media` for `/gather/media_browser`, a grid of published `media`
  content items (`001_gather_queries.sql`), so `/media` answers while the
  plugin is enabled. Backlog row BL-115 counts it as unserved because it
  checked routes only, not aliases. The plugin's `media` items and the kernel's
  `/admin/media` files are two unrelated lists.
  **Built since (BG15f)**: the type is a media type, and the content type, its
  permissions, the gather and the alias are gone.
- The branch `jesse/b290c-media-library-and-picker-wip` exists (last commit
  `be37de52`, 2026-11-28, no code beyond its plan). Its
  `.jesse-run-progress.md` was read as prior art: four content types declared
  by `trovato_media`, a `tap_media_source`, six flat permissions, a generic
  `item_reference` table for usage, `RecordReference("media")` as the picker
  sentinel, and routes under `/admin/content/media`. This design keeps the
  reference table, the source tap and the routes, and changes the rest
  (media are their own kind, not content; a `Media` field type, not a
  sentinel; usage is written in the item transaction, not best effort).

### Tiles

- `tile` (`20260222000002_create_tile.sql`, later `stage_id` as a
  `category_tag` reference and `tenant_id`): `machine_name`, `label`,
  `region`, `tile_type`, `config` and `visibility` (both JSON), `weight`,
  `status`, `plugin`, `stage_id`. No fields, no revisions, no per tile access
  (true). One row is both the content and its one placement, so a tile cannot
  be placed in two regions.
- Tile types are fixed in kernel code (`render_tile_html` in
  `crates/kernel/src/services/tile.rs`): `custom_html`, `menu`,
  `gather_query`, `language_switcher`, `user_login`, `search_form`,
  `section_menu` (B626, after this survey) and `chat`. No plugin defines a
  tile type.
- Visibility: `Tile::is_visible` and `path_matches` in
  `crates/kernel/src/models/tile.rs`, reading `paths`, `paths_exclude`,
  `roles`, `audience` and `item_types` out of untyped JSON on every call
  (true). Glob support is a trailing `*` only, a prefix match (true). **Changed
  (worse than the brief says)**: a rule matches one path only, the one the
  route passes: an item page passes `/item/{id}`
  (`routes/item.rs`), never its alias and never the language prefixed address,
  so `paths: ["/about"]` never matches the item served at `/about`; and when
  `paths` is set, `paths_exclude` is never read (the `paths` branch returns).
  There is no language condition.
- **Changed**: tiles carry a `stage_id`, but every page renders
  `render_regions(&regions, LIVE_STAGE_ID, ...)` (`routes/helpers.rs`), so a
  tile saved in a stage is never shown in that stage's preview.
- **Changed (BG101)**: one statement, `Tile::list_active`, loads every active
  tile of the stage and the page groups them by region, so the cost is one
  statement on every page, warm or cold (`crates/kernel/tests/fixtures/performance_counts/`);
  tiles are not cached. It was `Tile::list_by_region`, once per region.
- The brief says tiles are "placed into slots". In Trovato a slot is a
  provider slot ([slots.md](slots.md)); tiles are placed into a theme's
  **regions**, which the theme declares: the standard set of twelve
  (`top_bar`, `header`, `navigation`, `hero`, `breadcrumb`, `content_top`,
  `content_bottom`, `sidebar`, `sidebar_second`, `footer_top`, `footer`,
  `footer_bottom`) plus any a theme adds ([themes.md](themes.md#regions)).
  This document says region, and never lists regions itself: the list is the
  active theme's.

### Menu links

- `menu_link` (`20260221000001_create_menu_link.sql`, later `stage_id` and
  `tenant_id`, unique per tenant by `20261225000103`): `menu_name`, `path`,
  `title`, `parent_id` (`ON DELETE SET NULL`), `weight`, `hidden`, `plugin`,
  `stage_id`. There is no menu table: a menu is the set of rows sharing a
  `menu_name`, and the item form offers two hard coded menus (`ITEM_MENUS` in
  `crates/kernel/src/routes/item_form.rs`).
- Plugins define links in code (`tap_menu`, `MenuDefinition`), held by the
  menu registry (`crates/kernel/src/menu/registry.rs`) and merged at read
  time by `crates/kernel/src/menu/navigation.rs` (true).
- A link made from the item form stores the system path `/item/{id}` (true);
  rendering localizes it through the alias map.
- **Changed**: a link no longer survives its item's deletion. `Item::delete_in`
  (`crates/kernel/src/models/item.rs`) deletes, in the delete transaction,
  every `menu_link` whose path is the item's system path or one of its
  aliases in the same site. It deletes the link's children's parent too, which
  `ON DELETE SET NULL` lifts to the top of the menu.
- Concurrent parent changes can store a cycle (true). The menu admin checks
  with `would_cycle` (`crates/kernel/src/routes/admin_menu.rs`), one
  `find_by_id` read per ancestor outside any lock; the item form checks
  against a `descendants_of` list loaded before the write. Two saves that each
  pass their check can together make a link its own ancestor; the renderer
  only bounds its depth (`navigation.rs`).
- Rendering: `config_menus` loads every link of a stage in one statement and
  their alias sources in a second (a third for a non default language), caches
  the result per site, stage and language, and decides per viewer in memory:
  warm pages run no menu statement.

### Aliases and redirects

- `url_alias(id, source, alias, language, stage_id, created, changed,
  tenant_id)`. **Changed**: unique on `(tenant_id, alias, language,
  stage_id)` since `20261225000101_incompatible_url_alias_unique_per_tenant.sql`,
  not `(alias, language, stage)`. Index on `source` and on `lower(alias)`.
  Lookups (`middleware/path_alias.rs`) try the session stage and then Live,
  case insensitively with a 301 to the stored spelling, and cache exact
  answers per process (`EXACT_ALIASES`).
- **Changed**: the `redirect` table is created by the `trovato_redirects`
  plugin's migrations (`plugins/trovato_redirects/migrations/001_create_redirect.sql`,
  `004_tenant_id.sql`), not by the kernel, although the kernel's
  `middleware/redirect.rs` and `services/redirect.rs` read it. Shape:
  `source`, `destination`, `status_code`, `language`, `created`, `tenant_id`,
  unique `(tenant_id, source, language)`. The lookup is exact (true): the
  path with its normalized query string first, then the path alone (B164),
  cached in `RedirectCache`, plus the old `?q=` form at the site root.
- The hard coded 301 to the slashless form is in `path_alias_fallback`
  (`middleware/path_alias.rs`) (true).
- **Changed**: nothing creates a redirect when an alias changes. The
  `trovato_redirects` manifest describes "automatic alias-change tracking",
  but the plugin implements only `tap_menu` and `tap_perm`.
- Inside a stage: **changed by BG15x** (part 23). Before it, a form or API
  edit of a Live item in a stage wrote a stage row, but the old address kept
  answering in the stage, a publish left it beside the new one, and the alias
  screens changed Live from a stage. The address is now a value of the
  revision ([Aliases](#aliases)). Menu links
  made in a stage are rows with that stage's id, moved to Live at publish by
  `UPDATE menu_link SET stage_id` (`stage/execute.rs`); a Live link edited from
  a stage's item form is edited in place.

### BG11a

`docs/design/everything-is-an-item.md` is on `main` (`c006a766`, #567). None
of its code parts has landed. This plan depends on its parts by their run ids
(BG11b to BG11u); see [Part plan](#part-plan).

## What is an item, what is config, what is neither

| Thing | Becomes | Why |
|---|---|---|
| Media object (an image, a document, a video, an audio file, a remote embed) | item of a type of kind `media` | content with fields people write (alt text, caption, credit, licence), reused across items |
| Media type (image, document, video, audio, remote video) | config: an item type of kind `media` | a definition |
| Stored bytes and their storage facts | `file_managed` row, slimmed | generated state: what was uploaded and where it is stored |
| Image style, derivative image | config and generated state, unchanged | a definition and a cache |
| Tile (its text, its gather choice, its menu choice) | item of a type of kind `tile` | content an editor writes and revises |
| Tile type | config: an item type of kind `tile` | a definition |
| Tile placement (region, weight, conditions) | config: a `tile_placement` row | a definition of where content shows |
| Menu (main, footer, a sidebar menu) | config: a `menu` row | a definition |
| Editor made menu link | item of a type of kind `menu_link` | content an editor writes, translates and stages |
| Code defined menu link (`tap_menu`) | stays in the menu registry, merged at read time | a plugin's definition |
| Path alias | a value of the item's revision, indexed in `url_alias` | see [Aliases and redirects](#aliases-and-redirects) |
| Redirect | a row of the narrow `redirect` table | see [Aliases and redirects](#aliases-and-redirects) |
| `item_reference` | a lookup index, rebuildable | generated from field values, like `filter_values` |

## Survey

Sources read for this document, by system:

- **Drupal 10 and 11**: Media module, <https://www.drupal.org/docs/core-modules-and-themes/core-modules/media-module>; Media Library, <https://www.drupal.org/docs/core-modules-and-themes/core-modules/media-library-module>; Entity Usage, <https://www.drupal.org/project/entity_usage>; Block module and block content, <https://www.drupal.org/docs/core-modules-and-themes/core-modules/block-module>; menu API and static links, <https://www.drupal.org/docs/drupal-apis/menu-api>; path alias entity, <https://api.drupal.org/api/drupal/core%21modules%21path_alias%21src%21Entity%21PathAlias.php/class/PathAlias/10>; Workspaces, <https://www.drupal.org/docs/core-modules-and-themes/core-modules/workspaces-module>; Redirect, <https://www.drupal.org/project/redirect>
- **WordPress**: attachments, <https://developer.wordpress.org/reference/functions/wp_insert_attachment/>; the Media Library screen, <https://wordpress.org/documentation/article/media-library-screen/>; synced patterns (`wp_block`), <https://wordpress.org/documentation/article/reusable-blocks/>; nav menu items, <https://developer.wordpress.org/reference/functions/wp_update_nav_menu_item/>; old slug redirects, <https://developer.wordpress.org/reference/functions/wp_old_slug_redirect/>
- **Ghost**: image cards and storage adapters, <https://ghost.org/docs/config/>; snippets, <https://ghost.org/help/snippets/>; navigation settings, <https://ghost.org/help/how-to-edit-navigation/>; redirects, <https://ghost.org/tutorials/implementing-redirects/>
- **Wagtail**: images, <https://docs.wagtail.org/en/stable/advanced_topics/images/index.html>; documents and embeds, <https://docs.wagtail.org/en/stable/topics/images.html>; the reference index and usage counts, <https://docs.wagtail.org/en/stable/reference/settings.html>; snippets, <https://docs.wagtail.org/en/stable/topics/snippets/index.html>; redirects with automatic creation, <https://docs.wagtail.org/en/stable/reference/contrib/redirects.html>
- **Strapi**: Media Library, <https://docs.strapi.io/cms/features/media-library>; media field and allowed types, <https://docs.strapi.io/cms/backend-customization/models>
- **Directus**: files and the file and image interfaces (the files guide of the Directus documentation)
- **Payload**: uploads, <https://payloadcms.com/docs/upload/overview>; the upload field, <https://payloadcms.com/docs/fields/upload>; globals, <https://payloadcms.com/docs/configuration/globals>; the redirects plugin, <https://payloadcms.com/docs/plugins/redirects>

As in BG11a, pages that refused an automated fetch are cited from their
documented and widely used behaviour. Every decision's survey paragraph names
the best solution; this table gives every other system's answer for every
decision, and the survey paragraphs give the first system's.

| Decision | WordPress | Ghost | Wagtail | Strapi | Directus | Payload |
|---|---|---|---|---|---|---|
| Media object | an attachment post with alt in meta, caption in the excerpt | none: images live in the post's cards | `Image` and `Document` models, extendable in code; embeds by oEmbed | a files table with alt text and caption | `directus_files` with title, description, metadata | any collection with `upload` set, fields added freely |
| Usage tracking | `post_parent` only, no usage | none | a reference index over every model, with a usage page | none | none | none |
| Delete in use | allowed | n/a | allowed, usage shown first | allowed | allowed | allowed |
| Reference field | none in core outside the editor | none | `ForeignKey` to the image model and a chooser | media field with allowed types and single or multiple | file and image fields, many to one | upload field with `relationTo` and filters |
| Tiles | synced patterns; template parts | snippets in the editor; theme partials | snippets with revisions and drafts; placement in templates | single types and components | singletons | globals with drafts |
| Placement conditions | none in core | none | none, in code | none | none | none |
| Menus | `nav_menu_item` posts in a menu term; links to posts follow the permalink; deleted with the post | two settings lists of label and URL | from the page tree (`show_in_menus`) | none in core | none in core | a global holding link arrays |
| Aliases | the slug column of the post | the slug of the post | the slug field of the page, in its revisions | a uid field | a field | a slug field |
| Redirects | old slug meta and `wp_old_slug_redirect` | a redirects file with regular expressions | contrib redirects, auto created when a page's URL changes | none | none | plugin collection, target a document or a URL |

## The item reference index

**Survey.** Wagtail keeps one reference index over every model (since 4.1),
filled from fields and used for usage counts and the "used in" page of any
object; Drupal needs contrib Entity Usage, which tracks references per entity
type and revision; WordPress, Ghost, Strapi, Directus and Payload keep none.
Best: Wagtail's single generic index, written from field values on save,
rebuildable, because usage of media, links to items and later "what links
here" are one question.

**Decision.** One table, a lookup index like `filter_values`, rebuildable from
the fields, never a second source of truth:

```sql
-- shape only; the part writes it as a migration
CREATE TABLE item_reference (
    target_id   UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    source_id   UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    field       VARCHAR(64) NOT NULL,
    stage_id    UUID        NOT NULL,  -- the Live stage's id for the Live row's values, else the open stage's
    source_live_published BOOLEAN NOT NULL,  -- source is Live and status 1
    tenant_id   UUID        NOT NULL,
    PRIMARY KEY (target_id, source_id, field, stage_id)
);
CREATE INDEX item_reference_source ON item_reference (source_id);
CREATE INDEX item_reference_published ON item_reference (target_id) WHERE source_live_published;
```

- Written by BG11a's `content::item_write::apply_row_effects` in the item
  write transaction, from every field that names an item: `Media` fields
  (below), `RecordReference` fields (since BG15b), `Link` values whose
  `target_item` names an item (below; BG15s maps them), and `File` fields and
  `/files/` paths embedded in text,
  mapped to the media item that owns the file (`file_managed.media_id`,
  below). Every
  writer of BG11a's list (`ItemService`, `trovato import`, config import, stage
  publish, `trovato generate`) therefore moves it.
- A stage revision's references carry its `stage_id`, as BG11a's unique claims
  do, so a reference added in a stage counts as usage before publish and a
  Live edit never drops it; publish moves them to Live, discard deletes them.
- `source_live_published` is updated by the same function when a source's
  status or stage changes; it is the index's own copy for one hot query
  (file serving, below), rebuildable like the rest.
- No row is written for a reference to an id that is not an item of the
  source's site. (`check_item` does not refuse such a `RecordReference`
  value yet; until a part makes it, the value saves and writes no row.)
- No row is written for a media item's own source field, nor for any
  reference whose target is the source item itself: a media item owns its
  file, it does not use it, so a published image nobody uses has no use and
  deletes without force.
- The reference index is the only usage mechanism: BG11a's "it must not add a
  kind specific table" holds, since it serves every kind's references.
- `trovato references rebuild` walks items by keyset and rewrites each item's
  rows in its own short transaction; it runs online for repair and after a
  migration.
- It replaces `file_reference`, which is dropped by the files move.

## Media

**Survey.** Drupal's media entity with typed sources is the most complete
model: each media type names a source plugin (image, file, audio file, video
file, oEmbed remote video), which owns the source field, reads metadata
(width, height, MIME type, duration) into fields, and supplies the thumbnail;
types carry their own fields; the Media Library lists, filters and selects
media with six editor permissions; deleting media in use is allowed by core
and only warned about by Entity Usage. Payload gets the same flexibility with
less machinery: any collection with `upload` set is a media collection with
its own fields, image sizes and focal point. WordPress keeps an attachment
post with fixed alt, caption and description slots. Strapi and Directus keep
one files table with fixed fields. Wagtail has separate image and document
models, extendable only in code. Ghost has no media objects. Best: Drupal's
typed media with source plugins, on items (Payload's point that media is an
ordinary fieldable collection), with Wagtail's reference index for usage.

### Shape

- A media object is an item of a type of kind `media` (kind 5). Its title is
  the media name (filled from the file name on upload, editable).
- A media type is an item type of kind `media` whose
  `item_type.settings.media` names its **source** and its source field:

  | Default type | Source | Source field | Metadata written on save | Type's own fields |
  |---|---|---|---|---|
  | `image` | `image` | `file` (File) | `width`, `height`, `mime`, `filesize` | `alt` (Text, 1,024), `decorative` (Boolean), `caption` (TextLong), `credit` (Text), `licence` (List, editable values) |
  | `document` | `file` | `file` (File) | `mime`, `filesize` | `description` (TextLong), `credit`, `licence` |
  | `video` | `video_file` | `file` (File) | `mime`, `filesize` | `caption`, `credit`, `licence`, `transcript` (TextLong) |
  | `audio` | `audio_file` | `file` (File) | `mime`, `filesize` | `caption`, `credit`, `licence`, `transcript` |
  | `remote_video` | `oembed` | `url` (Link, external only) | `provider` (Text) | `caption`, `credit`, `licence` |

  The metadata fields are system fields of the type (not on forms, written by
  the source on create and when the source field changes). A site adds fields
  to any media type in the field UI, as to any item type, and may add media
  types of its own on any source.
- **Sources** are a registry. The kernel provides `image`, `file`,
  `video_file`, `audio_file` and `oembed`. A plugin registers more with a new
  tap, `tap_media_source() -> Vec<MediaSourceDefinition>` (an addition to the
  WIT and the SDK), each giving an id, a label, the source field kind (File
  or external Link), the MIME types it accepts, and the metadata fields it
  fills. A plugin source's metadata comes from an optional second call,
  `tap_media_source_metadata(source, file_id or url) -> json` (an addition),
  run on the queue after the save so a slow source never holds the write.
  The `oembed` source in this plan stores and validates the URL only;
  fetching the provider's embed and thumbnail is the later oEmbed part.
- **The binary stays in `FileStorage`.** A file based media item references
  its `file_managed` row through its source field (a `File` value, the file
  id), and the file names its owner in a new column,
  `file_managed.media_id UUID REFERENCES item(id) ON DELETE SET NULL`, with a
  plain index: a file belongs to at most one media item, and the file to media
  lookup (file serving, `File` fields, embedded paths) is one index probe.
  The column is on the file, not the item, because a media item's source field
  is revisioned: replacing the file in a new revision or a stage revision
  uploads a new `file_managed` row owned by the same media item, and the
  earlier file keeps its owner, so an old revision and an old embedded
  `/files/` path are judged by the same media item. A file uploaded into a
  stage revision also records that stage in a second new column,
  `file_managed.media_stage_id UUID` (NULL once Live), set when the stage
  revision is saved and cleared by the publish: until then it is served only
  to readers of that stage who pass the media rule in that stage's view, never
  through the media item's Live uses, so a staged replacement cannot reach a
  Live reader or a public cache before publish. `file_managed`
  keeps the storage facts and loses `alt_text`, which moves into the image
  type's `alt` field. A file whose owner is gone (`media_id` NULL) is an
  orphan, served by today's orphan rule and swept with the temporary files.
- **Alt text is required for published images** through BG11a's generic
  validation, not a media specific check: the `image` type carries the rule
  `{"required_when": {"field": "alt", "when": [{"field": "decorative", "equals": false}, {"field": "status", "equals": 1}]}}`
  and `max_length: 1024` on `alt`. Two additions to BG11c's rule grammar make
  that expressible, both additive and made by BG15c: `when` may be a list whose
  conditions must all hold, and a condition may name `status` as rules may
  already name `title`. A decorative image (WCAG H67) says so with the Boolean
  instead of an empty string, which keeps today's NULL versus empty
  distinction as data a form can show. Every write path (forms, the picker's
  upload, the JSON API, MCP, plugin `save-item`, import) gets the same
  `required_when` error for a published image without alt text. An
  unpublished image may lack it: that is the state of a migrated file whose
  `alt_text` was NULL and of an image created from a legacy `File` value
  (below), and the library's "missing alt text" filter lists them. Publishing
  one is a write that changes `status`, so the rule judges it then.
- **Reuse.** A media item is referenced by id from `Media` fields of any
  number of items (below). Its fields (caption, credit) are the defaults a
  formatter shows; a later override per use is not part of this plan.
- **Usage** is `item_reference` rows whose `target_id` is the media item.
  "Used in" on the media page lists the sources by keyset, each row checked
  by the item access predicate so a reader never sees the title of an item
  they may not view (the list says how many it hid only to `administer
  media`); the count shown is the aggregate `media_uses` (BG11a's
  `item_aggregate`, scope `all`, moved by the same row effects), shown to
  holders of `administer media`.
- **Deletion refused while used.** Deleting a media item is refused while a
  published Live item or an open stage revision references it (one
  `EXISTS` on `item_reference_published` and one on the primary key with
  `stage_id <> Live`), so a publish can never bring back a reference to media
  that is gone; the message lists up to ten users the actor may view and links
  the "used in" list. A holder of `administer media` may force it after a
  confirmation naming every kind of use; the referencing fields then hold a
  dangling id, which formatters skip and the field widget shows as "removed
  media". References from unpublished Live items do not block a delete; the
  confirmation names them. Deleting the media item deletes its files and
  derivatives, and purges their URLs from the edge cache (`tap_cache_purge`),
  so a CDN stops serving them before their week long `max-age` runs out; the
  same purge runs when a media item is unpublished or its user is erased.
- **Image styles and private file access unchanged.** Derivatives stay keyed
  by the file's URI and are served by the same route with the same access
  check (below), so an image style, a derivative URL and a cached derivative
  are untouched by the move.
- **Uploads.** Every upload that becomes permanent belongs to a media item.
  An upload through the picker creates the media item in the same request; a
  file attached through a `File` value (a plugin's `save-item`, `trovato
  import`, an API client) becomes permanent on that item's save, and one
  function, `content::media::adopt_files(tx, item)`, creates its media item in
  the same transaction, before `apply_row_effects` (which creates no items)
  maps the reference. Every writer of a `File` value calls it exactly once per
  write: `ItemService` (forms, the JSON API, MCP, plugin `save-item`), `trovato
  import` and config import (their own SQL, which already call `check_item`
  and `apply_row_effects`); stage publish and `trovato generate` write no new
  files. The media item is of the type whose source accepts its MIME
  type, **unpublished**, authored by the file's uploader, so the published
  image rule does not refuse a write the contract allowed before. Temporary
  uploads (abandoned forms) stay plain `file_managed` rows and are swept as
  today.
- **`File` fields stay, as a view of media.** `FieldType::File` is frozen
  contract, its stored values are in immutable revisions, and the only in tree
  plugin declaring one (`trovato_media`) becomes the media source field. So a
  `File` value keeps meaning a file id, and everything else about it is the
  media item's: its usage row targets the file's media item, its access is the
  media view rule, its widget is the picker in file mode. The field UI stops
  offering `File` for new fields; `File` is marked deprecated in the SDK for
  removal in 2.0. There is one mechanism (media items and
  `item_reference`) with two stored value shapes, not two systems.
- `GET /item/{id}` for a media item answers 404 whatever the viewer's
  permissions, as BG11a does for a form submission: media have no public page
  of their own (the default of every surveyed system that has media objects
  but WordPress, whose attachment pages are a known source of thin duplicate
  pages). Editors reach a media item at `/admin/content/media/{id}/edit`.

### Permissions

The six editor permissions of the surveyed media library, in Trovato's
own/any wording, and two administration permissions:

| Permission | Grants |
|---|---|
| `access media overview` | the library at `/admin/content/media` and `/media`, `/api/v1/media/browse` and the picker's list; see every media item, published or not |
| `create media` | create media of any type (and through the picker's upload) |
| `edit own media`, `edit any media` | edit media; `edit any media` also sees every media item, published or not |
| `delete own media`, `delete any media` | delete media, subject to the usage refusal |
| `administer media` | create media, see and edit every media item, force a delete of used media, bulk actions on others' media |
| `administer media types` | add and edit media types and their fields |

The six editor permissions are the first four rows: `access media overview`, `create media`, `edit own media`, `edit any media`, `delete own media` and `delete any media`; edit and delete share a row each. No permission is needed to see a media item
through an item that uses it: that is the item's access, as it is a file's
today. **The media the viewer may use** (in the picker and the browse API) are
every media item of the site, published or not, for a holder of `access media
overview`, `edit any media` or `administer media` (authors keep seeing every
file of their site, as `access files` gives them today); for anyone else signed
in, the media items they uploaded; for the anonymous visitor, none. It is one
SQL predicate, `access::media::may_use_sql`, read through
`content::media::may_use_among` and `may_use_page`.

They are declared by `trovato_media` (`tap_perm`), replacing its four per
type permissions; the move maps `create media content` to `create media`,
`edit media content` to `edit any media`, `delete media content` to `delete
any media`, and `view media content` (which opened the public `/media` grid,
removed) to nothing, which loses no ability a page still offers.
They are decided by the media Kind rule (below), so the role grants that open
content (`view any content`, `edit any content`) never reach a media item, as
BG11a's Kind step requires.

### The media library

- `GET /admin/content/media` in the admin shell, and `GET /media` in the site
  theme for editors who work on the front end; one handler, one list, the same
  permission (`access media overview`; 403 otherwise). This fixes the `/media`
  menu entry of BL-115 with a real route; the plugin's `/media` alias and its
  `media_browser` gather are removed by the move. `GET /admin/media`
  answers 301 to `/admin/content/media` (BG15h). The table leaves out "uses"
  until BG15j, which builds "used in".
- **Grid and table**: `?display=grid|table`, remembered per user in
  `admin_preference`. The grid shows thumbnails (the `thumbnail` image style
  for images, an icon per source otherwise); the table shows name, type,
  author, status, uses, updated.
- **Sort**: newest, oldest, name (A to Z, Z to A), recently changed. Each
  sort has an index, alone and with one type
  ([Performance at scale](#performance-at-scale)).
- **Filters**: type (indexed with every sort), and author "me" (indexed with
  newest); status, language, author (another user, by autocomplete) and
  "missing alt text" (images whose `alt` is empty and `decorative` false) are
  applied to the indexed order with a bound: a page examines at most 5,000
  rows, and when it finds fewer than a page it shows those with "continue
  searching", whose cursor is the last row examined. Words: full text over
  name, alt, caption and file name through kind 5's search vector (BG11a's
  `item_search_vector` gains a vector for kind 5 in BG15h), applied like the
  other unindexed filters: the page walks the chosen sort's index and tests
  each row's vector, at most 5,000 rows examined, with "continue searching".
  No ranking and no bitmap of every match, so a word that matches the whole
  library costs one page and a rare word costs at most 5,000 rows a page.
- **Pager**: keyset only. The cursor is the sort key and the id, and every
  sort orders both in the same direction (`created DESC, id DESC`, or both
  ascending, read from the same index backwards), so rows with equal times are
  neither skipped nor repeated;
  "next" and "previous", no total (as BG11a's tag pages: a total over 10,000,000
  rows would need a count the reader's access cannot share). `?page=N` from an
  old link answers 301 to the first page.
- **Bulk delete**: select rows on the page, "delete", a confirmation naming
  the ones in use (which are skipped unless the actor holds `administer media`
  and ticks "delete even if used"); each row goes through `ItemService` delete
  in its own transaction, at most one page (50) per request.
- Add (`/admin/content/media/add`, a type chooser, then
  `/admin/content/media/add/{type}`), edit (`/admin/content/media/{id}/edit`)
  and delete use the ordinary item form built by `FormBuilder` from the media
  type, with the file upload as the source field's widget.
- `/api/v1/media/browse` keeps its path and each entry's keys (`id` stays the
  file id, an image's `url` stays the file URL) and lists the media the viewer
  may use; it adds `media_id`, `type`, `alt`, `decorative`, `thumbnail_url`
  and a `next` cursor, takes `after`, and answers 400 for `page` above 1. It
  feeds the picker. It admits any signed in caller, so no editor's picker
  stops working (the plan had it require `access media overview`; BG15i kept
  today's admission instead): a holder of `access media overview`, `edit any
  media` or `administer media` gets every media item's file, published or
  not, and anyone else what it listed for them before (their own uploads and
  the media an item they may view uses). An entry carries its media item's
  keys only where the caller may view that media item, so a file
  administrator without the media permissions sees the file alone.

## The Media field and the media picker

**Survey.** Drupal's entity reference to media with a list of allowed media
types, rendered by the Media Library widget (a dialog that lists, filters,
selects up to the field's cardinality and uploads into the library in place,
with a no JavaScript fallback of an id input), is the most complete. Strapi's
media field takes allowed types (images, videos, files, audios) and single or
multiple; Payload's upload field takes `relationTo` and filter options;
Directus's file and image fields are many to one with a file picker; Wagtail
uses a chooser per model; WordPress and Ghost insert media into the editor
only. Best: Drupal's widget behaviour with Strapi's simple field settings;
Trovato's no JavaScript fallback is better than an id input (below).

### The field type

- A new `FieldType::Media` (an addition to `trovato-sdk`'s `#[non_exhaustive]`
  enum, as `Link` and `List` were added by B302). Its value is a media item id
  string, or an array of them when the cardinality is not 1, exactly as a
  `RecordReference` value, so the JSON API, gathers (`filter_values`) and
  plugins read it like any reference.
- Settings, in the field's `settings` JSON: `media_types` (allowed types, empty
  meaning every type the viewer may use) and the formatter's `image_style`.
  The field UI offers "Media" on every item type of every kind and stops
  offering "File" for new fields; existing `File` fields, and plugins that
  declare them, keep working (see [Plugin API compatibility](#plugin-api-compatibility)).
- Judged by BG11a's `check_item`: each id must be a media item of an allowed
  type, in the item's site, that the writer may view; cardinality and
  `required` as for every field. References written through `apply_row_effects`
  into `item_reference`.
- The formatter renders the media item through its type's display (an image
  with its `alt`, empty for decorative, through the chosen image style; a
  document link with its size; a video or audio element with its transcript
  link; a remote video's link until the oEmbed part), and skips an id that no
  longer resolves or that the viewer may not see.
- **One read per page.** A page collects the media ids of every `Media` field
  it renders (an item page's fields; every row of a gather page, as
  `files_for_rows` batches files today) and loads the media items with their
  current file URIs in one statement: `item` (or the stage revision for a
  stage reader) joined to `file_managed` on the file id held in the media
  type's source field of that effective revision, never on `media_id`, which
  also matches the earlier files of a replaced source. One row per media item
  whatever its history; cached with the item.

### The widget: the media picker

- **With JavaScript**: a button per field, "Choose media", opens a native
  `<dialog>` (focus moved in and kept, Escape closes, focus returns to the
  button). Inside: the library list for the field's allowed types (grid,
  keyset "more"), a type filter (only allowed types), a words search, and an
  "Upload" tab with a file input and the new media item's form (for an image
  its `alt` and `decorative`, so the required rule is met before the item
  exists). Each result is a button named by its media name whose pressed
  state says it is selected; selecting is limited to the field's remaining
  cardinality, and the count is announced in a polite live region. "Insert"
  writes the ids into the field's hidden inputs and shows the chosen items
  with "remove" and move up and down buttons (no drag needed).
- **Without JavaScript**: the field renders a `<select>` (multiple when the
  cardinality allows) of the media already chosen, and a words input with a
  "Find media" submit button that rebuilds the form with that one field's
  select offering the newest 50 media of its allowed types that the viewer may
  use and that match the words (an empty search lists the newest), read by one
  statement on the newest-first index under the 5,000 rows examined bound
  (form state keeps every other value, as a rebuild does in `FormService`). A
  first render reads only the chosen media, in one statement for every `Media`
  field of the form together, whatever the number of fields or allowed types.
  Beside them is a file
  input that creates a media item of the allowed type for its MIME type on
  submit, with an alt text input beside it when an image type is allowed.
  The picker's JavaScript enhances this markup; it does not replace a
  separate form.
- One picker. It replaces `media-picker.js` and `admin-media-picker.js`, and
  the legacy `File` field widget uses it in file mode (it stores the chosen
  media item's file id), so there is one way to choose a file anywhere.
- Accessibility is tested: the axe sweep of the admin pages covers the field,
  and a Playwright spec drives the dialog with the keyboard only.
- **The part that delivers it** is BG15m ([Part plan](#part-plan)), on top of
  the field (BG15k) and its no JavaScript widget (BG15l). Page builder image
  fields, rich text image insert, image crop centre and oEmbed remote media
  wait on BG15m.

## Tiles

**Survey.** Drupal separates a block's content (block content entities,
fieldable and revisionable, of block types, reusable from a library at
`/admin/content/block`) from its placement (block config entities naming the
theme, region, weight and visibility conditions: request path with `*`
wildcards matched against both the alias and the system path, user role,
content type, language). WordPress has synced patterns (reusable, revisioned
posts) and template parts but no placement conditions. Wagtail snippets are
revisioned models with drafts, placed by template code. Payload globals,
Strapi single types and Directus singletons are one document per thing,
placed by front end code. Ghost has editor snippets. Best: Drupal's split of
content from placement with typed condition plugins, plus Wagtail's drafts and
revisions on the content. Taken, with two improvements: a path condition also
matches the address without its language prefix, and globs are compiled once
per region.

### Shape

- A tile is an item of a type of kind `tile` (kind 6). It has fields,
  revisions, translation (the tile's title and text per language) and stages
  ([Stages](#stages)); it is listed in the tile library at
  `/admin/content/tiles`, never in content listings or search (its search
  vector is empty), and has no page (`/item/{id}` answers 404 whatever the
  viewer's permissions, as for media).
- A tile type is an item type of kind `tile` whose `settings.tile.renderer`
  names the kernel renderer, and whose fields are what today's `config` JSON
  holds:

  | Tile type | Renderer | Fields |
  |---|---|---|
  | `basic` (today `custom_html`) | `text` | `body` (TextLong with its text format) |
  | `menu` | `menu` | `menu` (Text, a menu's machine name), `display` (List of the standard and documentation displays) |
  | `gather_query` | `gather` | `gather` (Text, a gather id), `items` (Integer, 1 to 50), `route_args` (Boolean), `hide_title_when_empty` (Boolean), `spread` and `row` (Text, the JSON of the display override), `offset` (Integer, 0 to 4294967295, the most a gather skips) |
  | `language_switcher` | `language_switcher` | `languages` (Text, one value per language code; none for every one) |
  | `user_login` | `user_login` | none |
  | `search_form` | `search_form` | `search_label`, `search_placeholder` (Text) |
  | `section_menu` | `section_menu` | `max_level` (Integer, 2 or 3), `min_sections` (Integer, 1 to 50) |
  | `chat` | `chat` | none |

  Every tile type also has `title_heading` (List: `h2`, `h3`, `h4`, `none`),
  the heading its title is drawn in. As built (BG15n), each field holds one
  key of today's `config`, so no tile loses a setting when it moves:
  `body` holds `body` and `format`, `menu` holds `menu_name`, `gather` holds
  `query_id`, `search_label` and `search_placeholder` hold `label` and
  `placeholder`, and every other field holds the key of its own name. The
  menu tile has no `depth`: no tile reads one on `main`. The lists of a
  site's menus and of the network's languages are Text fields checked on
  every write (`settings.tile_value`, `content::tile_kind::check_values`),
  since a List field's choices are fixed in its definition.

  A site adds fields to any tile type and adds tile types on the `text`
  renderer (a "promo" tile with an image `Media` field, a link and a body),
  whose template is `elements/tile--{type}.html`, which reads the item's
  own fields as `tile.fields`; with no template the filtered body is drawn
  as it is, as a `custom_html` tile's is today. Renderers stay kernel code; a plugin tile renderer is
  not part of this plan (none exists today).
- **Placement is config**, a narrow table exported as
  `tile_placement.<machine_name>.yml`:

  ```sql
  -- shape only
  CREATE TABLE tile_placement (
      id           UUID PRIMARY KEY,
      tenant_id    UUID NOT NULL REFERENCES tenant(id) ON DELETE CASCADE,
      machine_name VARCHAR(128) NOT NULL,
      tile_id      UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
      theme        VARCHAR(64) NOT NULL,   -- '' for every theme
      region       VARCHAR(64) NOT NULL,   -- a region machine name the theme declares; kept, not checked, so a placement outlives a theme switch
      weight       INTEGER NOT NULL DEFAULT 0,
      status       SMALLINT NOT NULL DEFAULT 1,
      conditions   JSONB NOT NULL DEFAULT '{}',  -- a TileConditions, validated on save
      UNIQUE (tenant_id, machine_name)
  );
  CREATE INDEX tile_placement_region ON tile_placement (tenant_id, theme, region, weight);
  CREATE INDEX tile_placement_tile ON tile_placement (tile_id);  -- the cascade on item delete
  ```

  At most 500 placements per site and theme (a save beyond is refused), which
  bounds the cold load below.
  The empty theme counts as one theme of its own. As built (BG15o): the machine
  name is 128 long, as a tile's is today, so every one fits; a placement's
  tile is of the placement's site, which the save checks and the trigger
  `tile_placement_of_its_site` holds whatever writes the row, and a placed
  tile item cannot change its site, nor any tile item in a transaction that
  keeps an old view of the database; and whoever may open the tile screens
  where the request is may place tiles
  (`services::tile_edit::permission_here`: `administer site tiles` on a hosted
  site's own host, `administer site` elsewhere). There is no
  `administer tiles`.

  A tile item may be placed any number of times, in any regions; editing the
  tile changes it everywhere it is placed. Placements are not staged: they are
  config like categories. A placement of a tile that exists only in a stage
  shows nothing on Live, because the tile item is not visible there until
  publish ([Stages](#stages)).
- **Typed conditions.** `TileConditions` is a Rust struct, deserialized and
  validated when a placement is saved (by the admin, config import or a
  migration), never read from untyped JSON on a request:

  | Condition | Shape | Validated on save |
  |---|---|---|
  | `paths` | list of glob patterns | each compiles; at most 100; each at most 255 bytes |
  | `paths_exclude` | list of glob patterns | same |
  | `audience` | `anyone`, `anonymous`, `authenticated` | one of the three |
  | `roles` | list of role names | each role exists |
  | `item_types` | list of item type names | each type exists and is of kind content |
  | `languages` | list of language codes | each language is enabled |

  All present conditions must hold. `paths` and `paths_exclude` are judged
  together: shown when the page matches `paths` (or `paths` is empty) and does
  not match `paths_exclude`, which fixes today's early return.
  An empty list is no rule, for every list. As built (BG15o,
  `models::tile_conditions`): an unknown key is refused, a value the placement
  holds already is never refused (a role deleted later stands in the way of no
  other change), a text said twice in a list is stored once, and a stored row that cannot be read is not drawn.
- **A path condition matches three forms of the page's address**: the alias
  the visitor asked for, the system path (`/item/{id}`, `/gather/{id}`), and
  the asked path without its language prefix (`/it/chi-siamo` is also
  `/chi-siamo`). The page passes all three, which the alias middleware already
  knows (`RequestedPath` and the rewritten URI); a pattern matches when it
  matches any of them.
- **Full globs, compiled once per region.** Grammar: `*` any characters but
  `/`, `**` any characters including `/`, `?` one character but `/`,
  `{a,b}` alternatives, `[abc]` and `[a-z]` classes, `\` escapes, matched
  against the whole path, case sensitively as today (the path a page passes
  is already the stored spelling, since the alias lookup redirects other
  cases to it), after percent decoding. The
  grammar was built in part 14 (`models::tile_conditions::Glob`), because
  part 15 rewrites stored rules into it: a pattern is at most 128 KiB
  compiled, so a small one cannot make a huge one, and `[!a]`, `[^a]` and a
  bracket or brace without its other half are refused. Until part 17 a page is
  judged by the one path it passes, and each pattern is compiled the first time it
  is judged and kept (part 15). From part 17 each
  pattern compiles to an anchored regular expression; every placement's
  patterns of one region are compiled into one `regex::RegexSet` (the kernel
  already depends on `regex`), so judging a page is one pass per region over
  three short strings whatever the number of placements. The compiled sets
  live in the tile cache below and are rebuilt when a placement or a tile
  changes.

### Rendering and its cost

- The tile cache holds, per site, theme, stage and language, every enabled
  placement with its compiled region sets and the rendered parts of its tile
  item that do not depend on the viewer (the `text` renderer's filtered body).
  It is filled by two statements (the placements of the theme; the tile items
  they name, with the stage overlay joined in the same statement), plus one
  for the tile items' translations in a language other than the default, and
  invalidated by a new `CacheKind::Tiles` generation bump on every placement
  write and every tile item write (and for other servers by the generation
  watcher, as menus are).
- Per request, in memory: judge each region's set against the three paths,
  then the audience, roles, item type and language conditions, then the tile
  item's access for the viewer (the tile Kind rule, below), then render.
- Statement count: before BG101 four tile statements on every page that renders
  regions, warm and cold (the front, item, category and search pages of
  `performance_counts/`; feeds render none); after BG15r, **0 warm and 2
  cold** (3 cold in another language), independent of the number of
  placements. The same pages gain one cache lookup each (`cache_gets` + 1, and
  `cache_misses` + 1 cold), which the fixture records. Because
  `performance_test` measures one fixed seed, the claim that the count does
  not grow with placements is a separate target,
  `crates/kernel/tests/tile_render_count_test.rs`, with the global statement
  listener and a site of its own, which renders a page with 2 and with 200
  placements in one region and asserts equal statement lists.

## Menu links

**Survey.** Drupal's split is the most complete: a menu is a config entity;
code defined links come from each module's links file with editor overrides
(title, weight, parent, enabled) stored as config; editor made links are menu
link content entities, fieldable, translatable and revisionable (so Workspaces
can stage them), whose link field stores `entity:node/{id}` and renders the
node's current alias. Its `menu_tree` table materializes the hierarchy up to
nine levels. WordPress stores `nav_menu_item` posts in a menu term, links to a
post by id so the link follows the permalink, and deletes those items when the
post is deleted. Ghost keeps two settings lists. Wagtail builds menus from the
page tree. Payload's website template keeps link arrays in a global; Strapi and
Directus have no menus. Best: Drupal's split (menu config, code links merged
at read time, editor links as fieldable revisionable translatable items that
reference their target by id), with WordPress's removal on the target's
deletion. Not taken: the materialized tree table, because a menu is read whole
and cached (below), so a tree table would be a second copy with no query that
needs it.

### Shape

- **A menu is config** (built by BG100, see [menus.md](menus.md)): a narrow
  `menu` table, `(tenant_id, name)` key, `label`, `description`, `max_depth`
  (default 9), `link_types` (the link types its links may be), `settings`,
  exported as `menu.<name>.yml`. Every distinct `menu_name` has a row, a
  trigger on `menu_link` makes a missing one, and the item form offers the
  menus its type names in `settings.menus`. The checks of part 19 read
  `max_depth` (a menu is never deeper than the 16 levels; the renderer draws 17),
  and a config import that lowers it below the menu's links is refused.
  Nothing reads `link_types` yet.
- **An editor made link is an item** of a type of kind `menu_link` (kind 7).
  The default link type `menu_link` has: title (the link text), `link` (a
  `Link` field: an item target, an internal path or an external URL),
  `parent` (a `RecordReference` to a link of the same menu, cardinality 1),
  `weight` (Integer), `expanded` (Boolean), `description` (Text, the title
  attribute). Status is "enabled". Links are translatable (the title and
  description per language through item translation, each translation an item:
  [translations-as-items.md](translations-as-items.md)) and revisioned.
- One new column, `item.menu_name VARCHAR(64)`, NULL for every other kind:
  every menu query starts from it. No foreign key, because a foreign key to
  `menu` needs a plain index on 100,000,000 `item` rows for its checks;
  instead a menu delete or rename is refused while the menu has links, checked
  through the partial index `(tenant_id, menu_name, id) WHERE kind = 7`.
  BG11a's constraints suggested `host_id` for a link's menu; this document
  overrides that: `host_id` references an item, and a menu is config, so it
  gets its own column, as a tag gets `category_id`.
- **Link types** are item types of kind `menu_link`. A later mega menu adds a
  link type with an image `Media` field and a text field; rendering those
  fields is that later part's work, not this plan's.
- **Code defined links merge in at read time** from the menu registry, as
  today, and are never stored as items. Editor overrides of a code link
  (title, weight, parent, enabled) are config in the menu's
  `settings.overrides`, keyed by the code link's path, not items: they are
  changes to a definition.
- **A link to an item follows the item.** The `Link` field stores an item
  target as `{"target_item": "<uuid>"}` beside today's `uri` shape (an
  addition to the value; a plain `uri` stays valid). The rendered `href` is the
  target's current alias in the page's language, from one batched alias read
  when the menu is loaded into the cache (below), so an alias change shows in
  every menu at the next load, which the alias write's cache bump triggers.
  The reference is in `item_reference`.
- **Deleting the target removes the link.** Deleting an item deletes, in the
  same transaction, every menu link item whose `link` targets it (found by
  `item_reference`), through `ItemService` so taps fire and revisions go; each
  deleted link's children move to its parent, as today's link delete does. A
  link whose target is unpublished stays and is hidden from viewers who may
  not see the target (today's `viewer_may_follow`).

### Parent changes are serialized

- Every writer of a link item locks the `menu` row of each menu the write
  touches (`SELECT ... FROM menu WHERE tenant_id = $1 AND name = ANY($2)
  ORDER BY name FOR NO KEY UPDATE`, two rows in name order for a move between
  menus) as the first statement of its transaction, before any item row:
  `ItemService`'s create, update and delete, the deletes of `trovato import`
  and config import, and `trovato generate`. A lock taken after the item row
  would let two writers wait on each other, since deleting a link also
  updates its children. The checks live in BG11a's `apply_row_effects`, which
  every writer calls, and take the same lock again first: one more statement,
  which waits for nothing when the lock is held. A writer that took the item
  row first takes the menu without waiting (`NOWAIT`); the model's update then
  starts again with the menu first, and any other such writer fails, storing
  nothing. `trovato import` writes a whole file in one transaction, locking
  each record's rows as it reaches them, so two imports that delete links of
  two menus in opposite orders can wait on each other, as two that write the
  same items in opposite orders can; the database then ends one, which stores
  nothing. The checks: the parent is a link of the same menu, its id written
  as a hyphenated lower case UUID string, the one form the checks' SQL reads;
  the new parent is not the link itself or one of its descendants (one
  recursive read up from the new parent, one row a level, at most
  `max_depth + 1` rows); the new parent's depth plus the height of the moved
  link with the links under it (one recursive read down) is at most
  `max_depth`, a top level link being at depth 1. A menu that already holds a
  loop or links nested too deep is never stuck: a write that makes neither
  worse is allowed. A link in a loop may stay in one only of links that were
  in its loop already, and a link already too deep may move to where it is no
  deeper; only then are the chains up read to their ends (at most 10,000 rows
  each), and every read stops at a link it has seen or at a bound. A link naming
  a menu that has no `menu` row is refused; no writer makes a menu by naming
  it (a standard menu, which every site has, keeps the record part 18 gives it
  on its first link). Each refusal is a field error on the parent field: `cycle`,
  `max_depth`, or `cardinality` for the 10,001st link.
- Deleting a link moves the links under it to its parent (to the top when it
  has none), each with a revision, in the delete's transaction and under the
  lock.
- Two concurrent writes to one menu therefore run their checks one after the
  other, each against the other's committed result, so no sequence of
  concurrent edits from the menu admin, the item form, config import or the
  JSON API stores a link that is its own ancestor. Stage saves take the same
  lock and check the stage's view ([Stages](#stages)).
- The lock is held for the check and the write only (microseconds of CPU and a
  bounded read), and only writes to the same menu wait on it; menu edits are
  rare, so no throughput is claimed or needed.
- At most 10,000 links per menu: a create beyond it is refused with a
  `cardinality` style error. A navigation menu of more links is not navigation,
  and the bound keeps the cached read bounded.

### Rendering costs no more than today

- `config_menus` caches each menu on its own, keyed by site, stage, language
  and menu name, so pages that render different menus never share a partial
  entry. A render asks for the menus its theme and its menu tiles name; the
  ones already cached cost nothing, and the missing ones are loaded together
  by the statements below, never every menu of the site, so the 10,000 link
  bound per menu bounds a load. A write to a menu's links, its `menu` row or
  an alias drops that site's entries, as `invalidate_config_menus` does
  today. A cold load runs one statement for the link items of the missing
  menus in the stage
  view, with the `menu` rows (their `max_depth` and code link overrides) and
  the stage overlay joined in the same statement; one for the aliases of the
  targets and paths, which is skipped when no link has one, as today; and, for
  a language other than the default, one for the targets' translated titles and who may
  see them. The link items' own translations come with the links, in the first.
  **Today**: `performance_counts/` records one cold menu
  statement (`select:menu_link:17337ab4`) because its seed has no links, two
  with links, three in another language. **After**: the same, one, two and
  three. Warm pages run **0** menu statements, as today. Per viewer filtering
  stays in memory.
- The count test: `performance_test`'s seed gains three menu links (one to an
  item by alias) and a page visited in a second language, so both the two and
  three statement cases are recorded before the move (BG15u adds them, on the
  old code, as its first commit) and must hold after it; the fixture's SQL text
  changes, its counts do not. The claim that the count does not grow with the
  links is a separate target, `crates/kernel/tests/menu_render_count_test.rs`,
  with the global statement listener and a site of its own: two menus of 1,000
  links each and two of 3 links give equal statement lists.

## Aliases and redirects

**Survey.** Every surveyed system but one keeps the address as a value of the
content's own revision: WordPress's slug column, Ghost's slug, Wagtail's slug
field (and its derived `url_path`), Strapi's uid field, Payload's slug field;
Drupal made the path alias a revisionable, publishable entity (since 8.8) so
that Workspaces stage it, while the lookup reads a narrow table. Redirects are
everywhere a narrow list: Drupal's contrib Redirect entity (exact source and
query, language, status, created automatically on alias change), Wagtail's
contrib redirects (created automatically when a page's URL changes), Payload's
redirects plugin (the target a document or a URL, so it follows the
document), Ghost's redirects file (with regular expressions), WordPress's old
slug redirect. Best: the alias as a value of the item's revision, served from a
narrow lookup table; redirects as a narrow table whose target may be an item,
created automatically when an alias changes.

**Decision: both stay narrow tables, owned by items, and neither becomes an
item.** Judged on the principles:

- An alias is not something a person writes on its own: it is the address of
  one item (or of one gather or form page, which are config). Making it an item
  would put one more item row, revision and access check behind every request
  for a page, for no field, translation or search that the owning item does
  not already give it. What principle 1 asks of it, revisions and stages, it
  gets by being a value of the owning item's revision.
- Per request cost: the lookup stays one probe of the `(tenant_id, alias,
  language, stage_id)` unique index, cached per process as today, whatever the
  storage of the value it indexes. An alias item would add a join to `item`
  for its status and stage on that path.
- A redirect has no fields, revisions, translations or readers; it is routing
  data, created by people or by an alias change. Its lookup is the first thing
  every request does. It stays a narrow table.

Per pre-approved decision 3, the alias parts come late in this plan (BG15x
and BG15y, beside or after the menu and tile moves) and the redirect storage
part is small and can run first (BG15w); pattern redirects, the URL tester and the trailing slash
setting come after this plan, on the storage BG15w leaves.

### Aliases

- The item's alias in its default language is a value of its revision: a new
  column `item_revision.alias VARCHAR(255)`. Revisions are immutable (the
  `item_revision` triggers), so the column is never filled for revisions saved
  before BG15x: NULL on a revision means "not recorded", and reverting to such
  a revision keeps the item's current alias; every revision saved after
  records the alias it had, the empty string for none, so NULL only ever means
  "not recorded". Pathauto writes it there when it generates
  one.
- `url_alias` is the lookup index of the current values, with two new
  columns: `item_id UUID REFERENCES item(id) ON DELETE CASCADE` (NULL for
  aliases of config pages: gather routes, forms, `/contact`) and `revision_id
  UUID` (the revision whose value the row indexes). It is written only by
  `apply_row_effects` for item aliases and by the config owner for config
  aliases.
- A Live save writes the revision and replaces the item's Live `url_alias`
  row for its language in the same transaction. **A stage save writes the
  stage revision and upserts a `url_alias` row with that stage's id for the
  item, from the stage revision's value; the Live row is not touched.** The
  stage row is the index of the stage revision, not a copy of the Live row.
- Lookup in a stage: the existing one statement that reads the session stage
  and Live candidates gains `NOT EXISTS` (a stage row of the same item and
  language) on its Live branch, so an item whose alias the stage changed
  answers at the new alias in the stage and no longer at the old one. Index:
  `(item_id, language, stage_id)`. Live lookups are unchanged.
  **As built** (part 23), the Live branch skips a Live row the stage holds a
  deletion record of, which a stage save writes for the item's row when it
  changes or removes the address; see part 23 for why.
- **Publish makes it current**: in the publish transaction the stage's
  `url_alias` rows replace the items' Live rows (delete the Live row, move the
  stage row's `stage_id` to Live), and the old Live alias gets an automatic
  redirect to the item (below). Discard deletes the stage's rows.
- Uniqueness across stages: an alias is claimed in BG11a's `item_unique` with
  the item type `*` and the field `alias:<language>`, so two items can never
  hold one alias in any combination of Live and open stages, and BG11a's
  stage aware release rules (a key is held while Live or any open stage
  revision holds it) apply unchanged. Config aliases are Live only and
  checked against the claims and the unique index when saved.
- Translations keep their aliases in `url_alias` rows of their language,
  written on Live as today. A translation has no revision yet: it becomes an
  item with revisions of its own in
  [translations-as-items.md](translations-as-items.md) (part T3), and part T7
  there, the "per language aliases on the stage overlay" work, then records
  the alias on the translation's revision the same way. Until T7, a change to a translation's alias
  made inside a stage is refused with a message saying it can be made on Live,
  so no stage edit changes Live. Nothing built here is thrown away by that
  part.

### Redirects

- The kernel takes ownership of the `redirect` table it already reads: a
  kernel migration creates it in the full shape below when it does not exist,
  with the unique constraint under the plugin's name
  (`uq_redirect_tenant_source_language`), and adds the new columns with
  `ADD COLUMN IF NOT EXISTS` to a table the plugin created.
  `trovato_redirects` keeps its permissions, admin gather and role; its
  `001_create_redirect.sql` is already `IF NOT EXISTS`, and BG15w makes the
  `ADD CONSTRAINT` of `004_tenant_id.sql` conditional on the constraint not
  existing, so enabling the plugin after the kernel made the table does not
  fail. (BG15w first checks how the plugin migration runner records applied
  files; if it checksums them, the guard goes into a new `005` that the kernel
  marks applied instead.)
- Shape, so that later parts need no schema change:

  | Column | Meaning |
  |---|---|
  | `source`, `language`, `tenant_id` | as today; unique `(tenant_id, source, language)` |
  | `match_kind SMALLINT NOT NULL DEFAULT 0` | 0 exact (today's), 1 prefix, 2 pattern; 1 and 2 are written by the later pattern part only |
  | `weight INTEGER NOT NULL DEFAULT 0` | order among prefix and pattern redirects |
  | `destination` | a path or URL, as today; empty when `target_item_id` is set |
  | `target_item_id UUID REFERENCES item(id) ON DELETE CASCADE`, indexed | the redirect follows the item's current alias; it answers 404 when the visitor may not view the item, so it never reveals an unpublished item's alias |
  | `status_code`, `created` | as today |
  | `origin SMALLINT NOT NULL DEFAULT 0` | 0 made by a person or import, 1 made by an alias change |

- The request lookup stays the exact probe of the unique index, restricted to
  `match_kind = 0`, cached as today; a later pattern part loads the rows of
  kinds 1 and 2 per site into a compiled set consulted only on an exact miss,
  with no new column.
- **Automatic redirects**: when an item's Live alias changes (a Live save or a
  publish), the old alias gets a redirect of `origin` 1 with `target_item_id`
  set, unless the old alias is now another item's; a redirect whose source
  becomes a live alias is deleted in the same transaction, so a redirect never
  shadows a page.
- **Trailing slash**: redirect sources are stored without a trailing slash
  (the root aside; BG15w rewrites existing rows, and where two rows collide on
  the unique key once normalized it keeps the newest and logs the others, as
  `004_tenant_id.sql` did for duplicates), so a later site setting (`trailing_slash`: strip, which is
  today's hard coded 301; keep; add) read by `path_alias_fallback` needs no
  schema change and no rewrite of stored rows.

## Stages

BG11a makes non content kinds Live only until its part 20 (BG11u) makes tags,
comments and profiles stageable through stage revisions. This plan's last
parts (BG15z, BG15za, BG15zb) do the same for media, tiles and menu links, on BG11u's mechanism:

- A save of a media, tile or menu link item in a stage is a stage revision
  (`stage_item_revision`), and a new one is an item on that stage, as for
  content. Its `item_reference` rows carry the stage, as do its alias claims.
- **A menu link changed inside a stage is a stage revision only the stage
  sees**: the stage's menu view is Live's links with the stage's revisions
  overlaid, loaded by the same cached statement with the overlay join, and
  publish makes them current. A stage save takes the menu lock and checks the
  stage's view (Live's links with that one stage's revisions of the menu) for
  cycles and depth. A Live save takes the same lock and checks Live only. The
  publish of a stage takes the lock and checks the result it is about to
  write, Live as it now is with the stage's revisions applied, and refuses
  the publish, naming the links that would form a cycle or pass `max_depth`,
  so the editor moves them in the stage and publishes again. No sequence of
  edits stores a cycle, and every check reads one view of one menu, at most
  10,000 links, under the lock, whatever the number of open stages.
- Tiles render the stage's view in its preview (fixing the Live only render on
  `main`): the tile cache is keyed by stage, and a tile edited in a stage shows
  its stage revision there.
- A media item edited in a stage (its alt text, caption, or a replaced file)
  shows its stage revision to stage readers. A file uploaded into a stage
  revision is a new `file_managed` row owned by the same media item, so it is
  judged by the same media rule: stage readers who may view an item using the
  media in the stage see it, and Live readers keep the Live revision's file.
  A media item's files are deleted only with the media item.
- Aliases follow [Aliases](#aliases) above.

## Access on every read path

BG11a's Kind step decides every non content kind by its kind's rule alone.
The three rules:

| Kind | View | Create | Update, delete |
|---|---|---|---|
| media | `administer media`, `access media overview` or `edit any media`, each for every media item of the site, published or not; own media for its signed in author; or **used by an item the viewer may view**, whatever the media's status (the any referencing rule of today's files, lifted to media) | `create media`; `administer media` | `edit own media` / `edit any media`, `delete own media` / `delete any media`, deletion subject to the usage refusal; `administer media` |
| tile | when rendered: published, and the placement's conditions hold for the page and the viewer; anywhere else (the JSON API, MCP, `item-api.get-item`, a gather with `kinds: ["tile"]`): whoever may open the tile screens where the request is (`administer site tiles` on a hosted site's own host, `administer site` elsewhere), because the role and audience conditions live on the placement, not the item | the same people, who also place tiles | the same |
| menu link | enabled, and the viewer may follow its target (today's `viewer_may_follow`); disabled links to the people who may change the site's menus | the people who may change the site's menus: `administer menus`, and on a hosted site `administer site menus` (`services::site_menu::permission_here`; the item form's menu settings keep their gate) | the same |

The Lean model (`verification/Trovato/Access.lean`) gains the three rules with
a theorem that a media item is never visible to a viewer without
`access media overview`, `edit any media` or `administer media` unless an item
using it is visible to that viewer or the viewer is its author
(`media_visible_only_if`, built in BG15e), and a theorem that a tile
is never visible outside rendering without `administer tiles`
(`tile_visible_only_if`, built in BG15n, where `administer tiles` is the one
permission that opens the site's tile screens where the request is on `main`:
`administer site tiles` on a hosted site's own host, `administer site`
elsewhere, `tile_visible_only_with_the_permission_here`); the differential
test covers them.

Per read path:

- **File and derivative serving** (`/files/{path}`, image style derivatives):
  the file's media item by `file_managed.media_id`, then the media view rule.
  The "used by a viewable item" step has a fast path and an exact path.
  Fast: the aggregate `media_public_uses` (BG11a's `item_aggregate`, moved by
  the row effects) counts the media's uses by published Live items that
  anonymous visitors may view by the published fast path (no group rule, a
  type anonymous may view, no `tap_item_access` plugin for the type); when it
  is above zero and the viewer holds `access content`, the file is served
  with one primary key read. Exact: otherwise one `EXISTS` over the media's
  `item_reference_published` rows, then its other references, joined to
  `item` with BG11a's access predicate inside the scan, which stops at the
  first source the viewer may see and has no cut off, so a visible use is
  always found wherever it sits among private ones. Its worst case, a media
  item with many uses none of which the viewer may see, reads every such
  reference, as `file_reference` does on `main` today; the test measures it
  for 10,000 private uses. A file with no owner (a temporary
  upload, an orphan) keeps today's rule: its uploader and administrators.
  `served_file_cache_control` (`routes/file.rs`) runs the check a second time
  as anonymous to choose `public` caching, as today; the statement count per
  file request stays today's, which BG15g records on the old code first and
  holds. A file with `media_stage_id` set is judged by the stage rule of
  [Shape](#shape) before any of this, so it never takes the fast path. Pages that used an image
  before the move keep showing it to the same viewers, which the move's test
  asserts.
- **Gathers, search, feeds, sitemaps, `/api/v1/items`, MCP**: kinds 5, 6 and 7
  are outside BG11a's listable predicate, so they never appear in a content
  listing. A gather over media needs an explicit `kinds: ["media"]` and checks
  each row by the Kind step. Public search never returns media, tiles or links;
  the media library's word search reads kind 5's own vector under the library
  permission.
- **The page cache**: tiles and menus are rendered per viewer from the
  in-process caches; a tile or menu link write purges the site tag, as tile and
  menu writes do today; a media write purges the tags of the items that use it
  (from `item_reference`, through the edge cache's queue, which asks for
  everything past 500 tags).
- **Cross site**: every new table and column is per site; a `Media` field may
  only name media of the item's site; a menu link's target and parent must be
  in its site; a placement's tile must be in its site.

## Performance at scale

Targets: 100,000,000 items, of which 10,000,000 media, 100,000 tiles and
100,000 menu links. `trovato generate` gains `--media N`, `--tiles N` and
`--menu-links N` (BG15c, BG15n and BG15s add one flag each, deterministic as
the generator's other rows). Every row of the table below names the part whose
test checks its plan with `EXPLAIN` on a seeded fixture and fails on a
sequential scan of `item`, `item_reference`, `file_managed`, `url_alias` or
`redirect`. Seeds stay inside the 30 second test budget
([ci-time budgets](../../.config/ci-budgets.txt)): 10,000 to 100,000 rows written
by the generator's set based SQL, with the table's planner statistics set to
the production scale (`pg_class.reltuples` and `relpages` written by the test
on its own scratch database after its last `ANALYZE`, with autovacuum off for
those tables) so the plan the test sees is the plan a 10,000,000 row table
gets; a part that finds this unstable seeds more rows instead and says so. All item indexes are partial
on `kind` and built concurrently in `-- no-transaction` migrations.

| Hot query | Index | Plan the test must observe | Part |
|---|---|---|---|
| Media library, newest or oldest | `(tenant_id, created DESC, id DESC) WHERE kind = 5` | Index Scan, `ORDER BY created DESC, id DESC` with keyset `(created, id) < ($c, $i)` (oldest first: the same index backwards, `>`), Limit 50 | BG15h |
| Library, recently changed | `(tenant_id, changed DESC, id DESC) WHERE kind = 5` | the same | BG15h |
| Library by name | `(tenant_id, lower(title), id) WHERE kind = 5` | the same | BG15h |
| Library, each of those sorts with one type | the same three with `type` after `tenant_id` | the same | BG15h |
| Library "mine", newest | `(tenant_id, author_id, created DESC, id DESC) WHERE kind = 5` | the same | BG15i |
| Library with status, language, another author or missing alt | the sort's index | Index Scan with the filter, at most 5,000 rows examined per page | BG15i |
| Library words | the sort's index, the vector tested per row | Index Scan with the `@@` filter, at most 5,000 rows examined per page | BG15i |
| Picker without JavaScript, 50 newest of the allowed types | the type sort index | one Index Scan, Limit 50, per allowed type, merged | BG15l |
| File to media | `file_managed (media_id)` and the primary key | Index Scan, one row | BG15g |
| Serve a file | `item_aggregate` primary key; else `item_reference_published`, then the other references by primary key | one row on the fast path; else Index Scan with the access predicate, stopping at the first visible source | BG15g |
| Media usage ("used in"), keyset | `item_reference` primary key `(target_id, source_id, ...)` | Index Scan with keyset on `source_id` and the access predicate, Limit 50 | BG15j |
| Media use count | `item_aggregate` | one row | BG15j |
| Delete check | `item_reference_published`; primary key with `stage_id` | Index Only Scan, Limit 1, twice | BG15j |
| References of one item, on write | `item_reference_source` | Index Scan, the item's rows | BG15b |
| Media of a page's `Media` fields | primary key of `item`, primary key of `file_managed` on the file id the source field holds, then `item_reference` primary key | one statement for the page's own fields or its rows; one more when items drawn through a reference lens have others | BG15k |
| Tiles of a page, cold | `tile_placement_region`, then `item` primary key | two Index Scans; 0 statements warm | BG15r |
| Tile library, 100,000 tiles | `(tenant_id, type, lower(title), id) WHERE kind = 6` | Index Scan with keyset, Limit 50 | BG15q |
| Item delete cascades | `tile_placement_tile`, `redirect (target_item_id)`, `item_reference` primary key | Index Scans | BG15o, BG15w, BG15b |
| Menu load, cold | `(tenant_id, menu_name, id) WHERE kind = 7` | Index Scan over the rendered menus' links, at most 10,000 per menu | BG15u |
| Menu admin of one menu | the same | Index Scan | BG15v |
| Links to a deleted item | `item_reference` primary key on `target_id` | Index Scan | BG15v |
| Parent cycle and depth check | `(tenant_id, menu_name, id) WHERE kind = 7` | Recursive CTE up, at most `max_depth + 1` probes; one Index Scan of the menu's links for the height below; an Index Only Scan count that stops at 10,001 | BG15t |
| Menu cycle check (stage save, Live save, publish) | the menu index, `stage_item_revision (item_id)` | Index Scans over one view of one menu, at most 10,000 links, independent of the number of open stages | BG15zb |
| Alias lookup | unique `(tenant_id, alias, language, stage_id)` and `lower(alias)` | as today: Index Scan, cached | BG15x |
| Stage shadow of a Live alias | `url_alias (item_id, language, stage_id)` | Index Scan inside the same statement | BG15x |
| Redirect lookup | unique `(tenant_id, source, language)` | as today: Index Scan, cached | BG15w |

No statement uses `OFFSET`. Counts shown to editors come from `item_aggregate`
or are not shown.

Page statement budgets (from `performance_counts/`, recorded by each
part):

| Page part | Today | After | Recorded by |
|---|---|---|---|
| Tiles (front, item, category, search) | 4 warm, 4 cold | 0 warm, 2 cold (3 in another language); one more cache lookup | BG15r |
| Menus (every page with navigation) | 0 warm; 1 cold with no links, 2 with links, 3 in another language | the same | BG15u |
| Aliases | unchanged | unchanged | BG15x |
| A page with `Media` fields (new item and gather pages in the fixture) | today's file lookups | one statement per page for all its media | BG15k |
| A file request | today's count, which BG15g records on the old code first (the access check runs twice for a signed in viewer) | the same | BG15g |

## Plugin API compatibility

The contract changes by addition only ([Versioning.md](Versioning.md)).

- `FieldType::File` keeps its value (a `file_managed` id) and its meaning for
  plugins and the JSON API; `UploadedFile` (`tap_api` multipart uploads) keeps
  its id and URL; `doc-convert.convert-file` keeps taking a `file_managed` id.
  A file a plugin stores through `save-item` in a `File` field gets its media
  item from `content::media::adopt_files`, like any other (below).
- `tap_menu` and `MenuDefinition` are unchanged: code links stay in the
  registry. `tap_admin_nav` is unchanged.
- `tap_item_insert`, `_update`, `_delete`, `_presave`, `_view` and `_access`
  fire for kind `content` only (BG11a); a plugin that wants media, tile or
  link items lists `media`, `tile` or `menu_link` in BG11a's
  `item_tap_kinds` manifest key, and the payload then carries `kind`.
  `trovato_media`'s `tap_item_access` for its old `media` type is removed with
  that type (it is an in tree plugin).
- `FieldType::File` is marked deprecated in the SDK (its values keep working
  for all of 1.x; removal only in a 2.0), since new fields use `Media`.
- Additions: `FieldType::Media`; `MediaSourceDefinition`, `tap_media_source`
  and `tap_media_source_metadata`; the `target_item` key of a `Link` value;
  `item-api.get-item` answering for a media item the caller may view (it
  already returns any item by id).
- Tiles had no plugin API (types are kernel code); menu links had none beyond
  `tap_menu`. Config export keeps reading `tile.*.yml` and `menu_link.*.yml`
  files for 1.x: config import maps a tile file to a tile item and one
  placement, and a menu link file to a link item, so an exported site from
  before the move imports.
- Plugins that declared `db_tables` on `tile`, `menu_link` or `file_reference`:
  none in tree. Kernel table shapes are not part of the frozen contract
  (BG11a), and no view is kept for them.

## Upgrades

Before launch, a move breaks the previous release: each move is an
`_incompatible_` migration (pre-approved decision 2), with planned downtime
noted in `UPGRADING.md`, and the previous binary refuses to become ready on the
new schema (`crates/kernel/src/migration_rule.rs`). No dual reads, shims or
expand then contract steps. Each move uses BG11a's three file pattern (create
targets and a procedure; a `-- no-transaction` file that `CALL`s it and commits
every 10,000 rows by keyset; a file that checks the counts and drops the
source).

- **Files to media (BG15f, then BG15g)**: revisions are immutable, so no
  revision is rewritten. The plugin's `media` content type is converted in
  place into a media type: its `item_type.kind` becomes `media` with source
  `file` accepting every MIME type, its field names stay (`field_file` is the
  source field, `field_alt_text` its alt field, beside a new `decorative`
  field and the published image rule), and its items' `item.kind` becomes 5,
  ids, type and revisions unchanged. BG11a refuses a kind change on a type
  with items and a kind 5 type on a kind 0 row; the migration lifts those two
  checks for its own statements (a session setting the triggers read) and
  says so in its header, because there is no other way to move rows whose
  revisions cannot change. Every other permanent `file_managed` row gets a new
  media item of type `image`, `document`, `video` or `audio` by MIME type
  (author the uploader, title the file name, `alt` from `alt_text`,
  `decorative` true when `alt_text` was the empty string, published when it has
  alt text or is not an image, unpublished otherwise), and every file's
  `media_id` is set. `item_reference` is filled from `File` fields, embedded
  `/files/` paths and the old `media` type's references; the `trovato_media`
  permissions are renamed as listed under [Permissions](#permissions); the
  `media_browser` gather and its `/media` alias are deleted (BG15f).
  `file_reference` and `file_managed.alt_text` are dropped when serving
  switches (BG15g).
- **Tiles (BG15p)**: every `tile` row becomes a tile item (id kept, type from
  `tile_type`, fields from `config`, one revision) and one placement
  (`machine_name` kept, `region`, `weight`, `status`, conditions from
  `visibility` rewritten so every stored rule keeps its meaning: the
  characters the new grammar reads as syntax (`?`, `[`, `]`, `{`, `}`, `\`
  and any `*` but a final one) are escaped, and a final `*` becomes `**`); `tile` is dropped. A row whose `visibility` does not
  validate stops the migration naming it.
- **Menu links (BG15u)**: one `menu` row per distinct `(tenant_id,
  menu_name)`; every `menu_link` row becomes a link item (id kept, parent kept,
  `path` `/item/{id}` or an alias of one becomes an item target, any other path
  stays a `uri`, `hidden` becomes status 0); `menu_link` is dropped. Existing
  cycles (none should exist, but the schema allowed them) are cut at the link
  with the greatest id, and the migration logs each.
- **Aliases (BG15x)**: `url_alias.item_id` from `source = '/item/{id}'`;
  `item_revision.alias` is added NULL ("not recorded") and no revision is
  rewritten; claims written from the current `url_alias` rows; rows of other
  stages stay as stage rows.
- **Redirects (BG15w)**: additive columns with defaults, sources normalized;
  not incompatible.
- URLs that answered keep answering: `/media` (now the library for editors,
  403 for others, where it was a public grid of `media` items: the one URL whose
  answer changes, noted in `UPGRADING.md`), `/admin/media` (its list until
  BG15h, a 301 after), tile and menu admin paths (working through the
  services' facades after each move, a 301 once their new screens land),
  every alias and redirect.
- Each move switches the service behind the old screens in the same part, so
  nothing between a move and its screens is broken: `TileService` and
  `MenuLinkService` keep their signatures and read and write tile and link
  items and placements, so the tile admin, the menu admin and the item form's
  menu settings work unchanged until BG15q and BG15v replace them; alt text,
  once the file form goes, is edited on the media item's generic item edit
  form until BG15j's media forms.

## What we chose not to build

- No per use override of a media item's caption or crop in this plan; the
  formatter shows the media's own.
- No media folders or collections; filters and words search the library.
  (Wagtail and Strapi have them; a later addition is a `category` on media
  types, with no schema change.)
- No standalone public media pages.
- No plugin tile renderers; no layout of tiles inside a region beyond weight.
- No materialized menu tree.
- No alias items and no redirect items.
- No pattern redirects, URL tester, trailing slash setting or mega menu
  rendering (out of scope; the storage for each is in place).
- No remote storage backends beyond `FileStorage`; no image editing.

## Part plan

Each part is one pull request of under two hours of agent work, based on
`main`, with its tests written first and failing on `main` before the code.
Each part updates the documents its change makes wrong (the content model, the
admin and plugin guides, `UPGRADING.md` for a migration), the
`performance_test` counts and recorded SQL when it changes a page's
statements, and the `EXPLAIN` checks of the rows it owns in
[Performance at scale](#performance-at-scale). Run ids follow BG15a. A part
that holds a migration and screens is split in two before it starts, not after
an hour: every part below already has one of the two.

Order: the reference index first (BG15b), because media usage, file serving
and menu link targets all read it; then three independent chains, media
(BG15c to BG15m), tiles (BG15n to BG15r) and menu links (BG15s to BG15v); the
redirect storage (BG15w) at any time; aliases (BG15x, BG15y) once redirects
exist; and stages for the three kinds last (BG15z, BG15za, BG15zb), as BG11a
puts its stages last.

BG11a parts named below by run id: BG11b (field constraints and
`check_item`), BG11c (rules across fields, including `required_when`), BG11e
(unique fields, `item_unique` and `apply_row_effects`), BG11f (item kinds and
the listable predicate), BG11g (the Kind access step), BG11h (the aggregate
store), BG11u (stages for non content kinds).

### Reference index

1. **The item reference index (BG15b).** Done.
   Scope: `item_reference` as specified, written by `apply_row_effects` from
   `RecordReference` fields (the `File` mapping joined in BG15ca, the
   `Media` mapping joins in BG15k; `Link` values with `target_item` moved to BG15s, which adds the
   key); `source_live_published` kept on status and stage changes; stage
   revisions' rows with their stage; `trovato references rebuild`, which is
   the backfill of existing `RecordReference` values (`UPGRADING.md` says to
   run it once after the upgrade).
   Migration: additive (the table and its two indexes in one file, built on
   the new, empty table).
   Tests first: `crates/kernel/tests/item_reference_test.rs`: an item with two
   references written through `ItemService`, `trovato import`, config import
   and plugin `save-item` gets two rows each; an update dropping one drops its
   row; deleting either side deletes the rows; a stage revision's reference
   survives a Live edit and moves to Live at publish; unpublishing the source
   clears `source_live_published`; the rebuild yields the incremental rows;
   `EXPLAIN` of the per item read. Fails on `main`: no table.
   Waits on: BG11e. Unblocks: BG15c, BG15s.

### Media

2. **Media kind, types and the published image rule (BG15c), in two pull
   requests.** Split as planned below; BG15d and BG15e need only 2a.

   **2a. Media kind, media types and file ownership (BG15ca).** **Built.**
   Scope: the kind `media` (code 5) as one row of `item_kind`;
   `file_managed.media_id` and its concurrent index, with a file's deletion
   taking the untouched media item made for it; `settings.media` naming a
   source and its source field, checked on every save of a media type, with
   the kernel's five sources as plain definitions (`content::media::SOURCES`)
   and metadata written on save (`image`'s width and height, read with the
   `image` crate, and every file's MIME type and size); the five default
   types shipped as `trovato_media` configuration (its migration
   `005_media_types.sql`, which skips a name a site already uses and warns),
   their metadata fields system fields (`settings.system`) left off every
   form; `File` values mapped into `item_reference` through `media_id`, a
   media item's own source field naming itself and so writing no row;
   `content::media::adopt_files` creating the unpublished media item of a
   `File` value, called by `ItemService`, `trovato import` and config
   import; media Live only until BG15z (`ItemService` refuses a media item's
   save in a stage).
   Migration: additive.
   Tests first: `crates/kernel/tests/media_items_test.rs`: the five types
   with their `settings.media`, and a type naming an unknown source refused;
   an image media item from an upload gets `width`, `height`, `mime`,
   `filesize`, and a document `mime` and `filesize`; a plugin `save-item`, a
   `trovato import` and a config import each with a new image in a `File`
   field save and create one unpublished media item owning the file, once;
   the item's one `item_reference` row targets the media item; a media item
   is refused in a stage; and media items are absent from every listing of
   BG11f's listing test (`item_kinds_listing_test`, extended with a media
   type). Fails on `main`: no `content::media`, no kind `media`.
   Waits on: BG15b, BG11f. Unblocks: BG15cb, BG15d, BG15e.

   **2b. The rule grammar and the published image rule (BG15cb).** **Built:**
   `when` takes one condition or a list that must all hold, and `status`
   (`"1"` published, `"0"` not) is a condition's field
   (`content::rules::TypeRule`; plugins declare a list through
   `FieldDefinition::required_when_all`); `trovato_media`'s
   `006_image_alt_text_rule.sql` adds the rule to the installed `image` type;
   `trovato generate --media N` seeds media items, each owning its file row.
   Scope: the two additions to BG11c's rule grammar (`when` lists, `status`
   in a condition); the `image` type's rule (a published image has `alt` or
   is decorative); `trovato generate --media N`.
   Migration: a `trovato_media` plugin migration that adds the rule to the
   `image` type (the kernel schema is unchanged).
   Tests first: a published image without `alt` and not decorative is
   refused with the `required_when` code through the form, the JSON API, MCP
   and plugin `save-item`; the same unpublished saves, and publishing it is
   refused; a decorative image saves.
   Waits on: BG15ca, BG11c. Unblocks: nothing else in this plan.

3. **Media sources for plugins (BG15d).**
   Scope: the source registry; `MediaSourceDefinition`, `tap_media_source`
   and `tap_media_source_metadata` (WIT and SDK additions, `KNOWN_TAPS`); a
   plugin source's metadata through the queue after the save; a test plugin
   declaring one source.
   Migration: none.
   Tests first: `crates/kernel/tests/media_source_tap_test.rs`: the test
   plugin's source is offered when adding a media type; a media item of it
   saves, and its metadata fields arrive after the queue runs; a source naming
   a MIME type the kernel refuses to store is refused at boot with the plugin
   named. Fails on `main`: no tap.
   Waits on: BG15ca. Unblocks: plugin sources (oEmbed providers, document
   previews).

4. **Media access and permissions (BG15e).** Built.
   Scope: the media Kind rule; the six editor and two administration
   permissions declared by `trovato_media`; "the media the viewer may use";
   the Lean model rule and theorem; the differential cases.
   Migration: none (the old permissions are renamed by BG15f).
   Tests first: cases in `crates/kernel/tests/fixtures/access_cases.json`: a
   published media item used only by a draft is not visible to an anonymous
   viewer and is to the draft's author; an unpublished media item used by a
   published post is visible to its readers; a holder of `view any content`
   sees no unused media; `edit own media` edits own and not others';
   `access media overview` and `edit any media` see another's unpublished
   media; a signed in viewer with none of these sees their own unused media
   and not another's; `administer media` sees all; `create media` creates;
   and, in `crates/kernel/tests/media_access_test.rs`, the used by fact through
   the item check and the SQL site rule, and "the media the viewer may use",
   never another site's. Failed on `main`: no media rule.
   As built, the media rule also keeps the stage step (a missing stage, or an
   Internal one for the anonymous visitor, denies), so the Lean theorem that
   the anonymous visitor never gets an item on an Internal stage holds for
   media too; and the SQL counts a using item on Live in no group, leaving a
   source a group or another stage opens to the item check.
   Waits on: BG15ca, BG11g. Unblocks: BG15f.

5. **Files move into media: the migration (BG15f).** **Built.**
   Scope: the `_incompatible_` batched move of [Upgrades](#upgrades) up to,
   not including, the serving switch: the `media` type converted in place,
   new media items for every other permanent file, `media_id` set, references
   filled, permissions renamed, the `media_browser` gather and `/media` alias
   deleted; `UPGRADING.md`.
   Migration: `_incompatible_`, three files.
   Tests first: `crates/kernel/tests/media_move_test.rs` on a fresh database:
   seeded files (an image with alt text, one decorative, one NULL, a document,
   a video), a `media` content item with two revisions, items referencing
   files by `File` field and by an embedded `/files/` path; after the move
   every permanent file has exactly one owner, the `media` item keeps its id,
   type and both revisions with kind 5, `alt`, `decorative` and status match
   the rules above, references exist, every role holding an old media
   permission holds its new one. Fails on `main`: no media kind.
   **Split if needed**: the converted `media` type and its revisions first;
   new media items for the other files, references and permissions second.
   As built, in one pull request
   (`20261231045156_incompatible_files_into_media.sql` and the two after it):
   - The reference index takes embedded `/files/` paths at every write too, not
     only in the move: otherwise the next save, or a rebuild, would delete the
     rows the move wrote.
   - `trovato_media` no longer declares the `media` content type, and has no
     `tap_item_access`. Its migrations 001 to 006 are unchanged, and
     `007_files_into_media.sql` undoes them on a new install.
   - A media item needs an existing media type, so the move makes the default
     types it lacks. A site's own type of the same name stays, and the media
     type is `media_{name}`.
   - An uploader with no account on the file's site is replaced as author by
     that site's `system` account.
   - The release before the move gave a file an `image` item whenever an old
     `media` item holding it was saved. The `media` item takes such a file back,
     and the other is deleted when nobody touched it and nothing names it. Two
     old items that share a file both keep showing it: the lower id owns it, and
     a media item is not refused a file an earlier revision of it holds.
   - Serving is unchanged, and it counts no media item as a use of a file. So
     the move records in `file_reference` that content using a published old
     `media` item uses its file, or the page would lose its picture. That row
     lasts until the page's next save, which writes only its own files. BG15ga
     closed this by serving through `media_id`. For the same reason a file no
     item uses gets no `file_reference` row for its new media item, since the
     row would take the file from its uploader.
   - A published old `media` item that nothing uses is not public any more, by
     the media rule of part 4. The checks warn with the count.
   Waits on: BG15e. Unblocks: BG15g.

6. **Files move into media: serving (BG15g).** **Split in two, both built.**
   **6a. Files served through their media item (BG15ga).** **Built.** The file
   and derivative routes, `MediaViewer` and `MediaScope` decide by `media_id`,
   the media view rule and `item_reference`, on the exact path alone, with
   `media_stage_id` added and honoured, and the edge purge of file addresses.
   Migration: additive (`20261231073006_file_media_stage.sql`).
   As built:
   - A file has holders: its owner, and any older media item whose source field
     names it. It is served when any holder may be viewed.
   - The media view rule is wider than the rule of files was. A media item's
     author, and a holder of `administer media`, `edit any media` or
     `access media overview`, open its file whatever uses it, a draft or a
     private group's post included. Before, only `access files` did that.
   - A page that names a media item itself does not open its file while that
     media item is a draft or in a group. The view rule alone would, and would
     show visitors pictures an editor had hidden before the move. A `Media`
     field (BG15k) names media items too, so BG15k decides whether it keeps
     this (`access::files::shown_by_use`).
   - A file with no owner keeps the earlier rule, `file_reference` included, so
     one named in text by its address before it had an owner is not lost. When
     it gets an owner, the references of every item naming it are written.
   - One statement decides, whatever the number of uses. A file used in a group
     takes one statement fewer per viewer asked about: the viewer's standing in
     the group is read inside it.
   - The holders are found first, in a materialized subquery. In one flat query
     the planner prices the uses of a holder once for each use of the owner,
     which made PostgreSQL compile the statement on every request.
   - One cache tag per file, `/files/{path}`, is on the file and on all its
     derivatives, so a purge need not know which derivatives exist.
   **6b. The rest (BG15gb).** **Built.** The `media_public_uses` fast path, a
   media item for every file an item uses, the file alt form's removal,
   `/admin/media` through `media_id`, and the drop of `file_reference` and
   `file_managed.alt_text`. `trovato_media` needed no rewrite: BG15f had already
   taken its content type and its `tap_item_access` out, and its menu entry and
   eight permissions are the ones planned here.
   Migrations: `20261231150231_media_public_uses.sql` and its index (additive),
   and `20261231160935_incompatible_drop_file_reference.sql`.
   As built:
   - `item_reference` has a marker, `public_use`, on each row the count holds.
     A write changes the marker and then moves the count by the markers it
     changed, two statements of one transaction that holds the item's row lock,
     so a write that is repeated, or a rebuild beside writes, never counts a use
     twice.
   - The read of a file looks its count up by its primary key. When the count is
     above zero, the same statement confirms it from the items of the marked
     rows, the first of them as a rule and never more than eight, because a
     plugin may write `item` past the kernel.
   - A use through a `RecordReference` is not counted, so the exact path keeps
     deciding it. Whether a `Media` field's uses count is for BG15k, with the
     rule it already has to choose.
   - The media item must be on Live. One on an Internal stage is not shown to an
     anonymous visitor by the items that use it.
   - "No `tap_item_access` plugin for the type" is always true for a counted
     use: plugins are not asked about an item its own row publishes.
   - A count that is too low is safe. A type that becomes a group type closes
     the uses by its items in the same transaction, on the site that owns the
     type, or on every site for a type of the network. It waits only for the
     writes of items of that type, by an advisory lock on the type's name.
     Whether a viewer holds `access content` is asked on every request.
   - The upgrade leaves the counts of existing files at zero.
     `trovato aggregates rebuild media_public_uses` fills them.
   - An item's save gives a media item to a file named only by its `/files/`
     address too, and the migration does so for the files already stored. So
     its uploader, the author of its media item, opens it whatever uses it, as
     BG15ga decided for attached files.
   - A family no media type takes gets the default type when a file of it is
     first used (`media_type_ensure`). Before, the file stayed without an owner,
     and only `file_reference` served it.
   - Config import's `alt_text` gives an image its first words. It never
     replaces words its media item has.
   - Deleting a media item that is in use leaves its file with no owner until
     an item that uses it is saved again. Each other item that used it gets the
     file back when it is saved itself, changed or not. BG15j refuses that
     delete.
   - An account deleted with its content released as anonymous keeps a media
     item where its type and every release policy allow it. One they forbid goes
     with its file, also when a released post shows it.
   - The accessibility report lists the image media items nobody has described,
     used or not. A decorative one, and an upload with no media item, are no
     longer listed.
   The plan of both parts:
   Scope: file and derivative serving through `media_id`, the media view rule
   and `item_reference` (the `media_public_uses` fast path, then the exact
   `EXISTS` stopping at the first visible source); `MediaViewer` and `MediaScope` on media items; the edge cache
   purge of file URLs; the file alt form and `FileService::set_alt_text`
   removed, its link pointing at the media item's generic edit form;
   `/admin/media` listing through `media_id`; `media_public_uses` in
   `item_aggregate` with the fast path; `trovato_media` rewritten (no content
   type, its new menu entries); `file_reference` and `file_managed.alt_text`
   dropped.
   Migration: `_incompatible_` (drops `file_reference`).
   Tests first: `crates/kernel/tests/media_serving_test.rs`: a table of files
   and viewers (anonymous, author, editor, a group member) whose expected
   answers are recorded by the test's first commit against the old code, and
   the same answers after; a file of a media item's earlier revision is served
   by the same rule; a media item used by a group private post first and a
   public post second is served to anonymous; 10,000 draft references and one
   published one, with production statistics, use the published index (an
   `EXPLAIN` assertion, not a timing); a media item with no public use and
   10,000 private uses answers the exact path with one statement, measured;
   `media_public_uses` follows publish and unpublish of a using item; a file
   with `media_stage_id` set is not served to Live readers; the statement
   count of a file request is unchanged; `/admin/media` lists the moved files
   and their alt text is edited on the media item's form. Fails on `main` for
   the revision case.
   Waits on: BG15f. Unblocks: BG15h, BG15k.

7. **The media library list (BG15h).** **Built.** The list is
   `crates/kernel/src/content/media_library.rs` and its pages
   `crates/kernel/src/routes/media_library.rs`. Each page is one statement
   with `LIMIT 51` that the planner reads as a scan of the sort's own index,
   forwards or backwards (`media_library_test` explains every shape on the
   real statistics of 20,000 rows of ten sites, not at production scale); a
   link whose cursor no longer leads anywhere runs a second such statement for
   the first page. The rows' items follow by primary key, then the files a
   grid pictures or the authors a table names. Search's own statements ask
   for content by kind, so the vector of kind 5 changes no search result. Its
   postings are in `idx_item_words` too, which keeps every kind but
   translations and comments, so a public search for a word many media hold reads their
   postings before its kind test drops them; BG15i, which first reads the
   words, weighs that against the statements that list every kind.
   Scope: `GET /admin/content/media` and `GET /media`; `/admin/media` 301;
   grid and table; the
   five sorts alone and with one type; keyset pager; kind 5's search vector in
   `item_search_vector` and its GIN index; the indexes of its rows in
   [Performance at scale](#performance-at-scale); BL-115's `/media` closed.
   Migration: indexes, `-- no-transaction`.
   Tests first: `crates/kernel/tests/media_library_test.rs`: 120 media items
   of three types page by cursor with no row twice or missed, under each sort
   and each sort with a type; anonymous `/media` answers 403 and an editor's
   200; `?page=3` answers 301 to the first page; `EXPLAIN` of each listing
   statement at production statistics uses its index; the admin a11y sweep
   includes the page. Fails on `main` (`/admin/content/media` is 404).
   **Split if needed**: the table display with its sorts and pager first; the
   grid display and `/media` second.
   Waits on: BG15g. Unblocks: BG15i, BG15j, BG15l.

8. **Library filters and the browse API (BG15i).** **Built.** The filters are
   `Filters` in `crates/kernel/src/content/media_library.rs`. Type is in every
   sort's index, and one author ("mine", or another by name) has
   `idx_item_media_author_created`, read newest or oldest first without a type.
   Any other filter is a column of the page's one statement: the sort's index
   is walked under `LIMIT 5000`, each row tested and numbered, and the page is
   its first 50 matches (a 51st says that more follow), or the 5,000th row
   when it got that far (the "continue searching" cursor). A page is one such
   walk: one back to the start shows the matches it found there rather than
   walking again from the start, and a page with no match links to the pages
   on either side through the first row it examined. "Missing alt text" lists
   a row only to a viewer who may read its alternative text and decorative
   mark, and "mine" with another author's name is nobody's media. Words are
   `@@` against kind 5's vector with
   `plainto_tsquery`, tested per row the same way; no hint replaces the
   results. The author field offers, through a `datalist`, the names that
   start with what was typed and the authors the page names, so it needs no
   script. `/api/v1/media/browse` stays a list of files (`id` the file's), with
   today's scope and `total`, now read by keyset on the chosen sort with the
   media item of each row joined by primary key; a holder of the three media
   permissions reads every media item's file through `MediaViewer`, as since
   BG15g. The two old pickers follow `next`.
   Scope: the filters (status, language, author, "mine", missing alt, words)
   with the 5,000 row bound and "continue searching"; the word search cap;
   `/api/v1/media/browse` on media items (permission, "may use", `after`, the
   added keys).
   Migration: one index (`author_id`), `-- no-transaction`.
   Tests first: `crates/kernel/tests/media_library_filters_test.rs`: each
   filter narrows; a filter matching one row in 6,000 stops at 5,000 examined
   and continues from the cursor; a word matching more than 1,000 says "refine
   your search"; the browse API keeps today's keys, refuses `page=2`, lists
   another user's unpublished media only to a holder of `access media
   overview`, `edit any media` or `administer media`. Fails on
   `main`.
   Waits on: BG15h. Unblocks: BG15m.

9. **Media add, edit, delete and bulk delete (BG15j).** **Built.**
   Scope: the add type chooser and forms, edit, delete with the usage refusal
   and the forced delete, the "used in" list by keyset with the access check,
   bulk delete with its confirmation, `media_uses` in `item_aggregate`; edge
   cache purge of users on a media edit.
   Migration: none.
   Tests first: `crates/kernel/tests/media_admin_test.rs`: deleting a media
   item used by a published item, or by an open stage revision, is refused and
   names it; `administer media` with the force box deletes and the using item
   renders without it; a media item used only by an unpublished item deletes
   after the confirmation names it; bulk delete of five, two used, deletes
   three; "used in" pages by cursor and hides a draft the reader may not view;
   the use count follows adds and removals. Fails on `main`.
   **Split if needed**: add and edit first; delete, the forced delete, bulk
   delete and "used in" second.
   Waits on: BG15h, BG11h. Unblocks: image crop centre (with BG15m).
   As built, in one pull request, without the split: the forms are
   `admin_content`'s under the library's addresses (`/admin/content/media/add`
   and `/add/{type}`, `/{id}/edit` with "used in" below the form); delete and
   bulk delete are `crates/kernel/src/routes/media_admin.rs`, each delete the
   `media_delete` tool over `content::media_usage::delete`. The two checks are
   `SELECT 1 ... LIMIT 1` probes (an `EXISTS` hides its `Limit` node), one of
   the partial index `item_reference_published` and one of the primary key,
   both Index Only Scans at production statistics, and carry no site filter:
   the media item is read on the site first, and its rows are its site's. A
   refusal names up to ten users the actor may view; "used in" reads twenty
   rows a page and says how many it hid only to `administer media`.
   The delete is `ItemService::delete_media`: the uses are checked again in its
   transaction once it holds the media item's row, which a new reference must
   share, and the rows of its files go in that transaction, their addresses
   queued in `pending_file_erasure` until their bytes are gone. The generic
   delete, its tool and a plugin's `delete-item` go through it unforced
   (`ItemService::delete_unless_used`), so they are refused a used one; the
   library forces for `administer media`, and the kernel's own deletes
   (retention, the command line) go as before. "Used in"
   pages by a cursor anchored on the last row shown, with a count of the rows
   read past it, so an address never names an item the reader may not view.
   `media_uses` counts every `item_reference` row naming a media item, moved
   by each statement that writes the rows (`references::write`, `move_rows`,
   `drop_stage`, `rewrite`, the menu links' references, and a delete's
   `release`, a menu link's included), written for media targets alone, and
   is recounted by `trovato aggregates rebuild media_uses`. A media edit queues
   the purge of its users' item tags through the edge cache's own queue, which
   asks for everything past its 500 tags. The generic delete screens send a
   media item to its own.

10. **The Media field and its formatter (BG15k).** **Built.**
    Scope: `FieldType::Media` (SDK addition) and `File` marked deprecated;
    its settings and the field UI offering it (and no longer offering `File`
    for new fields); `check_item` judging allowed types, site and
    viewability; `Media` values into `item_reference`; the formatter with one
    read per page; `performance_test` gains an item page and a gather page
    with `Media` fields.
    Migration: none.
    Tests first: `crates/kernel/tests/media_field_test.rs`: a field allowing
    images only refuses a document id through the form, JSON API and plugin
    `save-item`; cardinality 2 refuses three; another site's media is refused;
    the formatter prints `alt`, an empty `alt` for a decorative image, and
    skips a deleted media id; `item_reference` holds the uses; a gather page of
    20 rows with media runs one media statement. Fails on `main`: no `Media`
    type.
    Waits on: BG15g. Unblocks: BG15l.
    As built:
    - The rule `shown_by_use` had is kept for a `Media` field. A media item that
      is unpublished, not on Live or in a group is shown by no `Media` field to a
      visitor, and its file is not served for that use, so the page and the file
      route agree and a picture an editor hid does not come back. Who sees every
      media item, and its author, see it on the page. The form marks such a
      choice and a save warns of it.
    - Uses by a `Media` field are not counted in `media_public_uses`, as those by
      a `RecordReference` are not: the exact path decides them.
    - The formatter is one look, `media`, the default of the field in every lens,
      and `image`, the galleries, `file_table` and `media_player` take a `Media`
      field too. It draws by what the media item holds, not through a lens of the
      media type.
    - `content::media_load` is the one read. It gives each media item the shape
      of a file entry, keyed by the media item's id, so `referenced_files`, a
      gather row's `files` and every image look read it. A listing's rows bring
      what their gather read, and nothing is read twice. Items drawn through a
      reference lens are known only once they are loaded, so media that only
      they name take one more statement, however many such items there are, as
      their files do.
    - Nothing keeps the media of an item between requests: who may see one turns
      on the viewer, the use and the stage. Each is a tag of the page, so a page
      held by a cache is purged when it changes.
    - A media item's own field limits hold on the page that shows it. One whose
      source field the viewer may not see is skipped.
    - An item's version in a stage that names a Live media item does not show it
      to a reader who could not see it otherwise: the file route judges a Live
      file by its Live uses alone. A file that waits on the stage shows there.
    - A media item has no page, so the transcript is on the page that plays it,
      in a closed `<details>` under the player that a link opens.
    - No upload takes an audio or a video file yet, so a player draws only what
      an import brought.
    - What an item stores already is not judged again, so a media item deleted or
      hidden since never blocks a save, also one that adds another.
    - Imports, configuration imports and comments have no writer to ask, or no
      form field: they are judged by kind, type and site alone.
    - The widget was a select of the media chosen and the newest 50. BG15l
      replaced it.

11. **The picker without JavaScript (BG15l).** **Built.**
    Scope: the widget's markup: the select of the chosen, the "Find media" rebuild keeping form state, the upload
    input with alt text creating the media item on submit; its server side
    handling for every cardinality.
    Migration: none.
    Tests first: `crates/kernel/tests/media_widget_test.rs`: a form post with
    the upload input and alt text creates the media item and references it; a
    published image upload without alt text redisplays the form with the
    `required_when` error next to the input; "Find media" re-renders the form
    with the other values kept and the select filtered; the select lists the
    newest of two allowed types merged. Fails on `main`.
    Waits on: BG15h, BG15k. Unblocks: BG15m.
    As built:
    - The first render lists the chosen media alone, in one statement for every
      `Media` field of the form, and none when nothing is chosen. The newest are
      listed once they are asked for. The number of statements that read the
      chosen media is therefore the same however many fields and types the form
      has; how long they take still grows with what is chosen. The size limit
      of an upload is read once for the form, and only when a field that can be
      changed takes a file.
    - A search is one statement: for each allowed type one scan of
      `idx_item_media_type_created`, or one of `idx_item_media_created` for a
      field that takes every type, merged. The 5,000 rows are shared between the
      types. The scan orders by site first, with the site given as a list of one,
      so no index on the time alone can serve it and read through other items.
    - "Show older" is offered when the list is full or the bound ended the
      search. It goes on after the last media item listed, or the last looked
      at, so there is no `OFFSET`. That place is kept in the form's state and is
      not on the page, because it may name a media item the editor may not see.
    - What each field lists is kept in the form's state, on the server. A form
      shown again for any reason (a search, an error, a preview) lists the same
      media, and a search changes only its own field. It also shows or hides each
      field with a `visible_when` condition for what was posted, so with no
      script a field another one opens is reached by any button that brings the
      form back.
    - A browser sends the form's first submit button for Enter. The form starts
      with a hidden one that saves, or searches when the words of a field were
      changed, as "Find media" stands before "Save". Which input Enter was pressed
      in is not known to the server. The browser checks the required inputs
      first, as for "Save"; "Find media" itself asks for none.
    - A form that offers an upload is sent as `multipart/form-data`. Its body may
      be as large as an upload only for a person who may create media. For anyone
      else the bytes of a file are not read, and sending one is refused.
    - `content::media_uploads` makes the media items in the transaction of the
      item's save, after the same checks as any media item (`ItemService`), and
      the tools `item_create` and `item_update` take them as `uploads`. Every
      field that names one is held to its media type. The file
      is stored just before, and removed when the save is refused.
    - A refusal by the media type's rules is shown beside the part it is about:
      the alternative text at its input, anything else at the file input.
    - The type of an upload is the allowed type that takes its MIME type most
      closely, and the source's default type when several do.
    - A preview makes no media item, so it does not show an upload.
    - Comments, tags and menu links offer no upload, as each is saved by its own
      rules. The search works on the form of a menu link too.
    - For the script of BG15m each part has a `data-` attribute and the group an
      id: `data-media-field`, `data-cardinality` and `data-media-types` on the
      fieldset `<field>--media`, then `data-media-select`, `data-media-words`,
      `data-media-find`, `data-media-older`, `data-media-more`,
      `data-media-upload`, `data-media-alt` and `data-media-decorative`.

12. **The media picker dialog (BG15m).** The part later work waits on.
    Scope: one picker script replacing `media-picker.js` and
    `admin-media-picker.js`, enhancing BG15l's markup: the dialog, the allowed
    type filter, words search, keyset "more", selection up to the remaining
    cardinality, the live region, the upload tab with the type's required
    fields, reorder and remove without drag; the `File` widget in file mode
    on the same picker; strings through `trovatoText`.
    Migration: none.
    Tests first: a Playwright spec (`tests/e2e/media-picker.spec.ts`) that,
    with the keyboard only, opens the picker on a cardinality 2 field,
    filters, selects two, cannot select a third, uploads an image whose
    missing alt text is reported in the dialog, inserts, reorders and saves;
    an axe check of the open dialog; a `File` field chooses a file through the
    same dialog. Fails on `main`: no `Media` field.
    **Split if needed**: the dialog with filter, search and selection first;
    the upload tab, reorder and the `File` widget's file mode second.
    Waits on: BG15i, BG15l. Unblocks: page builder image fields, rich text
    image insert, oEmbed remote media, image crop centre.

### Tiles

13. **Tile kind and tile types (BG15n).** **Built.**
    Scope: kind 6; the seven tile types with their fields and renderers;
    `ItemService` for kind 6; the tile Kind rule (rendering and elsewhere);
    rendering a tile item as a new function beside today's;
    `trovato generate --tiles N`.
    Migration: additive.
    Tests first: `crates/kernel/tests/tile_items_test.rs`: one tile item of
    each type renders the HTML today's tile of the same config renders; a tile
    item is refused through the JSON API, MCP and `item-api.get-item` to a
    holder of `access content` and returned to `administer tiles`; tile items
    are absent from BG11f's listings. Fails on `main`: no kind 6.
    **Split if needed**: the kind, its access rule and four tile types first;
    the other three types and `trovato generate` second.
    As built, in one pull request, without the split: eight tile types, not
    seven (`section_menu` came after this plan), with a field for every
    config key a tile holds on `main` ([Shape](#shape)), each type naming its
    renderer in `settings.tile.renderer` and `has_page` off. A type of one of
    the eight names already there with another kind stops the migration with
    a message naming it. `content::tile_kind` turns a tile item's fields into
    the config a row of `tile` holds, and
    `services::tile::render_tile_item_html` draws it through today's
    renderers, so a tile item draws byte for byte what a tile of the same
    config draws, old classes and template names included (`basic` is drawn
    as `custom_html`); the machine name, id and region are the placement's
    and are passed in. There is no `administer tiles`: outside rendering a
    tile item is seen and changed by whoever may open the site's tile screens
    where the request is, today: a holder of `administer site tiles` on a
    hosted site's own host, of `administer site` elsewhere, read into the
    access facts as `tile_permission` the way a menu link reads
    `menu_permission` (`access::tile`, the SQL site rule, and the Lean
    theorems `tile_visible_only_if` and
    `tile_visible_only_with_the_permission_here`). A tile item's
    translations are held to the same field checks as its own values. Values no constraint can judge (a text format
    that exists, a spread that parses, a language code) are a field's
    `settings.tile_value`, judged with the other field checks on every write
    path. Tile items are Live only for now (`LiveOnly`, as every kind but
    content), and `/item/{id}` answers 404 for one whoever asks. The Pagefind
    export, the dashboard's own content and the unpublished count already
    read `kind = 0` (BG11 part 5b). Publishing a tile item still needs `publish
    content`, as for any item.
    Waits on: BG11b, BG11f, BG11g. Unblocks: BG15o.

14. **Placement and typed conditions (BG15o).** **Built.**
    Scope: `tile_placement` with its indexes and the 500 bound;
    `TileConditions` deserialized and validated on save; `paths` and
    `paths_exclude` judged together; the `languages` condition; the full glob
    grammar; rendering
    regions from placements as new functions.
    Migration: additive.
    Tests first: `crates/kernel/tests/tile_placement_test.rs`: one tile placed
    in two regions renders in both and an edit shows in both; a placement
    naming an unknown role, type, language or an invalid glob is refused with
    the condition named; `paths` with `paths_exclude` both judged (on `main`
    the exclusion is ignored); a language condition; deleting the tile item
    deletes its placements (`EXPLAIN` of the cascade uses the index). Fails on
    `main`: no table.
    As built: `models::tile_conditions`, `models::tile_placement` and
    `services::tile_placement` (create, update, delete and list, each write in
    the audit log and purging the site's edge cache tag), and
    `TileService::render_placed_regions` beside `render_regions`, which reads
    the placements of the page's regions, then the tiles of those whose
    conditions hold with their renderers and translations: two statements
    whatever their number, by weight and then the tile's own title, whatever the
    page's language, as a tile's label orders it on `main`. The bound of
    500 is counted under the lock a new tile's name takes. No page draws from
    placements yet. `item.tenant_id` has no cascade, so whoever deletes a site
    deletes its items first, and the placements go with them.
    Compiling a pattern takes about 0.05 ms, and up to 1.5 ms for the
    largest allowed. The most a site may store, 1,000 placements of 200
    patterns for one theme, would take 10 seconds or more of a worker on every
    page, so part 15 keeps the compiled patterns between pages.
    Waits on: BG15n. Unblocks: BG15p.

15. **Tiles move (BG15p).** **Built.**
    Scope: the `_incompatible_` move of [Upgrades](#upgrades); pages render
    from placements and tile items; `TileService` switched to tile items and
    placements behind its signatures, so the old tile admin keeps working
    until BG15q; `tile` dropped; `UPGRADING.md`.
    Migration: `_incompatible_`, three files.
    Tests first: `crates/kernel/tests/tile_move_test.rs` on a fresh database:
    every seeded tile (one of each type, each visibility shape including
    `/dashboard*`, `/News` and `/page[1]`) renders on exactly the pages it
    rendered on before, `/News` not on `/news` and `/page[1]` on that literal
    path; a `visibility` that does not validate stops the migration naming
    it; the old tile admin creates, edits and deletes a tile after the move.
    **Split if needed**: the migration and its test first; rendering from
    placements and the `TileService` switch second.
    As built, in one pull request, without the split:
    - **One id for three things.** A tile's id is its item's and its one
      placement's, so `md5(site || ':main_menu')` still names the seeded tile.
    - **`Tile` and `TileService` are a front.** A `Tile` is one placement with
      its item, in the words of the screens, the tools and the files.
      `models::tile_store` is the Rust half of the conversion the migration does
      in SQL, and `tile_move_test` holds the two together: a file exported before
      the move imports into what the move made. An edit changes the item, a
      delete takes the placement, and the item when nothing else places it.
    - **What a stored rule meant, it means.** Beside the escapes above: a rule
      is percent decoded, since patterns are matched against the path decoded; a
      rule holding a character an address has encoded (`/café`) matched no page
      and is dropped; an empty `paths` or `roles` hid the tile everywhere and is
      a placement that is not shown; `paths_exclude` beside `paths` was never
      read and is dropped. Each is said.
    - **What cannot be carried over** stops the move by name (rules that cannot
      be read, over the bounds, an id an item has) or is kept and not shown (a
      type nothing draws, a tile of another stage, a setting its renderer refused).
      Two live tiles of one name in a site, which nothing forbade, become `name`
      and `name_2`.
    - **One statement for a page's tiles**, as before the move: the placements
      drawn under the page's theme joined to their items, in the tile's own
      words. In another language than the site's own the same statement brings each
      tile's published translation (T11 of
      [translations-as-items.md](translations-as-items.md)), and the order stays that
      of the tiles' own titles. `render_placed_regions` (part 14) stays for part 17.
    - **Compiled patterns are kept between pages**, in the process
      (`pattern_store::PatternStore`), keyed by the pattern's own text, so no
      write has to clear them and two sites with one pattern share it. The store
      holds up to 64 MiB of them, remembers a pattern that does not compile, and
      drops single entries when it is full. A save keeps what its check
      compiled, once it has committed. A page that spends more than 50 ms
      compiling logs one warning, at most one in ten minutes for a site. The patterns
      of fields (`content::constraints`) are in a store of their own of the
      same kind.
    - A site's tile items go with the site by a trigger on `tenant`, since
      `item.tenant_id` has no cascade.
    Waits on: BG15o. Unblocks: BG15q, BG15r, BG15za.

16. **The tile library, the placement screen and tile config (BG15q).**
    Scope: `/admin/content/tiles` (keyset, by type and name) and
    `/admin/structure/tiles` (placements region by region, with the
    conditions form), the old tile admin paths answering 301 to them; config
    export of `tile_placement.*.yml` and tile items;
    config import of old `tile.*.yml` files as an item and a placement.
    Migration: one index, `-- no-transaction`.
    Tests first: `crates/kernel/tests/tile_admin_test.rs`: create a tile,
    place it twice, export, import into a clean site, compare; an old
    `tile.*.yml` imports; the library pages by cursor; the a11y sweep includes
    both screens. Fails on `main`.
    **Split if needed**: the tile library and the placement screen first;
    config export and import second.
    Waits on: BG15p. Unblocks: nothing in this plan.

17. **Three paths, compiled sets and the tile cache (BG15r).**
    Scope: pages pass the alias, system path and unprefixed path; one
    `RegexSet` per region; the tile cache with
    `CacheKind::Tiles`; `performance_counts/` updated (statements and
    cache counters); `tile_render_count_test.rs`.
    Migration: none.
    Tests first: `crates/kernel/tests/tile_conditions_test.rs`: a rule
    `/about` matches the item served at `/about` (fails on `main`, which passes
    `/item/{id}`), `/item/{id}` and `/it/about`; `/blog/*` matches `/blog/x`
    and not `/blog/x/y`, `/blog/**` both, `{news,blog}/**`, `[0-9]` classes;
    `/News` does not match `/news`; a
    placement write is seen at the next render on another server after the
    generation poll; `tile_render_count_test.rs` (2 and 200 placements give
    equal statement lists).
    Waits on: BG15p. Unblocks: nothing in this plan.

### Menu links

18. **Menus as config and the menu link kind (BG15s).** **Built.**
    The first half was built by BG100 ([menus.md](menus.md)): the `menu` table and `menu.*.yml`,
    the refusal to delete a menu in use, and the item form's menus from
    `settings.menus`. This part uses that table and never makes another. When
    the links leave `menu_link`, so must the trigger that makes a missing
    menu's record, and `services::menu_edit`, which counts links there. The six
    standard menus and the tiles that draw them (`services::standard_menus`)
    read the loaded menus by name, so they need no change when links move.
    Scope: kind 7, `item.menu_name` and
    its partial index; the default link type; `Link` values with
    `target_item`, mapped into `item_reference` by `apply_row_effects` (moved
    here from BG15b); `ItemService` for kind 7 without the parent checks (BG15t);
    the menu link Kind rule; navigation reading link items as new functions;
    `trovato generate --menu-links N`.
    Migration: additive.
    Tests first: `crates/kernel/tests/menu_link_items_test.rs`: a link to an
    item renders the item's alias and the new alias after it changes; a menu
    delete is refused while it has link items too; links are absent from BG11f's
    listings; `EXPLAIN` of the menu load. Failed on `main`: no kind 7.
    As built:
    - The menu a link is in is given to `ItemService::create_menu_link` and
      never changes. The menu's row is held while the link is written, so a
      delete or a rename of the menu waits for it and is then refused.
    - A link item is not found on any page, screen, API or tool of content, and
      nothing offers one to editors before part 19, which checks circles, depth
      and number under a lock.
    - A `Link` value may name content and media, not a menu link or a comment.
    - Link items are Live only (part 27), pass no publish gate or moderation,
      get no path alias, and take no retention window from their author's
      default. An erased account's links stay, as the `Deleted` account's.
    - They are in no config export and `trovato import` refuses them: neither
      has a place for the menu. Part 20 gives them one.
    - `menu::item_links::load` runs one statement for the links, one for the
      addresses of the items they name, and one more in another language, and
      does not cache what it read. Part 20 caches it as `config_menus` does.
    Waits on: BG15b, BG11b, BG11f, BG11g. Unblocks: BG15t.

19. **Serialized parent changes (BG15t).** **Built.**
    The cycle check exists, unlocked, in `services::menu_edit`, for the menu
    screens and the tools.
    Scope: the menu row lock, the cycle and depth checks and the 10,000 bound
    in `apply_row_effects`, for every writer.
    Migration: none.
    Tests first: `crates/kernel/tests/menu_parent_lock_test.rs`: two
    concurrent parent changes, A under B and B under A, each held by a test
    barrier after its parent read and before the lock is taken, leave exactly
    one applied and one refused, every time, through `ItemService` and through
    config import; the same test run with the lock disabled (a test only
    switch) stores a cycle, so the test bites; depth beyond
    `max_depth` refused; the 10,001st link refused. Fails on `main`, where the
    first case stores a cycle.
    As built:
    - The lock is the first statement of every writer of a link item, before
      any item row (`content::menu_tree`), not inside `apply_row_effects`
      alone, which takes it again before it checks. A lock taken after the
      item row would let a delete, which also updates the deleted link's
      children, and an edit of a child wait on each other.
    - Depth counts the moved link's own subtree: the new parent's depth plus
      the height of the link with the links under it, at most `max_depth`.
    - A stored loop, or a menu already deeper than it allows, never blocks a
      repair: a write that makes neither worse passes. A loop takes in no link
      that was not in it, and a link already too deep goes no deeper.
    - A menu is never deeper than 16 levels (the renderer draws 17),
      whatever its `max_depth`, so every read is bounded; a config import that
      lowers `max_depth` below the menu's links is refused.
    - A parent is written as a hyphenated lower case UUID string, the one form
      the checks' SQL reads; any other is refused.
    - `trovato generate --menu-links` refuses a menu too shallow or too full
      for the links, before it writes any and again under the lock for each
      batch.
    - Deleting a link moves the links under it to its parent (to the top for a
      link stored as its own parent).
    - No form, API, tool or import creates or moves a link item yet, so the refusals are
      proven through `ItemService` and plugin `save-item`; the form, the JSON
      API, MCP and both imports inherit the checks from `apply_row_effects`
      when parts 20 and 21 open them, and must test them then.
    Waits on: BG15s. Unblocks: BG15u.

20. **Menu links move (BG15u).** **Built.**
    Scope: its first commit, on the old code: `performance_test`'s seed gains
    three links and a second language page, and the fixture records today's
    counts. Then the `_incompatible_` move of [Upgrades](#upgrades);
    navigation from link items with the same counts;
    `MenuLinkService` switched to link items behind its signatures, so the
    old menu admin and the item form's menu settings keep working until
    BG15v; `menu_render_count_test.rs`; `menu_link` dropped; the fixture's SQL text
    updated with unchanged counts; `UPGRADING.md`.
    Migration: `_incompatible_`, three files.
    Tests first: `crates/kernel/tests/menu_move_test.rs` on a fresh database:
    seeded menus with three levels, a link to an item by path and one by alias,
    an external link and a hidden link render the same trees and hrefs before
    and after; a seeded cycle is cut and logged; the old menu admin and the
    item form add, move and remove a link after the move; `menu_render_count_test.rs`
    (two menus of 1,000 links and two of 3 give equal statement lists).
    **Split if needed**: the recorded counts and the migration first;
    navigation from link items and the `MenuLinkService` switch second.
    As built:
    - The recorded counts came first in a pull request of their own; the move is one
      more, since no half of it draws every menu.
    - `models::MenuLink` keeps its shape over the items (`models::menu_link_store`),
      so the screens, the item form, stages, config and navigation read what they
      read before. [menus.md](menus.md#links-are-items) has the fields and the three
      keys only the store writes: how a link was written (`_path`), the link of
      another menu it is under (`_under`) and the plugin that owns it (`_plugin`).
    - A link written as an address leads where that address leads, and is drawn as it
      was written for as long as it leads somewhere, so no menu changed at the
      upgrade. Only then does it follow the page it led to last. The database keeps
      `target_item` that page, by a trigger on `url_alias`.
    - A link cut out of a loop is kept and not shown: no link of a loop was ever
      drawn.
    - A menu deeper than it says keeps its links and gets the depth they need. An
      import does the same, and takes more than 10,000 links and a parent in
      another menu, each with a warning.
    - The trigger that refused a loop went with the table. The menu's row lock and
      the checks under it hold for every write of the kernel.
    - A link on a stage other than Live is seen only by who may change the menus.
    - The menu pages draw is still `menu::navigation`, with the same statements and
      its cache; `menu::item_links` stays unused by pages.
    Waits on: BG15t. Unblocks: BG15v.

21. **Menu admin, item form and deletion (BG15v).**
    BG100 made the screens that add, change and delete a menu, moved every menu
    write onto the tool invoker (`tools::menu_ops`) and offers the menus of the
    type's `settings.menus`.
    Scope: those screens and tools and the item form's menu settings on link
    items, at the same paths; deleting an item deletes
    the links that target it, children promoted; config import of old
    `menu_link.*.yml`; code link overrides in `menu.settings.overrides`.
    Migration: none.
    Tests first: `crates/kernel/tests/menu_admin_items_test.rs`: deleting the
    target item removes its link and lifts the link's children one level; an
    override of a code link's title shows; an old `menu_link.*.yml` imports;
    the item form creates, moves and removes a link; the a11y sweep includes
    the menu screens. Fails on `main`.
    **Split if needed**: the menu admin and the item form first; deletion with
    children promoted, old config import and overrides second.
    Waits on: BG15u. Unblocks: mega menu rendering, BG15zb.
    As built:
    - The menu screens and tools save a link through `ItemService`. The permission stays
      `administer menus`, or `administer site menus` on a site's own host: no
      permission on items lets somebody in or keeps somebody out.
    - The link form is built by `FormBuilder` for the fields a site added. The page a
      link leads to is picked by its title, and `max_depth` is on the menu's form.
      [menus.md](menus.md#where-a-link-leads-to-the-people-who-edit-it) has the rules.
    - The menu settings of an item's form stay on `MenuLinkService`: they write
      a link beside the item's own save, on the item's stage.
    - Deleting a page with its links, the children lifted, and the import of old
      `menu_link.*.yml` came with BG15u.
    - Overrides of plugin entries: `settings.overrides` of the menu, by the path of the
      entry ([menus.md](menus.md#entries-of-plugins)). They are read with the links, in one
      statement. Tests: `menu_override_test`, `menu_override_sites_test` and
      `menu_admin_statements_test`. An entry its plugin keeps out of menus is not put in one.
    - The weight of a link is edited on its form, and not in the list.
    - Links are translated on the one screen of every kind, and every menu is drawn in the
      language of the page ([menus.md](menus.md#languages)). Tests: `menu_translation_test`.

### Aliases and redirects

22. **Redirect storage owned by the kernel (BG15w).**
    Scope: the kernel migration creating or extending `redirect`
    (`match_kind`, `weight`, `target_item_id` with its index, `origin`); the
    guard on `trovato_redirects`' constraint; sources normalized without a
    trailing slash, collisions kept newest and logged; the lookup limited to
    exact rows with unchanged cost; a redirect to an item answering its
    current alias, or 404 when the visitor may not view it; the manifest
    description corrected.
    Migration: additive.
    Tests first: `crates/kernel/tests/redirect_storage_test.rs`: on a database
    where the plugin never ran, the kernel's table exists and redirects
    resolve, and enabling the plugin afterwards succeeds; a redirect to an item
    follows the item's alias change and answers 404 once the item is
    unpublished; a row with `match_kind` 2 is never served by the exact
    lookup; two rows differing by a trailing slash normalize to one; the
    redirect statement count of a missed and a hit lookup is unchanged. Fails
    on `main`.
    Waits on: nothing. Unblocks: BG15y, pattern redirects and the URL tester,
    the trailing slash setting.

23. **Aliases owned by item revisions (BG15x).**
    Scope: `item_revision.alias`, `url_alias.item_id` and `revision_id`;
    Live and stage saves as specified; the stage shadow in the lookup
    statement; publish and discard of alias rows; alias claims in
    `item_unique`.
    Migration: `_incompatible_` (the previous binary would edit Live rows from
    a stage).
    Tests first: `crates/kernel/tests/stage_alias_test.rs`: an alias changed
    on a Live item inside a stage leaves Live answering at the old alias and
    the stage at the new one (on `main` Live moves at once); the old alias does
    not answer in the stage; publish makes the new alias current; discard
    leaves Live as it was; a second item cannot take the stage's new alias on
    Live meanwhile; reverting to a revision saved after this part restores its
    alias, and to one saved before keeps the current alias; a change to a
    translation's alias inside a stage is refused and Live's translation
    alias is unchanged. Fails on `main`.
    **Split if needed**: the columns and Live saves with alias claims first;
    stage saves, the shadow, publish and discard second.
    Waits on: BG11e. Unblocks: BG15y, BG15z, per language aliases on the
    stage overlay.
    **Built.** Migrations:
    `20270102015808_incompatible_item_revision_alias.sql` and the index
    `20270102020946_url_alias_item_index.sql` (concurrent). Tests:
    `crates/kernel/tests/stage_alias_test.rs` and, for the upgrade,
    `url_alias_revision_migration_test.rs`. As built:
    - The address is written by `content::item_alias::write` in the save's
      transaction, beside `apply_row_effects` and before the revision insert,
      since the revision records it and revisions are immutable. A save that
      keeps the address records it through `item_alias_value()` inside the
      insert, so it adds no statement. The forms, the JSON API and the item
      tools pass `url_alias` to the save instead of writing it afterwards.
    - The claims are kept by triggers on `url_alias` (and on an item's
      insert, for an alias written before its item), so every writer claims:
      the forms, import, config import, the alias screens, `generate`, the
      plugins' seed migrations and the stage code's moves alike. The claim
      of an address goes when no row of its item holds it;
      `release_unheld_with` leaves claims of item type `*` alone.
    - The stage shadow is a deletion record of the item's Live row in the
      stage (`stage_deletion`, `url_alias`), not a `NOT EXISTS` over the
      stage's rows: one record says both "changed" (beside the stage's row)
      and "removed" (alone), and the publish, discard, review and undo of
      deletion records carry it out, drop it, list it and reverse it as they
      do any other. The stage lookup is one statement over the stage's rows
      and Live's, without the Live rows the stage removes; Live's lookup is
      unchanged. An item's extra addresses are not recorded for removal, so
      they keep answering in the stage and after the publish, except the one
      the stage makes the item's address, which is hidden in the stage so the
      publish makes way for the stage's row (and answers there again when the
      stage moves off it). The stage's row and the record are the pending
      revision's: a discard takes them with the revision and refuses either
      alone, and a publish that skips the revision or the stage's address
      keeps the Live row.
    - A new item's automatic address is chosen in its own transaction, the
      next free suffix taken in a savepoint. A Live update that keeps the
      address follows the pattern in its own transaction too, so its
      revision records the address it ends at; a revert to a revision that
      recorded none keeps the current address, the pattern not applied. A
      draft ahead of the published revision writes its address in the
      draft's transaction, after the draft's checks.
    - The alias screens, in a stage, refuse a change or a delete of an
      item's address: a translation's is changed on Live, the item's own on
      its form. A session stage that cannot be told, or an item that cannot
      be read, refuses rather than writing Live.
    - Where the upgrade left a stage row of one item at an address Live
      gives another, the Live holder moving off it hands the claim to the
      stage's row. The versions `keep_item_words` writes (a config import's,
      the words repair's) record the address too.

24. **Automatic redirects and pathauto on revisions (BG15y).**
    Scope: a redirect of `origin` 1 when a Live alias changes and at publish;
    a redirect whose source becomes a live alias deleted; pathauto writing the
    revision's alias.
    Migration: none.
    Tests first: `crates/kernel/tests/alias_redirect_test.rs`: a Live alias
    change leaves the old address a 301 to the item's new one; a publish does
    the same; a new item taking an old alias removes the redirect; pathauto in
    a stage writes the stage revision only. Fails on `main` (no automatic
    redirects).
    Waits on: BG15w, BG15x. Unblocks: nothing in this plan.

### Stages

25. **Stages for media (BG15z).**
    Scope: stage revisions for kind 5 on BG11u's mechanism; a replaced file in
    a stage revision owned by the same media item; references and claims
    applied at publish; the Live only refusal removed for media.
    Migration: none.
    Tests first: `crates/kernel/tests/stage_media_test.rs`: an image's alt text
    and its file changed in a stage show in the stage only, the new file is
    served to stage readers and not to Live readers until publish, and the old
    file keeps being served to Live readers. Fails before this part, which
    refuses the stage save.
    Waits on: BG11u, BG15g, BG15x. Unblocks: nothing in this plan.

26. **Stages for tiles (BG15za).**
    Scope: stage revisions for kind 6; the tile cache keyed by stage with the
    overlay; the stage preview rendering the stage's tiles (fixing the Live
    only render on `main`).
    Migration: none.
    Tests first: `crates/kernel/tests/stage_tiles_test.rs`: a tile edited in a
    stage renders its stage text in the stage's preview only; a new tile
    placed on Live config but created in a stage shows only in that stage until
    publish. Fails on `main`, which renders Live tiles in every stage.
    Waits on: BG11u, BG15r. Unblocks: nothing in this plan.

27. **Stages for menu links (BG15zb).**
    Scope: stage revisions for kind 7; the overlay in the menu load
    statement; the cycle and depth checks of the stage's view on a stage
    save, of Live on a Live save, and of the result at publish, each under the
    menu lock, the publish refusal naming the links.
    Migration: none.
    Tests first: `crates/kernel/tests/stage_menu_links_test.rs`: a link renamed
    and a new one added in a stage are invisible on Live and visible in the
    stage until publish, then both on Live; a stage move then a Live move that
    together would make a cycle both save, and the publish is refused naming
    the two links and writes nothing; a Live save with ten open stages runs
    the same statements as with none; a stage with 1,000 revised links checks
    within the menu index (`EXPLAIN`). Fails on `main`,
    where a stage's menu edit changes Live rows.
    **Split if needed**: the overlay in the menu load first; the stage and
    publish checks second.
    Waits on: BG11u, BG15v, BG15x. Unblocks: per language aliases on the stage
    overlay (with BG15x).

### Summary table

| Part | Scope | Estimate | Migration | Waits on | Unblocks |
|---|---|---|---|---|---|
| 1 BG15b | item reference index | 1.5 h | additive | BG11e | 2, 18 |
| 2a BG15ca | media kind, types, file ownership | 1.75 h | additive | 1, BG11f | 2b, 3, 4 |
| 2b BG15cb | rule grammar, published image rule, `--media N` | 1 h | additive (plugin) | 2a, BG11c | none |
| 3 BG15d | media sources for plugins | 1.5 h | none | 2 | plugin sources |
| 4 BG15e | media access and permissions | 1.5 h | none | 2, BG11g | 5 |
| 5 BG15f | files move: migration | 1.75 h | `_incompatible_` | 4 | 6 |
| 6a BG15ga | files move: serving through the media item | 1.75 h | additive | 5 | 6b |
| 6b BG15gb | files move: fast path, old form and columns removed | 1.75 h | `_incompatible_` | 6a | 7, 10, 25 |
| 7 BG15h | media library list | 1.75 h | indexes | 6 | 8, 9, 11 |
| 8 BG15i | library filters, browse API | 1.5 h | one index | 7 | 12 |
| 9 BG15j | media add, edit, delete, bulk | 1.75 h | none | 7, BG11h | crop centre |
| 10 BG15k | Media field and formatter | 1.5 h | none | 6 | 11 |
| 11 BG15l | picker without JavaScript | 1.5 h | none | 7, 10 | 12 |
| 12 BG15m | media picker dialog | 1.75 h | none | 8, 11 | page builder images, rich text images, oEmbed, crop centre |
| 13 BG15n | tile kind and types | 1.75 h | additive | BG11b, BG11f, BG11g | 14 |
| 14 BG15o | placement and typed conditions | 1.5 h | additive | 13 | 15 |
| 15 BG15p | tiles move | 1.75 h | `_incompatible_` | 14 | 16, 17 |
| 16 BG15q | tile library, placement screen, config | 1.75 h | one index | 15 | none |
| 17 BG15r | three paths, globs, tile cache | 1.5 h | none | 15 | 26 |
| 18 BG15s | menus as config, link kind | 1.5 h | additive | 1, BG11b, BG11f, BG11g | 19 |
| 19 BG15t | serialized parent changes | 1.5 h | none | 18 | 20 |
| 20 BG15u | menu links move | 1.75 h | `_incompatible_` | 19 | 21 |
| 21 BG15v | menu admin, item form, deletion | 1.75 h | none | 20 | 27, mega menu |
| 22 BG15w | redirect storage | 1.5 h | additive | nothing | 24, pattern redirects, trailing slash |
| 23 BG15x | aliases owned by revisions | 1.75 h | `_incompatible_` | BG11e | 24, 25, 27, per language aliases |
| 24 BG15y | automatic redirects, pathauto | 1.5 h | none | 22, 23 | none |
| 25 BG15z | stages for media | 1.5 h | none | BG11u, 6, 23 | none |
| 26 BG15za | stages for tiles | 1.5 h | none | BG11u, 17 | none |
| 27 BG15zb | stages for menu links | 1.75 h | none | BG11u, 21, 23 | per language aliases |

Twenty-seven parts, about 44 hours of agent work. No part is estimated at
the two hour limit: a part at 1.75 h names, under **Split if needed**, the
point where it becomes two pull requests if its first hour shows it will not
fit.

**Parallel.** Part 22 has no dependency and can start at once. Once BG11e
lands, parts 1 and 23 can start; once BG11b, BG11f and BG11g land, part 13
can start. After part 1, the media chain (2 to 12), the tile chain (13 to 17)
and the menu chain (18 to 21) run beside each other. Inside the media chain,
3 runs beside 4 to 12; 8, 9 and 10 run beside each other after 7 (10 needs
only 6); inside the tile chain, 16 and 17 run beside each other. The three
stage parts run beside each other once BG11u and their own chain have landed.

## Later work this plan unblocks

| Later work | Waits on |
|---|---|
| Page builder image fields (a `Media` field in page builder components) | BG15m |
| Rich text image insert (the editor's image button opens the picker and stores a media reference in the text) | BG15m, with the embedded reference written into `item_reference` by the same row effects |
| Image crop centre on derivatives (a focal point field on the `image` type, used by image styles) | BG15c, BG15j, BG15m |
| oEmbed remote media (fetching the provider's embed and thumbnail for `remote_video`) | BG15c, BG15d, BG15m |
| Per language aliases on the stage overlay | part T7 of [translations-as-items.md](translations-as-items.md): BG15x and T6 there, for every kind at once |
| Pattern redirects and the URL tester | BG15w |
| The trailing slash setting | BG15w |
| Mega menu rendering | BG15v |

## Where each requirement is answered

| Requirement | Section |
|---|---|
| Media item kind and media types | [Media](#media), parts 2, 4 |
| Binary stays in `FileStorage` | [Shape](#shape) of Media |
| Alt text required through generic validation | [Shape](#shape) of Media, part 2 |
| Reuse and usage tracking replacing `file_reference` | [The item reference index](#the-item-reference-index), parts 1, 5, 6 |
| Deletion refused while used unless forced | [Shape](#shape) of Media, part 9 |
| Image styles and private file access unchanged | [Access on every read path](#access-on-every-read-path), part 6 |
| Library at `/admin/content/media` and `/media`, six permissions | [The media library](#the-media-library), [Permissions](#permissions), parts 4, 7, 8, 9 |
| Plugins register media sources | [Shape](#shape) of Media, part 3 |
| The Media field and the picker, and the part that delivers it | [The Media field and the media picker](#the-media-field-and-the-media-picker), parts 10, 11, 12 (BG15m) |
| Tiles as items, placement as config, typed conditions, three paths, compiled globs | [Tiles](#tiles), parts 13 to 17 |
| Menu config, link items, code links, link types, rendering cost, item targets, deletion, serialized parents | [Menu links](#menu-links), parts 18 to 21 |
| Aliases and redirects, staged aliases, pattern and trailing slash readiness | [Aliases and redirects](#aliases-and-redirects), parts 22 to 24 |
| Staged media, tiles, menu links and aliases | [Stages](#stages), parts 23, 25 to 27 |
| Plugin API additions only | [Plugin API compatibility](#plugin-api-compatibility) |
| Scale and query budgets | [Performance at scale](#performance-at-scale) |
| Access on every read path | [Access on every read path](#access-on-every-read-path) |
