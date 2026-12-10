# Media, tiles and menu links as items

Status: design and part plan (BG15a). No code yet; each part in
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
   particular the file based `/admin/media` page, the two file pickers and
   `file_reference` are replaced, not extended.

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
  (`crates/kernel/src/file/service.rs`). There is still no caption, credit or
  licence, and a file is not a reusable managed object with fields.
- `file_reference(file_id, item_id, tenant_id)`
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
  rows, also by `OFFSET`.
- **Changed**: there is a picker, two in fact, both over files:
  `static/js/media-picker.js` (front end) and
  `static/js/admin-media-picker.js` (admin pages, a native `<dialog>` with
  labelled controls), behind the File field widget's "Browse media" button.
  Neither offers media types, allowed types per field, cardinality or a no
  JavaScript path.
- `/admin/content/media` does not exist (true).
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
  `gather_query`, `language_switcher`, `user_login`, `search_form`, `chat`.
  No plugin defines a tile type.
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
  `render_region(region, LIVE_STAGE_ID, ...)` (`routes/helpers.rs`), so a
  tile saved in a stage is never shown in that stage's preview.
- Cost: `Tile::list_by_region` runs once per region, four statements on every
  page, warm or cold (`select:tile:cc3dd263`, `count = 4`, in
  `crates/kernel/tests/fixtures/performance_counts.toml`); tiles are not
  cached.
- The brief says tiles are "placed into slots". In Trovato a slot is a
  provider slot ([slots.md](slots.md)); tiles are placed into a theme's
  **regions** (header, navigation, sidebar, footer). This document says
  region.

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
  aliases in the same blog. It deletes the link's children's parent too, which
  `ON DELETE SET NULL` lifts to the top of the menu.
- Concurrent parent changes can store a cycle (true). The menu admin checks
  with `would_cycle` (`crates/kernel/src/routes/admin_menu.rs`), one
  `find_by_id` read per ancestor outside any lock; the item form checks
  against a `descendants_of` list loaded before the write. Two saves that each
  pass their check can together make a link its own ancestor; the renderer
  only bounds its depth (`navigation.rs`).
- Rendering: `config_menus` loads every link of a stage in one statement and
  their alias sources in a second (a third for a non default language), caches
  the result per blog, stage and language, and decides per viewer in memory:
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
- Inside a stage (true): `UrlAliasService::set_for_item` and
  `pathauto` write on `item.stage_id`, which for a Live item edited in a
  stage is Live, so the stage edit changes the Live alias at once. Menu links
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
  (below), `RecordReference` fields, `Link` fields whose value targets an item
  (`item:{id}`, below), and `File` fields and `/files/` paths embedded in text,
  mapped to the media item that owns the file (`item.file_id`, below). Every
  writer of BG11a's list (`ItemService`, `trovato import`, config import, stage
  publish, `trovato generate`) therefore moves it.
- A stage revision's references carry its `stage_id`, as BG11a's unique claims
  do, so a reference added in a stage counts as usage before publish and a
  Live edit never drops it; publish moves them to Live, discard deletes them.
- `source_live_published` is updated by the same function when a source's
  status or stage changes; it is the index's own copy for one hot query
  (file serving, below), rebuildable like the rest.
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
  its `file_managed` row through its source field and through a new column,
  `item.file_id UUID REFERENCES file_managed(id)`, NULL for every other item,
  with `UNIQUE (file_id) WHERE kind = 5`: a file belongs to at most one media
  item, and the file to media lookup (file serving, File fields, embedded
  paths) is one index probe. `file_managed` keeps the storage facts and loses
  `alt_text`, which moves into the image type's `alt` field.
- **Alt text is required for images** through BG11a's generic validation, not
  a media specific check: the `image` type carries the rule
  `{"required_when": {"field": "alt", "when": {"field": "decorative", "equals": false}}}`
  and `max_length: 1024` on `alt`. A decorative image (WCAG H67) says so with
  the Boolean instead of an empty string, which keeps today's NULL versus
  empty distinction as data a form can show. Every write path (forms, the
  picker's upload, the JSON API, MCP, plugin `save-item`, import) gets the
  same `required_when` error. An item saved before the rule (a migrated file
  whose `alt_text` was NULL) stays editable under BG11a's "a field a write
  leaves as it was is not judged again"; the library filters for it.
- **Reuse.** A media item is referenced by id from `Media` fields of any
  number of items (below). Its fields (caption, credit) are the defaults a
  formatter shows; a later override per use is not part of this plan.
- **Usage** is `item_reference` rows whose `target_id` is the media item.
  "Used in" on the media page lists the sources by keyset; the count shown is
  the aggregate `media_uses` (BG11a's `item_aggregate`, scope `all`, moved by
  the same row effects), shown to holders of `access media overview`.
- **Deletion refused while used.** Deleting a media item is refused while any
  published Live item references it
  (`EXISTS` on `item_reference_published`), with the message listing up to
  ten users and a link to the "used in" list. A holder of `delete any media`
  and `administer media` may force it; the referencing fields then hold a
  dangling id, which formatters skip and the field widget shows as "removed
  media". References from drafts and stage revisions do not block a delete;
  the confirmation names them. Deleting the media item deletes its file and
  derivatives when no other media item holds it (none can, by the unique
  index).
- **Image styles and private file access unchanged.** Derivatives stay keyed
  by the file's URI and are served by the same route with the same access
  check (below), so an image style, a derivative URL and a cached derivative
  are untouched by the move.
- **Uploads.** Every upload that becomes permanent belongs to a media item.
  An upload through the picker creates the media item in the same request; a
  file attached through a legacy `File` field becomes permanent on that item's
  save, and the same row effects create its media item of the type whose
  source accepts its MIME type, if it has none. Temporary uploads (abandoned
  forms) stay plain `file_managed` rows and are swept as today.
- `GET /item/{id}` for a media item answers 404 to anyone without
  `access media overview` and 303 to its edit form for those with it: media
  have no public page of their own (the default of every surveyed system that
  has media objects but WordPress, whose attachment pages are a known source of
  thin duplicate pages).

### Permissions

The six editor permissions of the surveyed media library, in Trovato's
own/any wording, plus viewing and type administration:

| Permission | Grants |
|---|---|
| `access media overview` | the library at `/admin/content/media` and `/media`, the picker's list, unpublished media of others in the library |
| `create media` | create media of any type (and through the picker's upload) |
| `edit own media`, `edit any media` | edit media |
| `delete own media`, `delete any media` | delete media, subject to the usage refusal |
| `view media` | see a published media item through an item that uses it (the default for every role that has `access content`) |
| `administer media` | force a delete of used media, see every media item, bulk actions on others' media |
| `administer media types` | add and edit media types and their fields |

They are declared by `trovato_media` (`tap_perm`), replacing its four per
type permissions (`view media content` and so on); the move maps each old
grant to the new name in `role_permissions`, so no role loses an ability.
They are decided by the media Kind rule (below), so the role grants that open
content (`view any content`, `edit any content`) never reach a media item, as
BG11a's Kind step requires.

### The media library

- `GET /admin/content/media` in the admin shell, and `GET /media` in the site
  theme for editors who work on the front end; one handler, one list, the same
  permission (`access media overview`; 403 otherwise). This fixes the `/media`
  menu entry of BL-115 with a real route; the plugin's `/media` alias and its
  `media_browser` gather are removed by the move. `GET /admin/media` answers
  301 to `/admin/content/media`.
- **Grid and table**: `?display=grid|table`, remembered per user in
  `admin_preference`. The grid shows thumbnails (the `thumbnail` image style
  for images, an icon per source otherwise); the table shows name, type,
  author, status, uses, updated.
- **Filters**: type, status (published, unpublished), author (me, or a user
  by autocomplete), language, "missing alt text" (images whose `alt` is empty
  and `decorative` false), and words (full text over name, alt, caption and
  file name, through the media item's own search vector).
- **Sort**: newest, oldest, name (A to Z, Z to A), recently changed.
- **Pager**: keyset only. The cursor is the sort key and the id;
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
  file id, an image's `url` stays the file URL) and lists media items; it adds
  `media_id`, `type`, `alt`, `decorative`, `thumbnail_url` and a `next` cursor,
  takes `after`, and answers 400 for `page` above 1. It feeds the picker.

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
  type, in the item's blog, that the writer may view; cardinality and
  `required` as for every field. References written through `apply_row_effects`
  into `item_reference`.
- The formatter renders the media item through its type's display (an image
  with its `alt`, empty for decorative, through the chosen image style; a
  document link with its size; a video or audio element with its transcript
  link; a remote video's link until the oEmbed part), and skips an id that no
  longer resolves or that the viewer may not see.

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
  cardinality allows) of the media already chosen plus the 50 newest media of
  the allowed types the viewer may use, a words input with a "Find media"
  submit button that rebuilds the form with the select filtered (form state
  keeps every other value, as a rebuild does in `FormService`), and a file
  input that creates a media item of the allowed type for its MIME type on
  submit, with an alt text input beside it when an image type is allowed.
  The picker's JavaScript enhances this markup; it does not replace a
  separate form.
- One picker. It replaces `media-picker.js` and `admin-media-picker.js`, and
  the legacy `File` field widget uses it in file mode (it stores the chosen
  media item's file id), so there is one way to choose a file anywhere.
- Accessibility is tested: the axe sweep of the admin pages covers the field,
  and a Playwright spec drives the dialog with the keyboard only.
- **The part that delivers it** is BG15i ([Part plan](#part-plan)), on top of
  the field and its no JavaScript widget in BG15h. Page builder image fields,
  rich text image insert, image crop centre and oEmbed remote media wait on
  BG15i.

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
  vector is empty), and has no page (`/item/{id}` answers 404, or 303 to its
  edit form for `administer tiles`).
- A tile type is an item type of kind `tile` whose `settings.tile.renderer`
  names the kernel renderer, and whose fields are what today's `config` JSON
  holds:

  | Tile type | Renderer | Fields |
  |---|---|---|
  | `basic` (today `custom_html`) | `text` | `body` (TextLong with its text format) |
  | `menu` | `menu` | `menu` (List of the blog's menus), `depth` (Integer) |
  | `gather_query` | `gather` | `gather` (Text, a gather id), `items` (Integer, 1 to 50), `route_args` (Boolean) |
  | `language_switcher` | `language_switcher` | none |
  | `user_login` | `user_login` | none |
  | `search_form` | `search_form` | none |
  | `chat` | `chat` | none |

  A site adds fields to any tile type and adds tile types on the `text`
  renderer (a "promo" tile with an image `Media` field, a link and a body),
  whose template is `elements/tile--{type}.html` with the default
  `elements/tile.html`. Renderers stay kernel code; a plugin tile renderer is
  not part of this plan (none exists today).
- **Placement is config**, a narrow table exported as
  `tile_placement.<machine_name>.yml`:

  ```sql
  -- shape only
  CREATE TABLE tile_placement (
      id           UUID PRIMARY KEY,
      tenant_id    UUID NOT NULL,
      machine_name VARCHAR(64) NOT NULL,
      tile_id      UUID NOT NULL REFERENCES item(id) ON DELETE CASCADE,
      theme        VARCHAR(64) NOT NULL,   -- '' for every theme
      region       VARCHAR(64) NOT NULL,
      weight       INTEGER NOT NULL DEFAULT 0,
      status       SMALLINT NOT NULL DEFAULT 1,
      conditions   JSONB NOT NULL DEFAULT '{}',  -- a TileConditions, validated on save
      UNIQUE (tenant_id, machine_name)
  );
  CREATE INDEX tile_placement_region ON tile_placement (tenant_id, theme, region, weight);
  ```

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
- **A path condition matches three forms of the page's address**: the alias
  the visitor asked for, the system path (`/item/{id}`, `/gather/{id}`), and
  the asked path without its language prefix (`/it/chi-siamo` is also
  `/chi-siamo`). The page passes all three, which the alias middleware already
  knows (`RequestedPath` and the rewritten URI); a pattern matches when it
  matches any of them.
- **Full globs, compiled once per region.** Grammar: `*` any characters but
  `/`, `**` any characters including `/`, `?` one character but `/`,
  `{a,b}` alternatives, `[abc]` and `[a-z]` classes, `\` escapes, matched
  against the whole path, case insensitively, after percent decoding. Each
  pattern compiles to an anchored regular expression; every placement's
  patterns of one region are compiled into one `regex::RegexSet` (the kernel
  already depends on `regex`), so judging a page is one pass per region over
  three short strings whatever the number of placements. The compiled sets
  live in the tile cache below and are rebuilt when a placement or a tile
  changes.

### Rendering and its cost

- The tile cache holds, per blog, theme, stage and language, every enabled
  placement with its compiled region sets and the rendered parts of its tile
  item that do not depend on the viewer (the `text` renderer's filtered body).
  It is filled by two statements (the placements of the theme, the tile items
  they name with the stage overlay) and invalidated by a new
  `CacheKind::Tiles` generation bump on every placement write and every tile
  item write (and for other servers by the generation watcher, as menus are).
- Per request, in memory: judge each region's set against the three paths,
  then the audience, roles, item type and language conditions, then the tile
  item's access for the viewer (the tile Kind rule, below), then render.
- Statement count: today four tile statements on every page, warm and cold;
  after the tiles parts, **0 warm and 2 cold**, independent of the number of
  placements. `performance_test`'s front, item, category, feed and search
  pages record the change, and a new test places 200 tiles in one region and
  asserts the same counts as with 2.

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

- **A menu is config**: a new narrow `menu` table, `(tenant_id, name)` key,
  `label`, `description`, `max_depth` (default 9), `link_types` (the link types
  its links may be), exported as `menu.<name>.yml`. The move creates one row
  per distinct `menu_name` today, and the item form offers the menus that
  name its type in `settings.menus` instead of the hard coded `ITEM_MENUS`.
- **An editor made link is an item** of a type of kind `menu_link` (kind 7).
  The default link type `menu_link` has: title (the link text), `link` (a
  `Link` field: an item target, an internal path or an external URL),
  `parent` (a `RecordReference` to a link of the same menu, cardinality 1),
  `weight` (Integer), `expanded` (Boolean), `description` (Text, the title
  attribute). Status is "enabled". Links are translatable (the title and
  description per language through item translation) and revisioned.
- One new column, `item.menu_name VARCHAR(64)`, NULL for every other kind,
  with a foreign key `(tenant_id, menu_name)` to `menu`: every menu query
  starts from it. (BG11a's `host_id` is for an item that belongs to another
  item; a menu is config, so it gets its own column, as a tag gets
  `category_id`.)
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

- Every write that sets or changes a link's `parent`, creates a link or
  deletes one takes `SELECT ... FROM menu WHERE tenant_id = $1 AND name = $2
  FOR UPDATE` in the item write transaction before it reads the tree, and only
  then checks: the parent is a link of the same menu; the new parent is not
  the link itself or one of its descendants (one recursive read of the new
  parent's ancestors, at most `max_depth` rows); the resulting depth is at
  most `max_depth`. A move between two menus locks both rows in name order.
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

- `config_menus` keeps its cache and its key (blog, stage, language). A cold
  load runs one statement for the menu link items of the stage view (with the
  stage overlay in the same statement, below), one for the aliases of the
  targets and paths, and, for a non default language, one for the translated
  titles: **the same 2 statements (3 in another language) as today**. Warm
  pages run **0** menu statements, as today. Per viewer filtering stays in
  memory.
- The count test: `performance_test`'s front and item pages, anonymous and
  signed in, cold and warm, keep the menu statement counts they have today
  (their recorded SQL text changes, which the fixture's hash and text record);
  and a new test builds two menus of 1,000 links each and asserts the page
  runs exactly the statements of the same page with two menus of 3 links.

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

Per pre-approved decision 3, the alias part comes late in this plan (BG15p,
after the menu and tile moves) and the redirect storage part is small and
early (BG15o); pattern redirects, the URL tester and the trailing slash
setting come after this plan, on the storage BG15o leaves.

### Aliases

- The item's alias in its default language is a value of its revision: a new
  column `item_revision.alias VARCHAR(255)`, NULL for an item without one.
  Pathauto writes it there when it generates one.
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
  written on Live as today; moving those onto the stage overlay is the later
  "per language aliases on the stage overlay" part, which needs this part.

### Redirects

- The kernel takes ownership of the `redirect` table it already reads: a
  kernel migration `CREATE TABLE IF NOT EXISTS redirect` in the full shape
  below, and `ADD COLUMN IF NOT EXISTS` for a table the plugin created.
  `trovato_redirects` keeps its permissions, admin gather and role; its
  `001_create_redirect.sql` becomes a no-op on a site that has the kernel's
  table.
- Shape, so that later parts need no schema change:

  | Column | Meaning |
  |---|---|
  | `source`, `language`, `tenant_id` | as today; unique `(tenant_id, source, language)` |
  | `match_kind SMALLINT NOT NULL DEFAULT 0` | 0 exact (today's), 1 prefix, 2 pattern; 1 and 2 are written by the later pattern part only |
  | `weight INTEGER NOT NULL DEFAULT 0` | order among prefix and pattern redirects |
  | `destination` | a path or URL, as today; empty when `target_item_id` is set |
  | `target_item_id UUID REFERENCES item(id) ON DELETE CASCADE` | the redirect follows the item's current alias |
  | `status_code`, `created` | as today |
  | `origin SMALLINT NOT NULL DEFAULT 0` | 0 made by a person or import, 1 made by an alias change |

- The request lookup stays the exact probe of the unique index, restricted to
  `match_kind = 0`, cached as today; a later pattern part loads the rows of
  kinds 1 and 2 per blog into a compiled set consulted only on an exact miss,
  with no new column.
- **Automatic redirects**: when an item's Live alias changes (a Live save or a
  publish), the old alias gets a redirect of `origin` 1 with `target_item_id`
  set, unless the old alias is now another item's; a redirect whose source
  becomes a live alias is deleted in the same transaction, so a redirect never
  shadows a page.
- **Trailing slash**: redirect sources are stored without a trailing slash
  (the root aside), so a later site setting (`trailing_slash`: strip, which is
  today's hard coded 301; keep; add) read by `path_alias_fallback` needs no
  schema change and no rewrite of stored rows.

## Stages

BG11a makes non content kinds Live only until its part 20 (BG11u) makes tags,
comments and profiles stageable through stage revisions. This plan's last part
(BG15q) does the same for media, tiles and menu links, on BG11u's mechanism:

- A save of a media, tile or menu link item in a stage is a stage revision
  (`stage_item_revision`), and a new one is an item on that stage, as for
  content. Its `item_reference` rows carry the stage, as do its alias claims.
- **A menu link changed inside a stage is a stage revision only the stage
  sees**: the stage's menu view is Live's links with the stage's revisions
  overlaid, loaded by the same cached statement with the overlay join, and
  publish makes them current. A stage save takes the menu lock and checks the
  stage's view for cycles and depth. A Live save to a menu takes the same lock
  and also checks every open stage's view of that menu (their revisions of
  that menu's links, read under the lock), so Live plus any stage is acyclic
  at every commit and a publish can never store a cycle; the publish takes the
  lock again and refuses, naming the links, if that invariant were ever broken.
- Tiles render the stage's view in its preview (fixing the Live only render on
  `main`): the tile cache is keyed by stage, and a tile edited in a stage shows
  its stage revision there.
- A media item edited in a stage (its alt text, caption) shows its stage
  revision to stage readers; the stored file is not staged (a new file is a new
  media item or a new value of the source field in the revision, and the old
  file stays until no revision references it).
- Aliases follow [Aliases](#aliases) above.

## Access on every read path

BG11a's Kind step decides every non content kind by its kind's rule alone.
The three rules:

| Kind | View | Create | Update, delete |
|---|---|---|---|
| media | `access media overview`; or own media for its signed in author; or `view media` and the media is published and **used by an item the viewer may view** (the any referencing rule of today's files, lifted to media) | `create media` | `edit own media` / `edit any media`, `delete own media` / `delete any media`, deletion subject to the usage refusal; `administer media` |
| tile | published, `access content`, and the placement's conditions (judged at render); unpublished and stage tiles to `administer tiles` | `administer tiles` | `administer tiles` |
| menu link | enabled, and the viewer may follow its target (today's `viewer_may_follow`); disabled links to `administer menus` | `administer menus` (the item form's menu settings keep their gate) | `administer menus` |

The Lean model (`verification/Trovato/Access.lean`) gains the three rules with
a theorem that a media item is never visible to a viewer without
`access media overview` unless an item using it is visible to that viewer or
the viewer is its author, and the differential test covers them.

Per read path:

- **File and derivative serving** (`/files/{path}`, image style derivatives):
  the file's media item by `item.file_id`, then the media view rule. The "used
  by a viewable item" step reads the published fast path first
  (`item_reference_published`, then BG11a's access predicate on that source),
  then at most 1,000 further references (drafts the viewer may edit), and
  answers 404 beyond that bound (fail closed). A file with no media item (a
  temporary upload) keeps today's rule: its uploader and administrators.
  Pages that used an image before the move keep showing it to the same
  viewers, which the move's test asserts.
- **Gathers, search, feeds, sitemaps, `/api/v1/items`, MCP**: kinds 5, 6 and 7
  are outside BG11a's listable predicate, so they never appear in a content
  listing. A gather over media needs an explicit `kinds: ["media"]` and checks
  each row by the Kind step. Public search never returns media, tiles or links;
  the media library's word search reads kind 5's own vector under the library
  permission.
- **The page cache**: tiles and menus are rendered per viewer from the
  in-process caches; a tile or menu link write purges the site tag, as tile and
  menu writes do today; a media write purges the tags of the items that use it
  (from `item_reference`, by the queue when they are more than 1,000).
- **Cross blog**: every new table and column is per blog; a `Media` field may
  only name media of the item's blog; a menu link's target and parent must be
  in its blog; a placement's tile must be in its blog.

## Performance at scale

Targets: 100,000,000 items, of which 10,000,000 media, 100,000 tiles and
100,000 menu links. Each part adds its statements to `performance_test` and
checks the plans below with `EXPLAIN` on a seeded scale fixture
(`trovato generate` gains `--media N`, `--tiles N`, `--menu-links N`), in a test
that fails on a sequential scan of `item`, `item_reference`, `url_alias` or
`redirect`. All item indexes are partial on `kind` and built concurrently in
`-- no-transaction` migrations.

| Hot query | Index | Plan the part must observe |
|---|---|---|
| Media library, newest first, 10,000,000 media | `(tenant_id, created DESC, id) WHERE kind = 5` | Index Scan with keyset `(created, id) < ($c, $i)`, Limit 50 |
| Library by type | `(tenant_id, type, created DESC, id) WHERE kind = 5` | Index Scan with keyset, Limit 50 |
| Library by name | `(tenant_id, lower(title), id) WHERE kind = 5` | Index Scan with keyset, Limit 50 |
| Library by author ("mine") | `(tenant_id, author_id, created DESC, id) WHERE kind = 5` | Index Scan with keyset, Limit 50 |
| Library missing alt | `(tenant_id, created DESC, id) WHERE kind = 5 AND type = 'image' AND <alt empty and not decorative>` (a partial index on the two field expressions) | Index Scan with keyset, Limit 50 |
| Library words | GIN `(search_vector) WHERE kind = 5` | Bitmap Index Scan, then the keyset order on the matches; the part records the plan for a word matching 1% of 10,000,000 |
| File to media | unique `(file_id) WHERE kind = 5` | Index Scan, one row |
| Serve a file: published user | `item_reference_published` | Index Scan, first row, then the source's access predicate |
| Media usage ("used in"), keyset | `item_reference` primary key `(target_id, source_id, ...)` | Index Scan with keyset on `source_id`, Limit 50 |
| Media use count | `item_aggregate` | one row |
| Delete check: used by a published item | `item_reference_published` | Index Only Scan, Limit 1 |
| References of one item (on write) | `item_reference_source` | Index Scan, the item's rows |
| Tiles of a page | none: in memory | 0 warm, 2 cold statements: `tile_placement_region` Index Scan, then item ids by primary key |
| Tile library, 100,000 tiles | `(tenant_id, type, lower(title), id) WHERE kind = 6` | Index Scan with keyset, Limit 50 |
| Menu load (cold) | `(tenant_id, menu_name, id) WHERE kind = 7` | Index Scan over the rendered menus' links (at most 10,000 per menu) |
| Menu admin of one menu | the same | Index Scan |
| Links to a deleted item | `item_reference` primary key on `target_id` | Index Scan |
| Parent cycle check | primary key of `item` | Recursive CTE, at most `max_depth` probes |
| Alias lookup | unique `(tenant_id, alias, language, stage_id)` and `lower(alias)` | as today: Index Scan, cached |
| Stage shadow of a Live alias | `(item_id, language, stage_id)` on `url_alias` | Index Scan inside the same statement |
| Redirect lookup | unique `(tenant_id, source, language)` | as today: Index Scan, cached |

No statement uses `OFFSET`. Counts shown to editors come from `item_aggregate`
or are not shown.

Page statement budgets (from `performance_counts.toml`, recorded by each
part): tiles 4 to 0 warm and 4 to 2 cold; menus unchanged (2 cold, 3 in another
language, 0 warm); aliases unchanged; a page showing a `Media` field adds one
statement for its media items (all of the page's media in one read by id),
cached with the item.

## Plugin API compatibility

The contract changes by addition only ([Versioning.md](Versioning.md)).

- `FieldType::File` keeps its value (a `file_managed` id) and its meaning for
  plugins and the JSON API; `UploadedFile` (`tap_api` multipart uploads) keeps
  its id and URL; `doc-convert.convert-file` keeps taking a `file_managed` id.
  A file a plugin stores through `save-item` in a `File` field gets its media
  item from the row effects like any other.
- `tap_menu` and `MenuDefinition` are unchanged: code links stay in the
  registry. `tap_admin_nav` is unchanged.
- `tap_item_insert`, `_update`, `_delete`, `_presave`, `_view` and `_access`
  fire for kind `content` only (BG11a); a plugin that wants media, tile or
  link items lists `media`, `tile` or `menu_link` in BG11a's
  `item_tap_kinds` manifest key, and the payload then carries `kind`.
  `trovato_media`'s `tap_item_access` for its old `media` type is removed with
  that type (it is an in tree plugin).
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

- **Files to media (BG15e)**: every `media` content item becomes a media item
  of type `image` or `document` by its file's MIME type, id kept; every other
  permanent `file_managed` row gets a new media item (id new, `file_id` set,
  author the uploader, title the file name, `alt` from `alt_text`,
  `decorative` true when `alt_text` was the empty string); `item_reference`
  is filled from `File` fields, embedded `/files/` paths and the old `media`
  type's references; the `trovato_media` permissions are renamed in
  `role_permissions`; the `media_browser` gather and its `/media` alias are
  deleted; `file_reference` and `file_managed.alt_text` are dropped.
- **Tiles (BG15k)**: every `tile` row becomes a tile item (id kept, type from
  `tile_type`, fields from `config`, one revision) and one placement
  (`machine_name` kept, `region`, `weight`, `status`, conditions from
  `visibility` with each trailing `*` rewritten to `**` so every stored rule
  keeps its meaning); `tile` is dropped. A row whose `visibility` does not
  validate stops the migration naming it.
- **Menu links (BG15n)**: one `menu` row per distinct `(tenant_id,
  menu_name)`; every `menu_link` row becomes a link item (id kept, parent kept,
  `path` `/item/{id}` or an alias of one becomes an item target, any other path
  stays a `uri`, `hidden` becomes status 0); `menu_link` is dropped. Existing
  cycles (none should exist, but the schema allowed them) are cut at the link
  with the greatest id, and the migration logs each.
- **Aliases (BG15p)**: `url_alias.item_id` from `source = '/item/{id}'`;
  `item_revision.alias` filled for each item's current revision from its
  default language Live row; claims written; rows of other stages stay as
  stage rows.
- **Redirects (BG15o)**: additive columns with defaults; not incompatible.
- URLs that answered keep answering: `/media` (now the library for editors,
  403 for others, where it was a public grid of `media` items: the one URL whose
  answer changes, noted in `UPGRADING.md`), `/admin/media` (301), tile and
  menu admin paths (301 to their new places), every alias and redirect.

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
admin and plugin guides, `UPGRADING.md` for a migration) and the
`performance_test` counts and recorded SQL when it changes a page's statements.
Run ids follow BG15a.

Order: the reference index first (BG15b), because media usage, file serving
and menu link targets all read it; then three independent chains, media
(BG15c to BG15i), tiles (BG15j to BG15l) and menu links (BG15m, BG15n); the
redirect storage (BG15o) at any time; aliases (BG15p) once redirects exist; and
stages for the three kinds last (BG15q), as BG11a puts its stages last.

BG11a parts named below by run id: BG11b (field constraints and
`check_item`), BG11c (rules across fields, including `required_when`), BG11e
(unique fields, `item_unique` and `apply_row_effects`), BG11f (item kinds and
the listable predicate), BG11g (the Kind access step), BG11h (the aggregate
store), BG11u (stages for non content kinds).

1. **The item reference index (BG15b).**
   Scope: `item_reference` as specified, written by `apply_row_effects` from
   `RecordReference` fields and from `Link` values with `target_item` (the
   `Media` and `File` mappings join in BG15c and BG15e); `source_live_published`
   kept on status and stage changes; stage revisions' rows with their stage;
   `trovato references rebuild`; a backfill of existing `RecordReference`
   values in the migration.
   Migration: additive (one table, its indexes in a `-- no-transaction` file);
   not `_incompatible_`.
   Tests first: `crates/kernel/tests/item_reference_test.rs`: an item with two
   references written through `ItemService`, `trovato import`, config import
   and plugin `save-item` gets two rows each; an update dropping one drops its
   row; deleting either side deletes the rows; a stage revision's reference
   survives a Live edit and moves to Live at publish; unpublishing the source
   clears `source_live_published`; the rebuild yields the same rows as the
   incremental writes. Fails on `main`: no table.
   Waits on: BG11e. Unblocks: BG15c, BG15e, BG15m.

2. **Media kind, sources and types (BG15c).**
   Scope: kind 5 (`item_type.kind = 'media'`); `item.file_id` and its unique
   partial index; `settings.media` with the source and source field; the
   source registry with the five kernel sources, metadata written on create and
   on a source field change; `MediaSourceDefinition`, `tap_media_source` and
   `tap_media_source_metadata` (WIT and SDK additions, KNOWN_TAPS); the five
   default types shipped as `trovato_media` config with the `alt`
   `required_when` rule; `Media` and `File` field values mapped into
   `item_reference`; media items Live only until BG15q.
   Migration: additive; not `_incompatible_`.
   Tests first: `crates/kernel/tests/media_items_test.rs`: creating an image
   media item from an upload fills `width`, `height`, `mime`, `filesize`; an
   image without `alt` and not decorative is refused with the
   `required_when` code through the form, the JSON API, MCP and plugin
   `save-item`; a decorative image without `alt` saves; a second media item on
   the same file is refused; a test plugin's source is offered and its metadata
   arrives from the queue; media items are absent from every listing of BG11f's
   listing test. Fails on `main`: no kind 5.
   Waits on: BG15b, BG11c, BG11f. Unblocks: BG15d, the image crop centre (with
   BG15g).

3. **Media access and permissions (BG15d).**
   Scope: the media Kind rule (view through use, own, library; create, edit,
   delete); the seven `trovato_media` permissions replacing its four; the Lean
   model rule and theorem; the differential test cases.
   Migration: none (the permission rename is in BG15e's move).
   Tests first: cases in `crates/kernel/tests/fixtures/access_cases.json`: a
   published media item used only by a draft is not visible to an anonymous
   viewer and is to the draft's author; a holder of `view any content` without
   `view media` sees no media; `edit own media` edits own and not others'.
   Fails on `main`: no kind 5.
   Waits on: BG15c, BG11g. Unblocks: BG15e.

4. **Files move into media (BG15e).**
   Scope: the `_incompatible_` batched move of [Upgrades](#upgrades); file and
   derivative serving through `item.file_id`, the media view rule and
   `item_reference` (published fast path, bounded scan); `MediaViewer` and
   `MediaScope` rewritten on media items; `FileService::set_alt_text` and the
   file alt form removed (the media edit form replaces them); a legacy `File`
   field save creates the file's media item; `trovato_media` rewritten (no
   content type, the new permissions, menu entries fixed); `/admin/media` 301.
   Migration: `_incompatible_`, three files.
   Tests first: `crates/kernel/tests/media_move_test.rs` on a fresh database:
   seed files (an image with alt text, one decorative, one NULL, a document),
   a `media` content item, items referencing files by `File` field and by an
   embedded `/files/` path; after the move every permanent file has exactly one
   media item, ids of `media` items are kept, `alt` and `decorative` match,
   references exist; every seeded file is served to exactly the viewers it was
   served to before (asserted against a table of expected answers recorded
   from `main` in the test); 100,000 draft references and one published
   reference serve an anonymous request with one index probe of the
   published index; the permission rename gives every role holding an old
   media permission its new one. Fails on `main`: no media kind.
   Waits on: BG15d. Split if the first hour shows it will run over: the
   migration and its test first, the serving switch and the plugin second, in
   one pull request each, both `_incompatible_` (the second drops
   `file_reference`).
   Unblocks: BG15f, BG15h.

5. **The media library list (BG15f).**
   Scope: `GET /admin/content/media` and `GET /media`; grid and table;
   filters (type, status, author, language, missing alt, words); sorts;
   keyset pager; the indexes of [Performance at scale](#performance-at-scale);
   `/api/v1/media/browse` on media items with `after` and the added keys;
   BL-115's `/media` row closed.
   Migration: indexes only, `-- no-transaction`; not `_incompatible_`.
   Tests first: `crates/kernel/tests/media_library_test.rs`: 120 media items
   of three types page by cursor with no row twice or missed, under each sort;
   each filter narrows; an anonymous request to `/media` answers 403 and an
   editor's 200; `?page=3` answers 301 to the first page; `EXPLAIN` of each
   listing statement on 10,000 seeded media uses its index with no sequential
   scan of `item`; the admin a11y sweep includes the page. Fails on `main`
   (`/admin/content/media` is 404).
   Waits on: BG15e. Unblocks: BG15g, BG15i.

6. **Media add, edit, delete and bulk delete (BG15g).**
   Scope: the add type chooser and forms, edit, delete with the usage refusal
   and the forced delete, the "used in" list by keyset, bulk delete with its
   confirmation, `media_uses` in `item_aggregate`; edge cache purge of users on
   a media edit.
   Migration: none.
   Tests first: `crates/kernel/tests/media_admin_test.rs`: deleting a media
   item used by a published item is refused and names it; the same with
   `administer media` and the force box deletes and the using item renders
   without it; a media item used only by a draft deletes after the
   confirmation names the draft; bulk delete of five, two of them used,
   deletes three; "used in" pages by cursor; the use count follows adds and
   removals. Fails on `main`.
   Waits on: BG15f, BG11h. Unblocks: image crop centre (a focal point field and
   its editor on the media form).

7. **The Media field, its formatter and the no JavaScript picker (BG15h).**
   Scope: `FieldType::Media` (SDK addition), its settings and the field UI
   offering it (and no longer offering `File` for new fields); `check_item`
   judging allowed types, blog and viewability; the formatter; the widget's no
   JavaScript markup (select of chosen and newest, "Find media" rebuild,
   upload input with alt) and its server side handling.
   Migration: none.
   Tests first: `crates/kernel/tests/media_field_test.rs`: a type with a
   `Media` field allowing images only refuses a document id through the form,
   JSON API and plugin `save-item`; cardinality 2 refuses three; a form post
   with the upload input and alt text creates the media item and references it;
   "Find media" re-renders the form keeping the other values; the formatter
   prints `alt` and nothing for a decorative image, and skips a deleted
   media id; `item_reference` holds the uses. Fails on `main`: no `Media` type.
   Waits on: BG15e. Unblocks: BG15i.

8. **The media picker dialog (BG15i).** The part later work waits on.
   Scope: one picker script replacing `media-picker.js` and
   `admin-media-picker.js`, enhancing BG15h's markup: the dialog, allowed type
   filter, words search, keyset "more", selection up to the remaining
   cardinality, live region, upload tab with the type's required fields,
   reorder and remove without drag; the `File` widget in file mode on the same
   picker; translated strings through `trovatoText`.
   Migration: none.
   Tests first: a Playwright spec (`tests/e2e/media-picker.spec.ts`) that, with
   the keyboard only, opens the picker on a cardinality 2 field, filters,
   selects two, cannot select a third, uploads an image whose missing alt text
   is reported in the dialog, inserts, reorders and saves; an axe check of the
   open dialog; the same field submitted with JavaScript disabled. Fails on
   `main`: no `Media` field.
   Waits on: BG15f, BG15h. Unblocks: page builder image fields, rich text image
   insert, oEmbed remote media, image crop centre's picker step.

9. **Tile kind, tile types and placement (BG15j).**
   Scope: kind 6; the seven tile types with their renderers and fields;
   `tile_placement` and `TileConditions` validated on save; `ItemService` for
   kind 6; the tile Kind rule; render from placements and tile items as new
   functions beside today's. Nothing migrated yet.
   Migration: additive; not `_incompatible_`.
   Tests first: `crates/kernel/tests/tile_items_test.rs`: one `basic` tile
   placed in two regions renders in both and an edit shows in both; a
   placement naming an unknown role, type, language or an invalid glob is
   refused with the condition named; `paths` with `paths_exclude` both judged
   (on `main` the exclusion is ignored); tile items are absent from BG11f's
   listings. Fails on `main`: no kind 6.
   Waits on: BG11b, BG11f, BG11g. Unblocks: BG15k.

10. **Tiles move (BG15k).**
    Scope: the `_incompatible_` move of [Upgrades](#upgrades); pages render
    from placements; the tile admin becomes the tile library
    (`/admin/content/tiles`) and the placement screen
    (`/admin/structure/tiles`, region by region); config export of
    `tile_placement.*.yml` and tile items; config import of old `tile.*.yml`
    files; `tile` dropped.
    Migration: `_incompatible_`, three files.
    Tests first: `crates/kernel/tests/tile_move_test.rs` on a fresh database:
    every seeded tile (one of each type, with each visibility shape including
    `/dashboard*`) renders on exactly the pages it rendered on before; an old
    `tile.*.yml` imports as an item and a placement; a `visibility` that does
    not validate stops the migration naming it.
    Waits on: BG15j. Unblocks: BG15l.

11. **Path conditions on three paths, compiled globs, the tile cache (BG15l).**
    Scope: pages pass the alias, system path and unprefixed path; full glob
    grammar; one `RegexSet` per region; the tile cache with
    `CacheKind::Tiles`; `performance_counts.toml` updated (tiles 4 to 0 warm,
    4 to 2 cold).
    Migration: none.
    Tests first: `crates/kernel/tests/tile_conditions_test.rs`: a rule
    `/about` matches the item served at `/about` (fails on `main`, which passes
    `/item/{id}`), `/item/{id}` and `/it/about`; `/blog/*` matches `/blog/x`
    and not `/blog/x/y`, `/blog/**` both, `{news,blog}/**`, `[0-9]` classes; a
    language condition; a placement write is seen at the next render on another
    server after the generation poll; `performance_test` counts; 200
    placements in one region cost the statements of 2.
    Waits on: BG15k. Unblocks: nothing in this plan.

12. **Menus as config and the menu link kind (BG15m).**
    Scope: the `menu` table and `menu.*.yml`; kind 7, `item.menu_name`, the
    default link type; `Link` values with `target_item`; `ItemService` for
    kind 7 with the menu row lock, cycle and depth checks and the 10,000 bound;
    the menu link Kind rule; navigation reading link items as new functions.
    Nothing migrated yet.
    Migration: additive; not `_incompatible_`.
    Tests first: `crates/kernel/tests/menu_link_items_test.rs`: two concurrent
    parent changes, A under B and B under A, held by a test barrier after
    their first reads, leave exactly one applied and one refused, every time;
    with the lock disabled the same test stores a cycle (proving the test
    bites); depth beyond `max_depth` refused; a link to an item renders the
    item's alias and the new alias after it changes; links are absent from
    BG11f's listings. Fails on `main`: no kind 7.
    Waits on: BG15b, BG11b, BG11f, BG11g. Unblocks: BG15n.

13. **Menu links move (BG15n).**
    Scope: the `_incompatible_` move of [Upgrades](#upgrades); navigation,
    the menu admin and the item form's menu settings on link items (menus
    offered from the type's `settings.menus`); deleting an item deletes the
    links that target it with children promoted; config import of old
    `menu_link.*.yml`; `menu_link` dropped; `performance_counts.toml` SQL text
    updated with unchanged counts.
    Migration: `_incompatible_`, three files.
    Tests first: `crates/kernel/tests/menu_move_test.rs` on a fresh database:
    seeded menus with three levels, a link to an item by path and one by alias,
    an external link and a hidden link render the same trees and hrefs before
    and after; a seeded cycle is cut and logged; deleting the target item
    removes its link and lifts the link's children one level; the menu
    statement counts of every `performance_test` page are unchanged, and two
    menus of 1,000 links cost what two of 3 cost.
    Waits on: BG15m. Unblocks: mega menu rendering, BG15q.

14. **Redirect storage owned by the kernel (BG15o).**
    Scope: the kernel migration creating or extending `redirect` with
    `match_kind`, `weight`, `target_item_id` and `origin`; the lookup limited
    to exact rows with unchanged cost; a redirect to an item answering its
    current alias; sources stored without a trailing slash; the
    `trovato_redirects` manifest description corrected.
    Migration: additive; not `_incompatible_`.
    Tests first: `crates/kernel/tests/redirect_storage_test.rs`: on a database
    where the plugin never ran, the kernel's table exists and redirects
    resolve; a redirect to an item follows the item's alias change; a stored
    row with `match_kind` 2 is never served by the exact lookup; the redirect
    statement count of a missed and a hit lookup is unchanged.
    Waits on: nothing. Unblocks: BG15p, pattern redirects and the URL tester,
    the trailing slash setting.

15. **Aliases owned by item revisions (BG15p).**
    Scope: `item_revision.alias`, `url_alias.item_id` and `revision_id`;
    Live and stage saves as specified; the stage shadow in the lookup
    statement; publish and discard of alias rows; alias claims in
    `item_unique`; automatic redirects on a Live alias change and at publish;
    pathauto writing the revision.
    Migration: `_incompatible_` (the previous binary would edit Live rows from
    a stage).
    Tests first: `crates/kernel/tests/stage_alias_test.rs`: an alias changed
    on a Live item inside a stage leaves Live answering at the old alias and
    the stage at the new one (on `main` Live moves at once); the old alias does
    not answer in the stage; publish makes the new alias current and the old one
    a 301 to the item; discard leaves Live as it was; a second item cannot take
    the stage's new alias on Live meanwhile; reverting a revision restores its
    alias. Fails on `main`.
    Waits on: BG15o, BG11e. Unblocks: per language aliases on the stage
    overlay (with BG15q).

16. **Stages for media, tiles and menu links (BG15q).**
    Scope: stage revisions for kinds 5, 6 and 7 on BG11u's mechanism; the
    stage overlay in the tile cache and in the menu load statement; menu cycle
    checks across Live and every open stage under the menu lock; publish
    applying references, claims and alias rows through `apply_row_effects`;
    the Live only refusal removed for the three kinds.
    Migration: none.
    Tests first: `crates/kernel/tests/stage_media_tiles_menus_test.rs`: a menu
    link renamed and a new one added in a stage are invisible on Live and
    visible in the stage until publish, then both on Live; a Live move and a
    stage move that together would make a cycle leave one refused; a tile edited
    in a stage renders its stage text in the stage's preview only; an image's
    alt text changed in a stage shows in the stage only. Fails before this part,
    which refuses the stage saves.
    Waits on: BG11u, BG15e, BG15k, BG15n, BG15p. Unblocks: per language
    aliases on the stage overlay.

### Summary table

| Part | Scope | Estimate | Migration | Waits on | Unblocks |
|---|---|---|---|---|---|
| 1 BG15b | item reference index | 1.5 h | additive | BG11e | 2, 4, 12 |
| 2 BG15c | media kind, sources, types | 2 h | additive | 1, BG11c, BG11f | 3, crop centre |
| 3 BG15d | media access and permissions | 1.5 h | none | 2, BG11g | 4 |
| 4 BG15e | files move into media | 2 h (split rule) | `_incompatible_` | 3 | 5, 7 |
| 5 BG15f | media library list | 2 h | indexes | 4 | 6, 8 |
| 6 BG15g | media add, edit, delete, bulk | 1.75 h | none | 5, BG11h | crop centre |
| 7 BG15h | Media field, formatter, no JS widget | 2 h | none | 4 | 8 |
| 8 BG15i | media picker dialog | 2 h | none | 5, 7 | page builder images, rich text images, oEmbed, crop centre |
| 9 BG15j | tile kind, types, placement | 2 h | additive | BG11b, BG11f, BG11g | 10 |
| 10 BG15k | tiles move | 2 h | `_incompatible_` | 9 | 11, 16 |
| 11 BG15l | three paths, globs, tile cache | 1.5 h | none | 10 | none |
| 12 BG15m | menus as config, link kind | 2 h | additive | 1, BG11b, BG11f, BG11g | 13 |
| 13 BG15n | menu links move | 2 h | `_incompatible_` | 12 | 16, mega menu |
| 14 BG15o | redirect storage | 1 h | additive | nothing | 15, pattern redirects, trailing slash |
| 15 BG15p | aliases owned by revisions | 2 h | `_incompatible_` | 14, BG11e | 16, per language aliases |
| 16 BG15q | stages for the three kinds | 2 h | none | BG11u, 4, 10, 13, 15 | per language aliases |

Sixteen parts, about 29 hours of agent work.

**Parallel.** Part 14 has no dependency and can start at once. Once BG11e
lands, part 1 can start; once BG11b, BG11f and BG11g land, part 9 can start.
After part 1, the media chain (2 to 8), the tile chain (9 to 11) and the menu
chain (12, 13) run beside each other; within the media chain, 6 and 7 run
beside each other after their parents. Part 15 can run beside all three chains.
Part 16 is last.

## Later work this plan unblocks

| Later work | Waits on |
|---|---|
| Page builder image fields (a `Media` field in page builder components) | BG15i |
| Rich text image insert (the editor's image button opens the picker and stores a media reference in the text) | BG15i, with the embedded reference written into `item_reference` by the same row effects |
| Image crop centre on derivatives (a focal point field on the `image` type, used by image styles) | BG15c, BG15g, BG15i |
| oEmbed remote media (fetching the provider's embed and thumbnail for `remote_video`) | BG15c, BG15i |
| Per language aliases on the stage overlay | BG15p, BG15q |
| Pattern redirects and the URL tester | BG15o |
| The trailing slash setting | BG15o |
| Mega menu rendering | BG15n |

## Where each requirement is answered

| Requirement | Section |
|---|---|
| Media item kind and media types | [Media](#media), parts 2 to 4 |
| Binary stays in `FileStorage` | [Shape](#shape) of Media |
| Alt text required through generic validation | [Shape](#shape) of Media, part 2 |
| Reuse and usage tracking replacing `file_reference` | [The item reference index](#the-item-reference-index), parts 1, 4 |
| Deletion refused while used unless forced | [Shape](#shape) of Media, part 6 |
| Image styles and private file access unchanged | [Access on every read path](#access-on-every-read-path), part 4 |
| Library at `/admin/content/media` and `/media`, six permissions | [The media library](#the-media-library), [Permissions](#permissions), parts 3, 5, 6 |
| Plugins register media sources | [Shape](#shape) of Media, part 2 |
| The Media field and the picker, and the part that delivers it | [The Media field and the media picker](#the-media-field-and-the-media-picker), parts 7, 8 (BG15i) |
| Tiles as items, placement as config, typed conditions, three paths, compiled globs | [Tiles](#tiles), parts 9 to 11 |
| Menu config, link items, code links, link types, rendering cost, item targets, deletion, serialized parents | [Menu links](#menu-links), parts 12, 13 |
| Aliases and redirects, staged aliases, pattern and trailing slash readiness | [Aliases and redirects](#aliases-and-redirects), parts 14, 15 |
| Staged menu links and aliases | [Stages](#stages), parts 15, 16 |
| Plugin API additions only | [Plugin API compatibility](#plugin-api-compatibility) |
| Scale and query budgets | [Performance at scale](#performance-at-scale) |
| Access on every read path | [Access on every read path](#access-on-every-read-path) |
