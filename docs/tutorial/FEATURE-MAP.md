# Feature map

Every user facing and developer facing feature of the Trovato kernel, and where
the Ritrovo tutorial teaches it. [OUTLINE.md](OUTLINE.md) is the plan the parts
are written to; this file is the check that nothing is left out by accident.

**Sources.** `CHANGELOG.md` from v0.99.0 to the top, every fragment in
`changelog.d/`, the routes in `crates/kernel/src/routes/`, the CLI in
`crates/kernel/src/main.rs`, the settings in `crates/kernel/src/config.rs`, and
every plugin in `plugins/`. Inventoried on 2026-11-29 against kernel `main` at
`cad74d6`, the commit `ghcr.io/jeremyandrews/trovato:nightly-cad74d6` is built
from. That is the image the tutorial runs, so every feature listed here is in
it.

**Columns.**

- *Code*: one file, at kernel `main`, where the feature lives.
- *Ritrovo uses it*: whether Ritrovo at `f48b9a10` uses the feature, with the
  file that shows it. "no" means no evidence in Ritrovo's `plugins/`, `demo/`,
  `scripts/` or `docs/`.
- *Taught*: `P2.4` is Part 2, step 4 (the steps are listed below). "not taught"
  always gives the reason.

## Steps

| Code | Part and step |
| :- | :- |
| P1.1 | Part 1, Hello, Trovato: Run the kernel |
| P1.2 | Part 1, Hello, Trovato: A content type |
| P1.3 | Part 1, Hello, Trovato: Three conferences |
| P1.4 | Part 1, Hello, Trovato: A gather |
| P1.5 | Part 1, Hello, Trovato: Readable addresses |
| P2.1 | Part 2, Ritrovo arrives: Get Ritrovo and build it |
| P2.2 | Part 2, Ritrovo arrives: Read a plugin's manifest |
| P2.3 | Part 2, Ritrovo arrives: Point the kernel at Ritrovo |
| P2.4 | Part 2, Ritrovo arrives: Configuration as files |
| P2.5 | Part 2, Ritrovo arrives: Turn on the rest |
| P2.6 | Part 2, Ritrovo arrives: Watch it land |
| P2.7 | Part 2, Ritrovo arrives: Where it all went |
| P3.1 | Part 3, Look and feel, and finding a conference: Which file draws what |
| P3.2 | Part 3, Look and feel, and finding a conference: The conference page |
| P3.3 | Part 3, Look and feel, and finding a conference: Speakers |
| P3.4 | Part 3, Look and feel, and finding a conference: Finding a conference |
| P3.5 | Part 3, Look and feel, and finding a conference: Regions, tiles and menus |
| P3.6 | Part 3, Look and feel, and finding a conference: Files and images |
| P3.7 | Part 3, Look and feel, and finding a conference: The front page |
| P4.1 | Part 4, The editorial engine: People and roles |
| P4.2 | Part 4, The editorial engine: Stages |
| P4.3 | Part 4, The editorial engine: The workflow |
| P4.4 | Part 4, The editorial engine: Fix a typo safely |
| P4.5 | Part 4, The editorial engine: Keep editors from colliding |
| P4.6 | Part 4, The editorial engine: Who did what |
| P5.1 | Part 5, Forms and user input: The submission form |
| P5.2 | Part 5, Forms and user input: Where it lands |
| P5.3 | Part 5, Forms and user input: Rich text |
| P5.4 | Part 5, Forms and user input: Calls for papers |
| P5.5 | Part 5, Forms and user input: Kernel form features |
| P6.1 | Part 6, Community: Choose who may register |
| P6.2 | Part 6, Community: Register as an attendee |
| P6.3 | Part 6, Community: Approve the account |
| P6.4 | Part 6, Community: The attendee's pages |
| P6.5 | Part 6, Community: Sign in with a passkey |
| P6.6 | Part 6, Community: Set how comments work |
| P6.7 | Part 6, Community: Post, reply and edit |
| P6.8 | Part 6, Community: Moderate |
| P6.9 | Part 6, Community: Follow a conference |
| P6.10 | Part 6, Community: Mail |
| P7.1 | Part 7, Going global: The site's two languages |
| P7.2 | Part 7, Going global: How a request gets its language |
| P7.3 | Part 7, Going global: An Italian conference |
| P7.4 | Part 7, Going global: Translate a conference |
| P7.5 | Part 7, Going global: An Italian address |
| P7.6 | Part 7, Going global: Interface strings |
| P8.1 | Part 8, Production ready: Settings that change for production |
| P8.2 | Part 8, Production ready: Caching |
| P8.3 | Part 8, Production ready: Watching it |
| P8.4 | Part 8, Production ready: Backups and restore |
| P8.5 | Part 8, Production ready: Upgrades |
| P8.6 | Part 8, Production ready: Deploying |
| P9.1 | Part 9, Search and AI: Search |
| P9.2 | Part 9, Search and AI: AI providers |
| P9.3 | Part 9, Search and AI: Budgets |
| P9.4 | Part 9, Search and AI: AI in the site |
| P9.5 | Part 9, Search and AI: MCP |
| P9.6 | Part 9, Search and AI: With no key |
| P10 | Part 10, Best practices |

## Content model

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Items (content entities with type, title, status, author, created, changed) | user/admin | `crates/kernel/src/content/item_service.rs` | yes: demo/config/seed-content/item.*.yml | P1.3 |
| Content types: admin create and edit, plus types plugins declare through tap_item_info | admin/developer | `crates/kernel/src/routes/admin_content_type.rs` | yes: demo/config/item_type.conference.yml | P1.2 |
| Field types (Text, TextLong, Integer, Float, Boolean, Date, Email, File, RecordReference, Compound, Blocks, CategoryReference) | admin/developer | `crates/plugin-sdk/src/types.rs` | yes: Text/TextLong/Date/Boolean/File/Blocks/RecordReference in item_type.*.yml | P1.2 (kinds); P3.3 (RecordReference); P3.6 (File); P5.3 (Blocks) |
| Field add, edit and delete on a type, with duplicate names refused | admin | `crates/kernel/src/routes/admin_content_type.rs` | no | P1.2 (add, and edit for Start Date and End Date); delete and the duplicate-name check not taught: Part 1 removes no field and never meets a clash |
| Fixes: a content type save keeps its fields, and plugin types merge on boot | admin/developer | `crates/kernel/src/content/type_registry.rs` | yes: types declared in config (item_type.*.yml) | not taught: internal (no user or developer action) |
| CategoryReference field (tag picker, `referenced_tags` in templates) | admin/developer | `crates/kernel/src/routes/category.rs` | no: item_type.conference.yml:9-11 comment says the kernel has no such field kind (stale) | not taught: Ritrovo declares no category field (`field_topics` is left undeclared on purpose, item_type.conference.yml), so no form has a Topics field (P3.4) |
| RecordReference field, autocomplete, and `reverse_references` | user/developer | `static/js/record-ref.js` | yes: item_type.speaker.yml:5-12 (reverse_references.conference) | P3.3 |
| Compound fields | admin/developer | `crates/kernel/src/content/compound.rs` | no | not taught: Ritrovo has no compound field; see plugin-development.md |
| Field cardinality and category validation on every write path | developer | `crates/kernel/src/content/field_values.rs` | no | not taught: internal (no user or developer action) |
| Round-trip-safe field values (a no-op save keeps stored shapes) | developer | `crates/kernel/src/content/field_value.rs` | no | not taught: internal (no user or developer action) |
| Conditional fields (`visible_when`) | admin/developer | `static/js/form-states.js` | no | not taught: Ritrovo has no conditional field |
| Indexed field queries ("Filterable and sortable") | admin/operator | `crates/kernel/src/gather/field_index.rs` | no | P1.2 |
| Lightweight record types, and the admin record browser | developer/admin | `crates/kernel/src/content/record_type.rs` | no | not taught: Ritrovo has no record types; see plugin-development.md |
| Categories (vocabularies) and hierarchical tags, auto slugs | admin | `crates/kernel/src/routes/admin_taxonomy.rs` | yes: demo/config/category.topics.yml, tag.*.yml | P2.6 |
| Owned vocabularies (per-group vocabularies, owner-limited term fields) | developer/admin | `crates/kernel/src/content/owned_vocabulary.rs` | no | not taught: Ritrovo has no owned vocabularies; plugin authors see plugin-development.md |
| Term autocomplete and the term widget | user/admin | `crates/kernel/src/routes/category.rs` | no | not taught: Ritrovo declares no category field, so no form shows the term widget (P3.4) |
| Public category and tag pages and the JSON tag tree (`/category/{id}`, `/tag/{id}/children` etc.) | user/developer | `crates/kernel/src/routes/category.rs` | yes: gather routes by topic (gather_query.ritrovo.by_topic.yml) | P3.4 |
| Publishing options (promote, sticky, authored by, authored on) and type defaults | admin | `crates/kernel/src/content/item_service.rs` | no | P5.5 |
| `body_field` unification (field_body then body for teasers and meta) | user | `crates/kernel/src/content/body_field.rs` | no | not taught: internal (no user or developer action) |
| View counter ("N reads") | admin/user | `crates/kernel/src/content/view_counter.rs` | no | not taught: Ritrovo shows no read count |
| Item delete cleans up aliases, menu links and embed jobs | admin | `crates/kernel/src/content/item_service.rs` | no | not taught: internal (no user or developer action) |
| Block content (Editor.js Blocks fields) rendering | user/developer | `crates/kernel/src/content/block_render.rs` | yes: Blocks fields in item_type.*.yml | P5.3 |
| Page builder components registry (component TOML, root fields, 13 standard components) | developer | `crates/kernel/src/content/page_builder_components.rs` | no | not taught: Ritrovo does not use the page builder |
| Accounts without an e-mail address | admin/operator | `crates/kernel/src/models/user.rs` | no | not taught: every account in the story has an e-mail address |

## Editorial, stages, revisions

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Stages (Live plus custom stages, one default and one public) | admin | `crates/kernel/src/routes/admin_stage.rs` | yes: demo/config/stage.*.yml | P4.2 |
| Stage switcher and the `use stages` permission (`?stage=`) | admin/developer | `crates/kernel/src/routes/helpers.rs` | yes: ritrovo_forms/src/submit.rs (stage) | not taught: no Ritrovo role holds `use stages`; P9.1 names it |
| Editorial workflow transitions (stage moves by permission, move-to-stage, bulk move) | admin/developer | `crates/kernel/src/models/workflow.rs` | yes: demo/config/variable.workflow.editorial.yml | P4.3 |
| New items land on the default stage | admin | `crates/kernel/src/models/stage.rs` | yes: stage.*.yml marks a default | P5.5; P10 |
| Content moderation (Draft, Published, Archived, `/item/{id}/latest`) | admin/developer | `crates/kernel/src/content/moderation.rs` | maybe: role.00000000-...-0002.yml names moderation permissions | P4.4 |
| Revisions: history, preview, word-level compare | user/admin | `crates/kernel/src/content/revision_compare.rs` | no | P4.4 |
| Revision revert (a real update) and revision delete | admin | `crates/kernel/src/routes/item.rs` | no | P4.4 (revert); revision delete is not taught: no step deletes a revision |
| Item preview (optional, disabled or required per type) | user/admin | `crates/kernel/src/content/preview.rs` | no | P5.5 |
| Front-end item add, edit and delete forms | user | `crates/kernel/src/routes/item_form.rs` | no (ritrovo_forms serves its own) | not taught: Ritrovo's submission form (P5.1) and the admin edit form cover every edit in the story |
| Admin content list, filter and bulk actions (publish, delete, promote, sticky, stage) | admin | `crates/kernel/src/routes/admin_content.rs` | no | P2.7; P4.3 |
| Content locking end to end (lease, heartbeat, break lock, 409) | user/admin | `crates/kernel/src/services/content_lock.rs` | no | P4.5 |
| Scheduled publishing on precise timers through the item API | admin | `plugins/trovato_scheduled_publishing/src/lib.rs` | no | P4.5 |
| `view own unpublished content` and the finer author permissions | admin | `crates/kernel/src/models/role.rs` | no | not taught: no Ritrovo role holds it, and no step needs it |
| `publish content` permission | admin | `crates/kernel/src/models/role.rs` | yes: variable.workflow.editorial.yml names "publish content" | P4.3 |
| Edit form saves an item under a workflow without moving it ("Stay on ..." placeholder) | admin | `crates/kernel/src/routes/item_form.rs` | yes: variable.workflow.editorial.yml | P3.3; P4.3 |
| Admin edit form records the revision log message the editor typed | admin | `crates/kernel/src/routes/admin_content.rs` | no | P4.4 |
| Moderated content list's Edit opens the admin edit form on the draft | admin | `crates/kernel/src/routes/admin_content.rs` | no | P4.4 |
| Blocks forms: Preview previews, and the first Save submits | user/admin | `static/js/block-editor.js` | yes: Blocks fields in item_type.*.yml | P3.3; P5.5 |

## Listings and gathers

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Gather query engine (filters, sorts, relationships, includes, pager) | developer/admin | `crates/kernel/src/gather/query_builder.rs` | yes: demo/config/gather_query.*.yml (9) | P1.4 |
| Gather builder admin UI (create, edit, clone, delete, preview) | admin | `crates/kernel/src/routes/gather_admin.rs` | no | P1.4 (create, preview); clone and delete not taught: the reader builds one gather and never copies or removes one |
| Gather builder keeps keys it cannot edit | admin | `static/js/gather-builder.js` | no | not taught: no step edits one of Ritrovo's gathers in the builder; their files are the source (P2.4) |
| Gather pages and route aliases (`routes:` with url args) | user | `crates/kernel/src/routes/gather_routes.rs` | yes: gather_query.ritrovo.by_city.yml (routes, url_arg) | P3.4 |
| Gather display formats (`table`, `list`) and table columns | user/developer | `templates/gather/query--table.html` | yes: 7 table and 2 list formats in gather_query.*.yml | P1.4 |
| Exposed filters with widgets | user | `crates/kernel/src/gather/types.rs` | yes: exposed_label and widget in gather_query.*.yml | P3.4 |
| Taxonomy operators (`has_tag_or_descendants`) | developer | `crates/kernel/src/gather/query_builder.rs` | yes: gather_query.ritrovo.by_topic.yml | P3.4 |
| `semantic_similarity` filter (vector similarity over embeddings) | developer | `crates/kernel/src/gather/gather_service.rs` | yes: gather_query.ritrovo.similar_conferences.yml | P9.4 |
| Current-item context (`current_item.fields.x`) | admin/developer | `crates/kernel/src/gather/gather_service.rs` | no | not taught: Ritrovo's gathers use no current item |
| `or` filter groups | developer | `crates/kernel/src/gather/types.rs` | no | not taught: Ritrovo's gathers use no or group |
| Aggregates (group_by, count/sum/min/max/avg, having, distinct), non-content bases only | developer | `crates/kernel/src/gather/types.rs` | no | not taught: aggregates need a non-content base table; Ritrovo has none |
| Gather access permission, and record gathers gated by `access content` | admin/developer | `crates/kernel/src/gather/access.rs` | no | not taught: Ritrovo's gathers name no access permission |
| Visibility-correct totals and pages, row field access | user/developer | `crates/kernel/src/gather/access.rs` | no | not taught: internal (no user or developer action) |
| Zero-based pager, a page past the end is a 404, site items-per-page default | admin/user | `crates/kernel/src/gather/gather_service.rs` | yes: pager in gather_query.*.yml | P1.4 |
| Row url and author byline in gather rows | user/developer | `templates/gather/row.html` | no | P1.4 |
| Gather translation overlay, wrapped-value reads, numeric jsonb sort | user/developer | `crates/kernel/src/gather/query_builder.rs` | yes: Italian translations (seed-italian) | P7.5 |
| RSS and Atom feeds from gathers (per author and per tag, ETag, Last-Modified) | user/admin | `crates/kernel/src/routes/feed.rs` | no | not taught: Ritrovo links no feed; P8.1 says `SITE_URL` builds feed links |
| Ad hoc gather endpoint `POST /api/v1/gather/query` (administer site, table policy) | developer | `crates/kernel/src/routes/gather.rs` | no | not taught: every listing in the story is a stored gather |
| Stored queries API (`/api/v1/queries`, `/query/{id}/execute`) | developer | `crates/kernel/src/routes/gather.rs` | no | P1.4 |
| `tap_gather_extend` (custom filters and handlers) | developer | `crates/kernel/src/gather/extension.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Front page (any local path, served in place, promoted listing, `/{lang}`) | admin/user | `crates/kernel/src/routes/front.rs` | yes: demo/config/variable.site_front_page.yml | P3.7 |

## Tiles, menus, regions

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Tiles in theme regions (admin CRUD, weights) | admin | `crates/kernel/src/routes/tile_admin.rs` | yes: demo/config/tile.*.yml (header, sidebar, navigation, footer) | P3.5 |
| `custom_html` tiles with optional templates | admin/developer | `crates/kernel/src/services/tile.rs` | yes: 8 custom_html tiles, ritrovo_importer/src/tiles.rs | P3.5 |
| `chat` tile (AI chat widget) | user | `static/js/chat-widget.js` | yes: tile.0193a5a0-0003-...-0009.yml | P9.4 |
| `gather_query` tile rendered on the server | user/admin | `templates/elements/tile--gather_query.html` | no | P3.5 |
| `menu` tile rendered on the server | user | `templates/elements/tile--menu.html` | no | not taught: Ritrovo draws menus in page.html |
| Language switcher tile, of every language or the ones its `languages` names | user/admin | `templates/elements/tile--language_switcher.html` | no | not taught: Ritrovo's conference template draws its own switcher (P7.3) |
| Login form tile (`user_login`) | user | `crates/kernel/src/services/tile.rs` | no | not taught: Ritrovo has no login tile |
| Search form tile (`search_form`), and `full_html` keeping a plain GET search form | user/admin | `crates/kernel/src/services/tile.rs` | no | not taught: Ritrovo draws no search box |
| Tile visibility (roles, paths, audience, content types) | admin | `crates/kernel/src/models/tile.rs` | yes: tile ...0009.yml (roles, paths_exclude) | P3.5 |
| Menus admin (tree editing of menu links) | admin | `crates/kernel/src/routes/admin_menu.rs` | yes: demo/config/menu_link.*.yml | P3.5 |
| Menu links filtered by access and localized with the language prefix | user | `crates/kernel/src/menu/navigation.rs` | yes: menu_link.*.yml on an en/it site | P7.5 |
| Menu links stored as items (`ItemService::create_menu_link`, `menu::item_links`) | developer | `crates/kernel/src/content/menu_link_kind.rs` | no | not taught: the menu screens make them |
| `Link` field values that name an item (`target_item`) | developer | `crates/kernel/src/display/link_targets.rs` | no | not taught: Ritrovo has no `Link` field |
| Template menu variables (`menus_by_name`, `menus_by_parent`, `menus_tree`) and caching | developer | `crates/kernel/src/menu/navigation.rs` | no | not taught: Ritrovo's page.html reads `main_menu` and `menus` instead |
| Stock page.html navigation (dropdowns, mobile menu button) | user | `static/js/site-nav.js` | no (ritrovo page--front.html overrides) | not taught: Ritrovo's page.html replaces the stock navigation |
| Plugin menus (`tap_menu`, MenuRegistry, GET and POST on one path) | developer | `crates/kernel/src/menu/registry.rs` | yes: ritrovo_forms.info.toml (tap_menu) | P2.2; P3.5 |
| Entries of plugins in the main and account menus, renamed, moved or hidden by the site | admin | `crates/kernel/src/menu/entries.rs` | no | not taught: Ritrovo draws menus in page.html |
| Tile label required on the server | admin | `crates/kernel/src/routes/tile_admin.rs` | no | not taught: internal (no user or developer action) |

## Templates and theming

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Tera theme engine with suggestions (`page--front`, `item--{type}`, `query--{id}`, `page--item--{id}`) | developer | `crates/kernel/src/theme/engine.rs` | yes: docs/tutorial/templates/*.html | P3.1 |
| `TEMPLATES_DIR` and `STATIC_DIR` search paths (later wins) | operator/developer | `crates/kernel/src/config.rs` | yes: scripts/demo-bootstrap.sh:32 | P2.3; P3.1 |
| Template parse errors stop startup | operator | `crates/kernel/src/theme/engine.rs` | yes (indirect): scripts/check-tutorial-templates.sh | P3.1 |
| Theme switching (default and admin theme, `THEMES_DIR`, theme.toml) | admin/operator | `crates/kernel/src/theme/registry.rs` | no | not taught: Ritrovo is a template overlay, not a theme |
| Template context: `viewer`, `user_name`, `plugin_output`, `referenced_files`, `page_root` | developer | `crates/kernel/src/theme/viewer.rs` | yes: tutorial item--conference.html | P3.1; P3.2 |
| Page metadata (description, canonical, Open Graph, Twitter card) | user | `crates/kernel/src/content/page_meta.rs` | no | P8.1 |
| Comments rendered on item pages (themeable) | user | `templates/elements/comments.html` | no | P6.7 |
| Themed error pages (`error.html`, `error--{status}.html`) | user/developer | `crates/kernel/src/middleware/error_page.rs` | no | not taught: Ritrovo ships no error template |
| Maintenance mode page | admin/operator | `crates/kernel/src/middleware/maintenance.rs` | no | P8.4 |
| Text formats stored and editable (plain, filtered_html, full_html, markdown) | admin | `crates/kernel/src/content/text_format.rs` | yes: full_html in tile ...0008.yml | P5.3 |
| `full_html` renders sanitized rich HTML | user | `crates/kernel/src/content/filter.rs` | yes: tile ...0008.yml | P3.5; P5.3 |
| `full_html` keeps legacy presentational markup and safe inline styles | user | `crates/kernel/src/content/filter.rs` | no | not taught: Ritrovo's tile bodies hold no presentational markup; P3.5 shows what the cleaning removes |
| One sanitizer (named policies, `strip_html`, responsive_image alt fix) | developer/security | `crates/kernel/src/content/sanitizer_policies.txt` | no | not taught: Ritrovo's templates call no sanitizer filter; P3.5 and P5.3 show the cleaning it does |
| GFM Markdown (tables, footnotes, strikethrough, task lists, code classes kept) | user | `crates/kernel/src/theme/engine.rs` | yes: markdown in seed-content item *02.yml | not taught: one seed page uses Markdown, and no step edits it |
| Plugin templates and static files (`/static/plugins/<plugin>/`) | developer | `crates/kernel/src/routes/static_files.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Asset manifest hashing and static MIME types | operator | `crates/kernel/src/routes/static_files.rs` | no | not taught: internal (no user or developer action) |
| Admin CSS layering (`admin.css` over `base.css`), light and dark, RTL | admin/developer | `static/css/admin.css` | no | not taught: internal (no user or developer action) |
| Page builder editor (Puck) and rendering (default on) | user/developer | `plugins/trovato_page_builder/trovato_page_builder.info.toml` | no | not taught: Ritrovo does not use the page builder |
| `format_date` in the request's language, `time=true`, RFC 3339 input | developer | `crates/kernel/src/theme/engine.rs` | no | not taught: Ritrovo's templates call no `format_date` |
| `plain_text` for teasers and previews (`{{ body.value \| plain_text \| truncate(length=200) }}`): tags stripped, references decoded, escaped once; never `striptags`, which keeps a stored `&amp;` for autoescape to escape again (`&amp;amp;`) | developer | `crates/kernel/src/theme/engine.rs` | no | not taught: Ritrovo's templates print no teaser of stored markup |

## Search

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Server-side full-text search page (Postgres tsvector, websearch-style syntax: a bare word matches as a prefix, a "quoted phrase" matches exactly) | user | `crates/kernel/src/routes/search.rs` | yes: scripts/verify-demo.sh:150 | P9.1 |
| Search field weights per type (`search_field_config`) | admin | `crates/kernel/src/routes/admin_search.rs` | yes: demo/config/search_field_config.*.yml | P9.1 |
| Per-type search switches (include type, include comments) | admin | `crates/kernel/src/routes/admin_search.rs` | no | P9.1 |
| Search settings screen (ranking, boosts, AI stages) | admin | `crates/kernel/src/search/settings.rs` | yes: demo/config/variable.search.yml | P9.1 |
| Native Pagefind index built in the kernel (no pagefind binary), per language | operator/user | `crates/search-index/src/lib.rs` | yes: trovato_search enabled (demo-bootstrap.sh:90) | P9.1 |
| Incremental index updates, `search-index-enqueue` host function, `trovato search rebuild` | operator/developer | `crates/kernel/src/cron/search_update.rs` | yes: ritrovo_importer/src/search_text.rs | P9.1 |
| Scolta client (scolta.js, counts match rendered hits, stale index reload) | user | `static/js/scolta.js` | yes: scripts/pagefind-query.mjs | P9.1 |
| AI search: expand, summarize, follow-up (per-stage switches, budget) | user | `crates/kernel/src/routes/api_search.rs` | yes: variable.search.yml | P9.1; P9.6 |
| Query expansion cache (`CACHE_TTL_SEARCH_EXPAND`) | operator | `crates/kernel/src/search/mod.rs` | no | not taught: Ritrovo keeps the AI stages off (P9.1) |
| Search analytics and report | admin | `crates/kernel/src/search/analytics.rs` | yes: verify-demo.sh:139 | P9.1 |
| Follow-up sentiment classification | admin | `crates/kernel/src/search/sentiment.rs` | no | not taught: needs an AI key and follow-ups switched on; Ritrovo keeps them off |
| Search snippets escaped once, with highlighting | user | `crates/kernel/src/search/snippet.rs` | no | not taught: internal (no user or developer action) |
| Search JSON API `/api/v1/search` | developer | `crates/kernel/src/routes/api_search.rs` | no | P9.1 |
| Embedding index (RAG, backfill, status) | admin/developer | `crates/kernel/src/services/embed_index.rs` | yes: similar_conferences needs embeddings (variable.ai_pricing.yml) | P9.4 |

## Users, auth, permissions

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Login by username or e-mail, JSON login | user | `crates/kernel/src/routes/auth.rs` | yes: scripts/demo-users.sh:44 | P1.1 (username); e-mail and JSON login not taught: the reader signs in through the form |
| Registration modes (open, admin approval, closed) | admin | `crates/kernel/src/routes/auth.rs` | yes (old boolean): demo/config/variable.allow_user_registration.yml | P6.1 |
| E-mail verification | user | `crates/kernel/src/models/email_verification.rs` | no | P6.2 |
| Passkeys (WebAuthn register, login, rename, revoke, remove password) | user | `crates/kernel/src/services/webauthn.rs` | no | P6.5 |
| Passkeys and sessions pages under CSP (scripts moved to files) | user | `static/js/passkeys.js` | no | P6.5 |
| Account recovery (recovery codes, `tap_account_recovery`, admin recovery screen) | user/admin | `crates/kernel/src/services/recovery_flow.rs` | no | not taught: no step loses a password or a device |
| Browser password reset flow | user | `crates/kernel/src/routes/password_reset.rs` | no | not taught: the reset link goes by mail, and the site sends none (P6.10) |
| Session list, rename, revoke and revoke-others (user and admin) | user/admin | `crates/kernel/src/routes/sessions.rs` | no | P6.5 |
| Sessions end on password change, block, reset, logout | user/operator | `crates/kernel/src/services/session_registry.rs` | no | not taught: internal (no user or developer action) |
| Self-service API tokens (stateless, die on revoke) | user/developer | `crates/kernel/src/routes/api_token.rs` | no | P9.5 |
| OAuth2 server (authorize, token, revoke, JWT) | developer | `crates/kernel/src/routes/oauth.rs` | no | not taught: Ritrovo issues no OAuth2 tokens; `docs/mcp.md` covers it |
| Account profile pages | user | `crates/kernel/src/routes/user_profile.rs` | no | P6.4 |
| Self data export | user | `crates/kernel/src/routes/user_data_export.rs` | no | P6.4 |
| Account self-delete with re-auth | user | `crates/kernel/src/routes/user_delete.rs` | no | P6.4 |
| Account cancel (4 methods for content) | admin/user | `crates/kernel/src/routes/user_delete.rs` | no | not taught: no step removes an account |
| `/admin/people/{id}/cancel` alias | admin | `crates/kernel/src/routes/admin_user.rs` | no | not taught: no step removes an account |
| People admin (add, edit, delete, roles on accounts, notify new user) | admin | `crates/kernel/src/routes/admin_user.rs` | yes: demo-users.sh:50 (/admin/people/add) | P4.1; P6.3 |
| Roles and permission grid (only rendered permissions saved) | admin | `crates/kernel/src/routes/admin_user.rs` | yes: demo/config/role.*.yml | P4.1 |
| Plugin permissions through tap_perm (`plugin_permission` table) | developer/admin | `crates/kernel/src/plugin/permission_registry.rs` | yes: ritrovo_access.info.toml (tap_perm) | P2.4; P4.1 |
| One notion of administrator, and `access administration pages` | admin/developer | `crates/kernel/src/permissions.rs` | no | P4.1 |
| Delegated user administration limits, last superuser protected | admin | `crates/kernel/src/routes/admin_user.rs` | no | not taught: only `admin` manages accounts in the story |
| Item access seam (`tap_item_access`, check_access everywhere) | developer | `crates/kernel/src/content/item_service.rs` | yes: ritrovo_access.info.toml | P4.2 |
| Field access seam (`tap_field_access`, read and write) | developer | `crates/kernel/src/content/item_service.rs` | yes: ritrovo_access/src/lib.rs | not taught: `ritrovo_access` implements it, but no step shows a field it hides; plugin authors' reference, in plugin-development.md |
| Access rules (ban masks on name, e-mail and IP) | admin | `crates/kernel/src/services/access_rule.rs` | no | not taught: no ban list in the story |
| "Who can do this?" page | admin | `crates/kernel/src/routes/admin_who_can.rs` | no | P4.1 |
| Denied pages show the login form; unified 401, 403, 303 refusals | user/developer | `crates/kernel/src/routes/helpers.rs` | no | P4.2; P5.1 |
| Login lockout per name and IP, timing-safe | user/operator | `crates/kernel/src/lockout.rs` | no | not taught: no step signs in wrongly to one account; P8.1 shows the sign-in rate limit |
| Admin preferences (per-user theme, admin language, palette keys) | admin | `crates/kernel/src/routes/admin_shell.rs` | no | P1.1 |
| Mail preferences and unsubscribe (`user_mail_preference`) | user | `crates/kernel/src/routes/mail_preference.rs` | no | not taught: the site sends no mail (P6.10) |

## Forms

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Kernel forms pipeline (FormService build and process, `_form_build_id`, expired refusal) | developer | `crates/kernel/src/form/service.rs` | no | P5.1 |
| Form taps fire (`tap_form_alter`, validate, submit) on item, profile, user and comment forms | developer | `crates/kernel/src/form/service.rs` | no | P5.4 |
| Admin structure and content forms on the pipeline | admin/developer | `crates/kernel/src/routes/admin_form.rs` | no | not taught: Ritrovo implements no form tap; P5.4 names `tap_form_validate` on the item forms |
| Config, people, AI, plugin and GET forms on the pipeline, plus the marker guard | admin/developer | `crates/kernel/src/routes/admin_form.rs` | no | not taught: Ritrovo implements no form tap |
| Form AJAX for every editor (`/system/ajax`, `tap_form_ajax`) | user/developer | `crates/kernel/src/form/ajax.rs` | no | not taught: Ritrovo's forms do not use AJAX |
| Item save keeps fields the form did not render | user | `crates/kernel/src/content/submission.rs` | no | not taught: internal (no user or developer action) |
| CSRF (one `_token` field name, rotating per-form tokens) | developer/security | `crates/kernel/src/form/csrf.rs` | yes: ritrovo_forms (no-JS forms) | P5.1 |
| Plugin form seam (`ApiResponse::form`, `form_values`, `escape_html`) | developer | `crates/plugin-sdk/src/types.rs` | no (ritrovo_forms hand-writes HTML) | not taught: `ritrovo_forms` writes its own HTML (P5.1); plugin authors' reference, in plugin-development.md |
| Unified admin form macros (error summary, sticky save, unsaved prompt) | admin | `templates/admin/macros/form.html` | no | not taught: internal (no user or developer action) |
| No-JS delete confirmation pages | admin | `crates/kernel/src/routes/admin_confirm.rs` | no | not taught: internal (no user or developer action) |
| Per-entity delete confirmation templates (`*-delete.html`) | admin | `templates/admin/content-delete.html` | no | not taught: no step deletes a config entity |
| Contact form (`/contact`, `access site-wide contact form`) | user | `plugins/trovato_contact/trovato_contact.info.toml` | no | not taught: `trovato_contact` stays off; Ritrovo's Contact is a page (P6.6) |
| Plugin form taps see every input a page draws for a form (`Form::associated_input`, `name[]` lists, `/admin/confirm`, field AJAX), and every admin form fires `tap_form_submit` | developer | `crates/kernel/src/form/types.rs` | no | not taught: Ritrovo implements no form tap |
| A plugin's refusal on a one-button admin form shows the plugin's words (`admin_form::refused`) | developer/admin | `crates/kernel/src/routes/admin_form.rs` | no | not taught: Ritrovo implements no form tap |
| Site data in admin selects printed as stored (`FormElement::data_options`) | developer/admin | `crates/kernel/src/form/types.rs` | no | not taught: admin interface languages, no story step |
| 32 single-use form tokens per session; Log out forms save no form state | user/developer | `crates/kernel/src/form/csrf.rs` | no | not taught: internal (no user or developer action) |

## Files and media

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| File uploads (10 MB, type checks, multipart) | user/operator | `crates/kernel/src/file/service.rs` | yes: File fields in item_type.*.yml | P3.6 |
| File field references, served to every viewer of the item | user/developer | `crates/kernel/src/content/file_refs.rs` | yes: File fields | P3.6 |
| Admin file list, details, alt text, delete | admin | `crates/kernel/src/routes/admin.rs` | no | P3.6 |
| Media library and picker | admin | `static/js/media-picker.js` | no | not taught: Ritrovo uses file fields, not media entities |
| Image styles (derivatives `/files/styles/{style}/...`) | user/admin | `crates/kernel/src/routes/image_style.rs` | no | P3.6 |
| Files in config sets (`file.<uuid>.yml`) | operator | `crates/kernel/src/config_storage/direct.rs` | no | P8.4 |
| Uploads dir startup probe | operator | `crates/kernel/src/file/storage.rs` | no | not taught: internal (no user or developer action) |
| S3-compatible storage (`FILE_STORAGE=s3`, `S3_*`) | operator | `crates/kernel/src/file/storage.rs` | no | P8.6 |
| `trovato files migrate-to-s3` | operator | `crates/kernel/src/file/migrate.rs` | no | not taught: the tutorial site keeps uploads on a volume; P8.6 names `FILE_STORAGE=s3` |
| Block editor upload endpoint | user | `crates/kernel/src/routes/file.rs` | no | P5.3 |
| Plugin route file uploads (`ApiRequest::files`) | developer | `crates/plugin-sdk/src/types.rs` | no | not taught: plugin authors' reference, in plugin-development.md |

## Translation and i18n

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Languages admin (add, edit, delete at runtime) | admin | `crates/kernel/src/routes/admin_language.rs` | yes: demo/config/language.it.yml | P7.1 |
| Language prefix routing, default-language prefix, negotiation | user/operator | `crates/kernel/src/middleware/language.rs` | yes: /it/ pages (tile comments) | P7.1; P7.2 |
| Content translation admin (translate, edit, delete per language) | admin | `crates/kernel/src/routes/admin_translation.rs` | yes: tutorial page--admin--content--translations.html | P7.4 |
| Translations as config (`item_translation.<uuid>.<lang>.yml`) | operator | `crates/kernel/src/config_storage/direct.rs` | yes: demo/config/seed-italian | P7.3 |
| Plugin translation writes through item-api | developer | `crates/kernel/src/host/item.rs` | no | not taught: `ritrovo_translate` wrote translations with SQL, which is refused since they are items; P10 gives the item-api rule |
| hreflang links, front-page translations, `<html lang>` | user | `crates/kernel/src/routes/front.rs` | yes: ritrovo_translate/src/lib.rs (hreflang) | P7.2 (`<html lang>`, the front page); hreflang links not taught: no step reads the page head |
| Admin interface translation function `t`, pseudo-locales | admin/developer | `crates/kernel/src/i18n.rs` | no | not taught: admin interface languages, no story step |
| Admin JavaScript strings translated | admin | `static/js/ai-admin.js` | no | not taught: internal (no user or developer action) |
| Interface strings from .po (trovato_locale) | admin | `plugins/trovato_locale/trovato_locale.info.toml` | yes: demo/config/locale/it.po | P7.6 |
| Config entity translation overlay | admin | `plugins/trovato_config_translation/trovato_config_translation.info.toml` | no | not taught: Ritrovo translates no config entities |
| Front-end language scope (`t`, forms, flash messages, the error page and dates in the request's language; default-language fallback) | user/developer | `crates/kernel/src/i18n.rs` | yes: demo/config/locale/it.po; Accept-Language on /conferences | P7.2 (`<html lang>`); P7.6 (the error page's heading); forms, flash messages and dates not taught: no step reads a form, a message or a date on an Italian page |
| Translate screen: an empty box is a field not translated | admin | `crates/kernel/src/routes/admin_translation.rs` | yes: tutorial page--admin--content--translations.html | P7.4 |
| Taken-name and duplicate-role messages in the admin language | admin | `crates/kernel/src/routes/admin_user.rs` | no | not taught: admin interface languages, no story step |

## AI

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| AI providers (add, edit, test, defaults, models) | admin | `crates/kernel/src/routes/admin_ai_provider.rs` | yes: demo/config/variable.ai_providers.yml | P9.2 |
| One AI send path, SSRF-checked base URL, timeouts | developer/operator | `crates/kernel/src/services/ai_provider.rs` | yes (indirect): ai-api from ritrovo_translate | not taught: internal (no user or developer action) |
| AI budgets (per role, per user, anonymous, 429) | admin | `crates/kernel/src/routes/admin_ai_budget.rs` | yes: demo/config/variable.ai_token_budgets.yml | P9.3 |
| AI pricing on the requested model, unpriced calls reported | operator/admin | `crates/kernel/src/host/ai.rs` | yes: demo/config/variable.ai_pricing.yml | P9.3 |
| AI chatbot (chat config and the `/api/v1/chat` SSE stream) | user/admin | `crates/kernel/src/routes/api_chat.rs` | yes: demo/config/variable.ai_chat_config.yml, chat tile | P9.4 |
| AI Assist on forms (`/api/v1/ai/assist`, own rate bucket) | user | `crates/kernel/src/routes/api_ai_assist.rs` | yes: trovato_ai enabled (demo-bootstrap.sh:86) | P9.4 |
| AI assistant (conversations, proposals applied by a person, scopes) | user/admin | `crates/kernel/src/routes/assistant.rs` | yes: ritrovo_cfp/src/assistant.rs, variable.ai_assistant_config.yml | P9.4 |
| Assistant taps (tap_assistant_scopes, context, tool) | developer | `crates/kernel/src/assistant/registry.rs` | yes: ritrovo_cfp.info.toml | not taught: plugin authors' reference, in plugin-development.md |
| Provider tool calling (OpenAI and Anthropic) | developer | `crates/kernel/src/services/ai_tools.rs` | yes: ritrovo_cfp assistant tools | P9.4 |
| `ai-api` host interface and `ai_background` capability | developer | `crates/kernel/src/host/ai.rs` | yes: ritrovo_translate.info.toml (ai_background) | not taught: plugin authors' reference, in plugin-development.md |
| `use ai` and `use ai assistant` permissions | admin | `crates/kernel/src/models/role.rs` | maybe: role.*.yml | P9.4; P10 |
| trovato_ai field rules, form assist, content intelligence | admin | `plugins/trovato_ai/trovato_ai.info.toml` | yes: demo/config/variable.plugin.trovato_ai.field_rules.yml | P9.4 |
| AI spam moderation of comments | admin | `plugins/trovato_spam/trovato_spam.info.toml` | no | not taught: on for a new site from 0.107 and inert with no AI provider; Ritrovo can turn it off with `trovato plugin disable trovato_spam` |
| AI provider Test button (URL-encoded post, the provider's answer shown) | admin | `static/js/ai-admin.js` | no | P9.2 |

## Plugins and SDK

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| WASM plugin runtime (wasmtime, fuel, epoch CPU budget, wall-clock ceilings) | developer/operator | `crates/kernel/src/plugin/runtime.rs` | yes: 6 plugins | P2.2 |
| Plugin manifest `.info.toml` (taps, capabilities, migrations, api_version, default_enabled) | developer | `crates/kernel/src/plugin/info_parser.rs` | yes: plugins/*/*.info.toml (api 0.106) | P2.2 |
| Capabilities: deny unless declared (`host_interfaces`, `db_tables`, `raw_sql`, `user_directory`) | developer | `crates/kernel/src/plugin/gate.rs` | yes: ritrovo_importer.info.toml (user_directory, raw_sql) | P2.2 |
| Raw SQL guard (parsed, protected tables, read-only transactions) and the admin marker | developer/admin | `crates/kernel/src/host/sql_guard.rs` | yes: every Ritrovo plugin holds raw_sql | P2.2; P2.6 |
| Structured db writes (update, delete, upsert, insert-many) | developer | `crates/kernel/src/host/db.rs` | no (Ritrovo uses query_raw/execute_raw) | not taught: plugin authors' reference, in plugin-development.md |
| `item-api` host (get, save, delete, query items as the user) | developer | `crates/kernel/src/host/item.rs` | yes: ritrovo_cfp (host::get_item, save_item) | P10 |
| `query` host interface (Gather for the viewer) | developer | `crates/kernel/src/host/query.rs` | yes: ritrovo_cfp (host::query) | not taught: plugin authors' reference, in plugin-development.md |
| `text-format` host interface | developer | `crates/kernel/src/host/text_format.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| `user-api` (load-users, find by name, has-permission) | developer | `crates/kernel/src/host/user.rs` | yes: ritrovo_importer/src/tiles.rs (load_users) | not taught: plugin authors' reference, in plugin-development.md |
| `mail` host (send-to-site-contacts, send-to-user) | developer | `crates/kernel/src/host/mail.rs` | no | P6.9 |
| `http` host (outbound, SSRF fence) | developer | `crates/kernel/src/host/http.rs` | yes: ritrovo_importer (host::http_request) | P2.2 |
| `queue` host, `tap_queue_info`, `tap_queue_worker`, DLQ | developer | `crates/kernel/src/host/queue.rs` | yes: ritrovo_importer.info.toml | P2.6 |
| `timer` host and `tap_timer` (precise timers) | developer | `crates/kernel/src/timer/mod.rs` | no | not taught: Ritrovo sets no timer; plugin-timers.md covers it |
| `variables`, `cache-api`, `crypto-api`, `logging`, `request-context` hosts | developer | `crates/kernel/src/host/variables.rs` | yes: variables (ritrovo_access), crypto (ritrovo_forms) | not taught: plugin authors' reference, in plugin-development.md |
| `vocabulary` host and `tap_vocabulary_owner_access` | developer | `crates/kernel/src/host/vocabulary.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Plugin HTTP routes (`tap_api`, ApiResponse, themed responses) | developer | `crates/kernel/src/routes/plugin_api.rs` | yes: ritrovo_forms (ApiResponse::themed_with_status) | P5.1 |
| Plugin admin pages with the kernel sidebar, and `tap_admin_nav` with keywords | developer | `crates/kernel/src/plugin/admin_nav_registry.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Flash messages for plugins (`ApiResponse::with_message`) | developer | `crates/kernel/src/routes/flash.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Item taps (presave, insert, update, delete, view, access) | developer | `crates/kernel/src/tap/dispatcher.rs` | yes: ritrovo_cfp (tap_item_presave, tap_item_view) | P5.4 |
| User taps (register, login, logout, update, delete) | developer | `crates/kernel/src/services/user.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Comment taps (insert, update, delete, access) | developer | `crates/kernel/src/services/comment.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| `tap_install`, claimed once across servers | developer | `crates/kernel/src/plugin/status.rs` | yes: ritrovo_importer (tap_install) | P2.5 |
| `tap_cron` | developer | `crates/kernel/src/cron/mod.rs` | yes: ritrovo_importer, ritrovo_access | P2.2; P2.6 |
| Plugin migrations | developer | `crates/kernel/src/plugin/migration.rs` | yes: ritrovo_forms/migrations | P2.2 |
| Plugin config tables in config export (`[config] tables`, `secret_columns`) | developer | `crates/kernel/src/config_storage/plugin_config.rs` | no | P10 |
| 8 MiB plugin I/O limit, WASI clock | developer | `crates/plugin-sdk/src/abi.rs` | yes (implicit) | not taught: internal (no user or developer action) |
| Plugin SDK crate and macros (`#[plugin_tap]`, prelude, host bindings) | developer | `crates/plugin-sdk/src/lib.rs` | yes: trovato_sdk::prelude in plugins/*/src | not taught: plugin authors' reference, in plugin-development.md |
| Plugin error codes | developer | `crates/plugin-sdk/src/host_errors.rs` | no | not taught: plugin authors' reference, in plugin-development.md |
| Plugin-to-plugin invocation (callee and caller) | developer | `crates/kernel/src/host/plugin_api.rs` | no | not taught: plugin authors' reference, in plugin-development.md |

## Config management

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| `trovato config export` and `config import` (YAML, atomic, `--dry-run`) | operator | `crates/kernel/src/config_storage/yaml.rs` | yes: scripts/demo-bootstrap.sh:283 | P2.4; P8.4 |
| Config entity types (item_type, gather_query, role, stage, tile, menu_link, url_alias, tag, category, variable, language, search_field_config, item, file, text_format, plugin_status) | operator | `crates/kernel/src/config_storage/mod.rs` | yes: demo/config/*.yml | P2.4 |
| Roles carry permissions in config | operator | `crates/kernel/src/config_storage/direct.rs` | yes: role.*.yml | P4.1 |
| Secrets never exported (env references) | operator | `crates/kernel/src/config_storage/yaml.rs` | no | P8.4 |
| Runtime state left out of export, cross-install import | operator | `crates/kernel/src/config_storage/direct.rs` | no | P8.4 |
| Site settings admin (name, slogan, mail summary, front page, update check, maintenance) | admin | `crates/kernel/src/routes/admin_config.rs` | no | P3.7 |
| Pathauto patterns and bulk regenerate | admin | `crates/kernel/src/services/pathauto.rs` | yes: demo/config/variable.pathauto_patterns.yml | P1.5 |
| URL aliases admin and resolution (case and percent tolerant) | admin/user | `crates/kernel/src/routes/admin_alias.rs` | yes: demo/config/url_alias.*.yml | P1.4 |
| Redirects admin, API, loops refused, query matches | admin | `crates/kernel/src/routes/admin_redirect.rs` | no | P8.6 |
| Redirects listing on the shared pager | admin | `crates/kernel/src/routes/admin_redirect.rs` | no | not taught: the redirects list in P8.6 fits on one page |
| Legacy `?q=` redirects | user/operator | `crates/kernel/src/middleware/redirect.rs` | no | not taught: old style URLs from a previous site, no story step |
| `trovato import` (NDJSON content migration, ids kept) | operator | `crates/kernel/src/import/mod.rs` | no | not taught: migrating another site's content, no story step |
| Tutorial config set (kernel fixture) | developer | `crates/kernel/tests/fixtures/config-set` | n/a (Ritrovo ships its own demo/config) | not taught: a kernel test fixture; the tutorial imports Ritrovo's set (P2.4) |

## Caching

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Cross-server cache invalidation (Redis `cache:gen`, per-kind) | operator | `crates/kernel/src/cache/generation.rs` | no | P8.2 |
| Clear all caches button | admin | `crates/kernel/src/routes/admin_performance.rs` | no | P8.2 |
| `trovato cache clear [--kind]` | operator | `crates/kernel/src/main.rs` | no | P8.2 |
| Cache TTLs (`CACHE_TTL_*`) | operator | `crates/kernel/src/config.rs` | no | P8.2 |
| File Cache-Control policy, feed ETags | operator | `crates/kernel/src/routes/file.rs` | no | P8.2 |

## Cron, queues, timers

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Cron endpoint `/cron/{key}` and status | operator | `crates/kernel/src/routes/cron.rs` | yes: scripts/demo-cron.sh | P8.1 |
| Built-in cron scheduler (`CRON_INTERVAL_SECS`, default 300) | operator | `crates/kernel/src/cron/mod.rs` | no: demo-cron.sh:5 says the kernel has no scheduler (stale) | P2.3; P2.6 |
| Cron report and Run now, scheduler settings | admin | `crates/kernel/src/routes/admin_reports.rs` | no | P2.6; P8.3; P8.4 |
| Cron locks, heartbeat, task timeouts, bounded Redis | operator | `crates/kernel/src/redis_conn.rs` | no | not taught: internal (no user or developer action) |
| Plugin queue v2 (per-queue width, max_attempts, reaper, drain budget, outcome logs) | operator/developer | `crates/kernel/src/cron/mod.rs` | yes: ritrovo_importer (tap_queue_worker) | P2.6 |
| Dead letter queue admin and API | admin | `crates/kernel/src/routes/admin_queue.rs` | no | not taught: no import job fails in the story |
| Precise timers admin (list, edit, cancel, settings) | admin | `crates/kernel/src/routes/admin_timers.rs` | no | not taught: Ritrovo sets no timer |
| Batch API (create, poll, cancel) | developer | `crates/kernel/src/batch/service.rs` | no | not taught: nothing in the kernel runs a batch |

## Security

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Security headers and CSP (`CSP_REPORT_URI`, `CSP_REPORT_ONLY`), HSTS gated | operator | `crates/kernel/src/middleware/security_headers.rs` | no | P8.6 |
| No inline scripts or handlers (guard test) | developer/security | `crates/kernel/src/routes/template_script_tests.rs` | no | P8.6; P10 |
| Rate limiting by bucket and role (`TROVATO_RATE_LIMIT_*`) | operator | `crates/kernel/src/middleware/rate_limit.rs` | no | P8.1 |
| Trusted proxies (CIDR), one client address resolver | operator | `crates/kernel/src/client_addr.rs` | no | P8.6 |
| `CLIENT_IP_STORAGE` (full, truncated, none) | operator | `crates/kernel/src/config.rs` | no | not taught: the default, full addresses, suits Ritrovo, and no step changes it |
| `COOKIE_SECURE`, `COOKIE_SAME_SITE` | operator | `crates/kernel/src/config.rs` | no | P8.1 |
| Outbound network policy (SSRF, IPv6 forms) | operator | `crates/kernel/src/net_policy.rs` | yes (indirect): ritrovo_importer http | not taught: Ritrovo's importer fetches one public host, which the policy allows |
| Security audit log (account events, transactional) | operator/admin | `crates/kernel/src/audit.rs` | no | P4.6 |
| Content audit trail and report | admin | `crates/kernel/src/services/audit.rs` | no | P4.6 |
| `Trovato.fetch` (CSRF token rotation in JS) | developer/user | `static/js/trovato.js` | no | not taught: Ritrovo ships no script of its own; api-reference.md covers it |
| CORS (`CORS_ALLOWED_ORIGINS`) and bearer JWT auth | operator | `crates/kernel/src/middleware/bearer_auth.rs` | no | not taught: Ritrovo serves no cross-origin clients |
| SECURITY.md and the review brief | operator | `SECURITY.md` | no | not taught: written for kernel reviewers; Part 10 gives the operator's security rules |
| CAPTCHA (Cloudflare Turnstile) | admin | `plugins/trovato_captcha/trovato_captcha.info.toml` | no | P5.4 |

## Performance

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| `trovato generate` (deterministic synthetic site) | developer/operator | `crates/kernel/src/generate.rs` | no | P8.6 |
| Deterministic per-page statement count tests | internal | `crates/kernel/tests/fixtures/performance_counts/` | no | not taught: internal (no user or developer action) |
| Server-Timing breakdown (`SERVER_TIMING`), slow request log | operator/admin | `crates/kernel/src/middleware/query_profiler.rs` | no | P8.3 |
| Field query benchmark (1M items) | developer | `benchmarks/field-queries` | no | not taught: internal (no user or developer action) |
| Gather limits (`GATHER_MAX_PAGE_SIZE`, `GATHER_ACCESS_MAX_SCAN`) | operator | `crates/kernel/src/config.rs` | no | P10 |

## Operations, deploy, observability

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Web installer (welcome, site, admin, complete; one admin under a lock) | operator | `crates/kernel/src/routes/install.rs` | no (CLI bootstrap) | P1.1 |
| `trovato serve` | operator | `crates/kernel/src/main.rs` | yes: scripts/serve-demo.sh | P1.1 |
| `trovato migrate` (advisory lock, status, dry run), `MIGRATE_ON_START` | operator | `crates/kernel/src/migrate.rs` | no | P8.5 |
| Expand and contract migration rule | developer | `crates/kernel/src/migration_rule.rs` | no | P8.5 |
| Health endpoints (`/health`, live, ready, `HEALTH_TOKEN`) and graceful drain | operator | `crates/kernel/src/routes/health.rs` | yes: scripts/serve-demo.sh | P1.1; P8.3 (the endpoints and `HEALTH_TOKEN`); graceful drain not taught: the reader never stops a server under load |
| `/metrics` (Prometheus, `METRICS_TOKEN`, cache and HTTP series) | operator | `crates/kernel/src/routes/metrics.rs` | no | P8.3 |
| OTLP trace export (`TRACING_EXPORT=otlp`, telemetry spans) | operator | `crates/kernel/src/telemetry/export.rs` | no | not taught: Ritrovo runs no trace collector; tracing.md covers it |
| Site log (system_log, retention) | admin/operator | `crates/kernel/src/system_log.rs` | no | P4.6; P8.3 |
| Status report (versions, DB, Redis, cron, uploads, S3 row) | admin | `crates/kernel/src/routes/admin_reports.rs` | no | P8.3 |
| Release and security update check | admin/operator | `crates/kernel/src/update_status.rs` | no | not taught: a nightly image has no release to compare with |
| Transactional mail outbox (SMTP from env only, retries, limits) | operator | `crates/kernel/src/services/mail_worker.rs` | no | P6.10 |
| Multi-server clusters (shared PG, Redis, volume; session reconnect) | operator | `docs/deployment/multi-server.md` | no | P8.6 |
| Multi-tenancy (tenant model, `TENANT_RESOLUTION_METHOD`) | operator | `crates/kernel/src/middleware/tenant.rs` | no | not taught: one site per database in the story |
| Docker images (multi-arch, built plugins only), Kubernetes manifests | operator | `Dockerfile` | yes: docker-compose.demo.yml | P1.1; P8.6 |
| `PLUGINS_DIR` search path, `DISABLED_PLUGINS` | operator | `crates/kernel/src/config.rs` | yes: scripts/assemble-overlay.sh | P2.3 (`PLUGINS_DIR`); `DISABLED_PLUGINS` not taught: the reader turns plugins on with `trovato plugin enable` and never needs to keep one off |
| Production hosting design doc | operator | `docs/design/production-hosting.md` | no | not taught: a design note; Part 8 is the operator's guide |
| Sitemap.xml (absolute, hreflang) and robots.txt | user/operator | `crates/kernel/src/routes/sitemap.rs` | no | P8.1 |
| MCP server (tools list_items, get_item, create_item, update_item, delete_item, list_content_types, list_categories, list_tags, run_gather, search) | developer | `crates/mcp-server/src/server.rs` | no (docker-compose.mcp.yml exists, not checked) | P9.5 |
| Versioned JSON API `/api/v1` with generated OpenAPI, `/api` aliases deprecated | developer | `crates/kernel/src/routes/api.rs` | yes: ritrovo_importer/src/api.rs (/api/v1) | P1.3 |
| One JSON error shape and one list shape | developer | `crates/kernel/src/error.rs` | no | not taught: internal (no user or developer action) |
| Installer keeps what was typed on a refused step | operator | `crates/kernel/src/routes/install.rs` | no | not taught: the installer run in P1.1 has no refused step |

## Admin UI

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Task-based admin IA (7 groups, landing pages, breadcrumbs) | admin | `crates/kernel/src/routes/admin_nav.rs` | no | P1.1 |
| Permission-aware sidebar and dashboard cards | admin | `crates/kernel/src/routes/admin_nav.rs` | no | not taught: no step compares the admin menu across roles |
| Admin dashboard panels (recent content, waiting, scheduled, errors) | admin | `crates/kernel/src/routes/admin_dashboard.rs` | no | P1.1 |
| Admin search and command palette (Ctrl+K) | admin | `crates/kernel/src/routes/admin_search_index.rs` | no | P1.1 |
| Unified admin listings (filter, sort, 50 per page) | admin | `crates/kernel/src/routes/admin_list.rs` | no | P2.7 |
| Admin wayfinding (icons, group expansion, status badges) | admin | `static/js/admin-shell.js` | no | not taught: internal (no user or developer action) |
| One flash helper on every page | user/admin | `crates/kernel/src/routes/flash.rs` | no | not taught: internal (no user or developer action) |
| Accessibility report (missing alt) | admin | `crates/kernel/src/content/accessibility_scan.rs` | no | P3.6 |
| Plugins admin (enable or disable, pending restart, raw_sql marker) | admin | `crates/kernel/src/routes/plugin_admin.rs` | no (CLI) | P2.6 |
| Comment moderation admin (approve, unpublish, spam, settings) | admin | `crates/kernel/src/routes/comment.rs` | no | P6.8 |
| Appearance admin | admin | `crates/kernel/src/routes/admin_appearance.rs` | no | not taught: Ritrovo is a template overlay, not a theme |
| Admin accessibility CI (axe, RTL, dark, keyboard) | internal | `tests/admin-a11y/specs/aria.spec.mjs` | no | not taught: internal (no user or developer action) |

## Comments

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Threaded comments (reply, edit own, delete own, no-JS) | user | `crates/kernel/src/routes/comment.rs` | no | P6.7 |
| Four statuses, default status, trust ladder | admin | `crates/kernel/src/services/comment.rs` | no | P6.8 |
| Per-type comment settings (open, closed, hidden; threaded; order; paging) | admin | `crates/kernel/src/content/comment_settings.rs` | no | P6.6 |
| Comment preview, optional subject, permalink | user | `templates/elements/comment-single.html` | no | P6.7 |
| Comment notification mails (on publish, can be turned off) | user/admin | `crates/kernel/src/services/email_templates.rs` | no | P6.8; P6.10 |

## Bundled plugins

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| trovato_ai: AI field rules, form assist, content intelligence (on for a new site from 0.107) | admin | `plugins/trovato_ai/trovato_ai.info.toml` | yes: enabled in demo-bootstrap.sh:90 | P9.4 |
| trovato_audit_log: audit logging for content, auth and permissions (its menu path is now served by the kernel) | admin | `plugins/trovato_audit_log/trovato_audit_log.info.toml` | no | P4.6 |
| trovato_block_editor: Editor.js for Blocks fields (default off) | user | `plugins/trovato_block_editor/trovato_block_editor.info.toml` | no (Blocks fields used, plugin not enabled) | P5.3 |
| trovato_blog: blog type with tags, listing, author and tag feeds | user | `plugins/trovato_blog/trovato_blog.info.toml` | no | not taught here: building-your-first-site.md owns the blog |
| trovato_book: ordered page trees with prev, next and up (default off) | admin/user | `plugins/trovato_book/trovato_book.info.toml` | no | not taught: Ritrovo has no books |
| trovato_captcha: Cloudflare Turnstile (on for a new site from 0.107; inert until `SLOT_FORM_HUMAN_CHECK=plugin:trovato_captcha`; Ritrovo can turn it off with `trovato plugin disable trovato_captcha`) | admin | `plugins/trovato_captcha/trovato_captcha.info.toml` | no | P5.4 |
| trovato_categories: vocabulary and term management | admin | `plugins/trovato_categories/trovato_categories.info.toml` | yes (kernel categories) | P2.6 |
| trovato_comments: threaded comments with moderation | user/admin | `plugins/trovato_comments/trovato_comments.info.toml` | yes: demo-bootstrap.sh:234 (its seeded permissions) | P6.6 |
| trovato_config_translation: config entity translation overlay | admin | `plugins/trovato_config_translation/trovato_config_translation.info.toml` | no | not taught: Ritrovo translates no config entities |
| trovato_contact: site contact form (default off) | user | `plugins/trovato_contact/trovato_contact.info.toml` | no | not taught: it stays off; Ritrovo's Contact is a page (P6.6) |
| trovato_content_locking: pessimistic locking | user | `plugins/trovato_content_locking/trovato_content_locking.info.toml` | no | P4.5 |
| trovato_content_translation: field-level translation overlay | admin | `plugins/trovato_content_translation/trovato_content_translation.info.toml` | yes: ritrovo_translate dependency | P7.3; P7.4 |
| trovato_field_access_ref: reference tap_field_access (default off) | developer | `plugins/trovato_field_access_ref/trovato_field_access_ref.info.toml` | no | not taught: reference plugin for tap_field_access |
| trovato_image_styles: image derivatives with effects | admin | `plugins/trovato_image_styles/trovato_image_styles.info.toml` | no | P3.6 |
| trovato_locale: interface strings with .po import | admin | `plugins/trovato_locale/trovato_locale.info.toml` | yes: demo/config/locale/it.po | P7.6 |
| trovato_media: media types and permissions | admin | `plugins/trovato_media/trovato_media.info.toml` | no | not taught: Ritrovo uses file fields, not media entities |
| trovato_oauth2: OAuth2 server with JWT (missing migration fixed in 0.105; off for a new site from 0.107) | developer | `plugins/trovato_oauth2/trovato_oauth2.info.toml` | no | not taught: Ritrovo issues no OAuth2 tokens; P8.1 sets its `JWT_SECRET` |
| trovato_page_builder: Puck page composition (default on) | user | `plugins/trovato_page_builder/trovato_page_builder.info.toml` | no | not taught: Ritrovo does not use the page builder |
| trovato_record_ref: reference lightweight-record type (default off) | developer | `plugins/trovato_record_ref/trovato_record_ref.info.toml` | no | not taught: reference plugin for record types |
| trovato_recovery_ref: reference tap_account_recovery (default off) | developer | `plugins/trovato_recovery_ref/trovato_recovery_ref.info.toml` | no | not taught: reference plugin for account recovery |
| trovato_redirects: redirects with alias-change tracking | admin | `plugins/trovato_redirects/trovato_redirects.info.toml` | no | P8.6 |
| trovato_scheduled_publishing: future publish and unpublish | admin | `plugins/trovato_scheduled_publishing/trovato_scheduled_publishing.info.toml` | no | P4.5 |
| trovato_search: Pagefind client search (on for a new site from 0.107) | user | `plugins/trovato_search/trovato_search.info.toml` | yes: enabled in demo-bootstrap.sh:90 | P2.5; P9.1 |
| trovato_seo: meta tags, Open Graph, sitemap, JSON-LD | user | `plugins/trovato_seo/trovato_seo.info.toml` | no | P8.1 |
| trovato_series: blog series prev and next (default off) | user | `plugins/trovato_series/trovato_series.info.toml` | no | not taught: Ritrovo has no blog series |
| trovato_spam: AI comment moderation (on for a new site from 0.107; with no AI provider it leaves comments as they are) | admin | `plugins/trovato_spam/trovato_spam.info.toml` | no | not taught: Ritrovo does not use it, and can turn it off with `trovato plugin disable trovato_spam` |
| trovato_webhooks: webhooks with HMAC-SHA256 signatures | developer | `plugins/trovato_webhooks/trovato_webhooks.info.toml` | no | not taught: Ritrovo sends no webhooks |
| goose: load testing types (test runs, scenarios, sites); not taught, load-test plugin | internal | `plugins/goose/goose.info.toml` | no | not taught: load-testing plugin |

## Test and internal

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| test_ai_background: background AI principal. Not taught: test plugin | internal | `plugins/test_ai_background` | no | not taught: test plugin |
| test_assistant_scope: assistant scope fixture. Not taught: test plugin | internal | `plugins/test_assistant_scope` | no | not taught: test plugin |
| test_comment_taps: comment write taps and access votes. Not taught: test plugin | internal | `plugins/test_comment_taps` | no | not taught: test plugin |
| test_e2e_bystander, test_e2e_callee, test_e2e_caller, test_e2e_nocaps: plugin-to-plugin invoke and sandbox. Not taught: test plugins | internal | `plugins/test_e2e_caller` | no | not taught: test plugin |
| test_form_taps, test_form_taps_b: form alter, validate and submit. Not taught: test plugins | internal | `plugins/test_form_taps` | no | not taught: test plugin |
| test_item_background, test_item_deny, test_item_grant, test_item_taps, test_item_writer: item-api fixtures. Not taught: test plugins | internal | `plugins/test_item_writer` | no | not taught: test plugin |
| test_members: user directory and mail by id. Not taught: test plugin | internal | `plugins/test_members` | no | not taught: test plugin |
| test_menu_entries: /user menu entries. Not taught: test plugin | internal | `plugins/test_menu_entries` | no | not taught: test plugin |
| test_main_entries: main navigation entries. Not taught: test plugin | internal | `plugins/test_main_entries` | no | not taught: test plugin |
| test_item_tabs: two tabs beside an item's own. Not taught: test plugin | internal | `plugins/test_item_tabs` | no | not taught: test plugin |
| test_owned_vocabulary: clubs owning vocabularies. Not taught: test plugin | internal | `plugins/test_owned_vocabulary` | no | not taught: test plugin |
| test_page_builder_components: plugin components and root fields. Not taught: test plugin | internal | `plugins/test_page_builder_components` | no | not taught: test plugin |
| test_plugin_api: plugin-served HTTP. Not taught: test plugin | internal | `plugins/test_plugin_api` | no | not taught: test plugin |
| test_queue_worker: queue v2. Not taught: test plugin | internal | `plugins/test_queue_worker` | no | not taught: test plugin |
| test_route_share_a, test_route_share_b: two plugins sharing a route shape. Not taught: test plugins | internal | `plugins/test_route_share_a` | no | not taught: test plugin |
| test_recovery_bystander: a rogue recovery plugin. Not taught: test plugin | internal | `plugins/test_recovery_bystander` | no | not taught: test plugin |
| test_search_enqueue: search-index-enqueue. Not taught: test plugin | internal | `plugins/test_search_enqueue` | no | not taught: test plugin |
| test_site_queries: site listings without raw_sql. Not taught: test plugin | internal | `plugins/test_site_queries` | no | not taught: test plugin |
| test_timer: precise timers. Not taught: test plugin | internal | `plugins/test_timer` | no | not taught: test plugin |
| Changelog fragments and gate | internal | `scripts/changelog-check.sh` | no | not taught: internal (CI) |
| Two-node cluster CI harness | internal | `docker-compose.cluster.yml` | no | not taught: internal (CI) |
| Plugin build parity guard | internal | `scripts/ci-build-plugins.sh` | no | not taught: internal (CI) |
| Pagefind compatibility harness | internal | `crates/pagefind-harness` | no | not taught: internal (CI) |
| File storage conformance tests and MinIO in CI | internal | `scripts/ci-start-minio.sh` | no | not taught: internal (CI) |
| Rules (events, conditions, actions) design only, no code | internal | `docs/design/rules.md` | no | not taught: design only, no code |
| Ritrovo importer built from Ritrovo's source for the paired consumer test (`BUILT_FROM`) | internal | `scripts/ci-build-plugins.sh` | n/a (source lives in ritrovo) | not taught: internal (CI) |

## CLI reference (trovato binary)

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| `trovato serve` (default) | operator | `crates/kernel/src/main.rs` | yes: serve-demo.sh | P1.1 |
| `trovato plugin new, list, install, migrate, enable, disable` | developer/operator | `crates/kernel/src/plugin/cli.rs` | yes: demo-bootstrap.sh:294 (plugin enable) | P2.3; P2.4 |
| `trovato config export [--clean]` and `import [--dry-run]` | operator | `crates/kernel/src/main.rs` | yes: demo-bootstrap.sh:283 | P2.4; P8.4 |
| `trovato user create, reset-password, role-add, role-remove, roles` | operator | `crates/kernel/src/main.rs` | yes: demo-users.sh:9 (role-add) | P4.1 |
| `trovato cache clear [--kind]` | operator | `crates/kernel/src/main.rs` | no | P8.2 |
| `trovato search rebuild` | operator | `crates/kernel/src/main.rs` | no | P9.1 |
| `trovato item revision-delete` | operator | `crates/kernel/src/main.rs` | no | not taught: no step deletes a revision |
| `trovato import <file> [--dry-run]` | operator | `crates/kernel/src/import/mod.rs` | no | not taught: migrating another site's content, no story step |
| `trovato migrate [--status] [--dry-run]` | operator | `crates/kernel/src/migrate.rs` | no | P8.5 |
| `trovato generate` | developer | `crates/kernel/src/generate.rs` | no | P8.6 |
| `trovato files migrate-to-s3` | operator | `crates/kernel/src/file/migrate.rs` | no | not taught: the tutorial site keeps uploads on a volume; P8.6 names `FILE_STORAGE=s3` |
| `trovato locale import --language <lang> <file.po>` | operator | `crates/kernel/src/main.rs` | yes: demo/config/locale/it.po | P7.6 |

## Operator settings (environment)

| Feature | Kind | Code | Ritrovo uses it | Taught |
| :- | :- | :- | :- | :- |
| Core: `DATABASE_URL`, `DATABASE_MAX_CONNECTIONS`, `REDIS_URL`, `PORT`, `SITE_URL` | operator | `crates/kernel/src/config.rs` | yes: scripts/serve-demo.sh | P1.1; P8.1 |
| Paths: `PLUGINS_DIR`, `TEMPLATES_DIR`, `STATIC_DIR`, `THEMES_DIR`, `UPLOADS_DIR`, `FILES_URL`, `PAGEFIND_OUTPUT_DIR` | operator | `crates/kernel/src/config.rs` | yes: demo-bootstrap.sh:32 | P2.3 |
| Storage: `FILE_STORAGE`, `S3_BUCKET`, `S3_REGION`, `S3_ENDPOINT`, `S3_PREFIX`, `S3_ALLOW_HTTP` | operator | `crates/kernel/src/config.rs` | no | P8.6 (`FILE_STORAGE`) |
| Cron and timers: `CRON_KEY`, `CRON_INTERVAL_SECS`, `TIMER_MAX_*`, `TIMER_MIN_REPEAT_SECS` | operator | `crates/kernel/src/config.rs` | yes: CRON_KEY in demo-cron.sh | P2.3 (`CRON_INTERVAL_SECS`); P8.1 (`CRON_KEY`); `TIMER_*` not taught: the defaults suit Ritrovo |
| Plugin limits: `PLUGIN_FUEL_LIMIT`, `PLUGIN_BACKGROUND_FUEL_LIMIT`, `PLUGIN_ENABLE_FUEL`, `PLUGIN_LIMIT_*`, `PLUGIN_LOCK_TIMEOUT_MS`, `PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS`, `PLUGIN_MAX_*`, `PLUGIN_*_WALLCLOCK_SECS`, `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS`, `DISABLED_PLUGINS` | operator | `crates/kernel/src/config.rs` | no | not taught: defaults suit Ritrovo; INSTALL.md lists them |
| Mail: `SMTP_*` (env only), `MAIL_WORKERS`, `MAIL_BATCH`, `MAIL_*_LIMIT`, `MAIL_*_RETENTION_DAYS` | operator | `crates/kernel/src/config.rs` | no | P6.10 |
| Security: `TRUSTED_PROXIES`, `CLIENT_IP_STORAGE`, `COOKIE_SECURE`, `COOKIE_SAME_SITE`, `CSP_REPORT_URI`, `CSP_REPORT_ONLY`, `CORS_ALLOWED_ORIGINS`, `JWT_SECRET`, `SECURITY_AUDIT_RETENTION_DAYS` | operator | `crates/kernel/src/config.rs` | no | P8.1; P8.6 |
| Rate limits: `TROVATO_RATE_LIMIT_<BUCKET>[__<ROLE>]` | operator | `crates/kernel/src/middleware/rate_limit.rs` | no | P8.1 |
| Observability: `METRICS_TOKEN`, `HEALTH_TOKEN`, `SERVER_TIMING`, `QUERY_SLOW_THRESHOLD_MS`, `TRACING_EXPORT`, `OTEL_*`, `SYSTEM_LOG_*`, `RUST_LOG` | operator | `crates/kernel/src/config.rs` | no | P8.3 |
| Lifecycle: `MIGRATE_ON_START`, `SHUTDOWN_DRAIN_SECS`, `SHUTDOWN_TIMEOUT_SECS`, `UPDATE_CHECK`, `UPDATE_CHECK_ENDPOINT`, `UPDATE_CHECK_INTERVAL_SECS` | operator | `crates/kernel/src/config.rs` | no | P8.5 (`MIGRATE_ON_START`); `SHUTDOWN_*` and `UPDATE_CHECK*` not taught: the defaults suit Ritrovo, and P8.3's status report shows the update check's result |
| Caching and gathers: `CACHE_TTL`, `CACHE_TTL_*`, `GATHER_MAX_PAGE_SIZE`, `GATHER_ACCESS_MAX_SCAN` | operator | `crates/kernel/src/config.rs` | no | P8.2; P10 |
| i18n and tenancy: `LANGUAGE_NEGOTIATION_METHODS`, `TENANT_RESOLUTION_METHOD`, `TROVATO_PSEUDO_LOCALES` | operator | `crates/kernel/src/config.rs` | no | P7.2 |
