# Everything is an item

Status: design and part plan (BG11a). No code yet; each part in
[the part plan](#part-plan) becomes its own pull request. Until those parts
land, [Design-Content-Model.md](Design-Content-Model.md), the tutorial's
[part 6](../tutorial/part-06-community.md) and the
[migrator](drupal-migrator.md) describe the code as it is, and this document
describes the target.

Trovato promises that everything is an item and that any item type can carry
extra fields. The code drifted from that promise: comments, category tags and
the data kept about a user live in tables of their own with no fields, and a
form that is not an item form is code. Every feature that lands on one of
those separate systems is work that is thrown away when it moves. This
document moves comments, tags, form submissions and user profiles into the
item model, defines one generic field validation for every field of every
item type, and splits the build into ordered parts.

## Contents

1. [Principles](#principles)
2. [Where `main` stands](#where-main-stands)
3. [What is an item, what is config, what is neither](#what-is-an-item-what-is-config-what-is-neither)
4. [Item kinds](#item-kinds)
5. [Generic field validation](#generic-field-validation)
6. [Unique fields](#unique-fields)
7. [Maintained counts: the aggregate store](#maintained-counts-the-aggregate-store)
8. [Comments as items](#comments-as-items)
9. [Tags as items](#tags-as-items)
10. [Profiles as items](#profiles-as-items)
11. [Forms and submissions](#forms-and-submissions)
12. [Record types stay](#record-types-stay)
13. [Editable types](#editable-types)
14. [Access and privacy](#access-and-privacy)
15. [Performance at scale](#performance-at-scale)
16. [Plugin API compatibility](#plugin-api-compatibility)
17. [Upgrades](#upgrades)
18. [What we chose not to build](#what-we-chose-not-to-build)
19. [Constraints on later work](#constraints-on-later-work)
20. [Part plan](#part-plan)
21. [Where each requirement is answered](#where-each-requirement-is-answered)

## Principles

These bind this document and every part that builds it. They are also stated
for every contributor in [Design-Overview.md](Design-Overview.md#design-principles).

1. **Everything that is content is an item.** Comments, category tags, form
   submissions and user profiles become item types with fields, revisions,
   access, stages, search indexing and tenancy, with no parallel system.
   Definitions (content types, categories as containers, forms as
   definitions, roles, text formats) are config. Generated runtime state
   (sessions, tokens, logs, queues, caches) is neither. Credentials and
   secrets (password hash, email address, second factor secrets, recovery
   codes, tokens) stay in `users` and its sibling tables and are never copied
   into an item.
2. **Best in class.** For each decision, survey how the current releases of
   the leading systems solve it, name the best solution with a source, and
   choose it unless this document records why not.
3. **Every item query is fast at scale.** Design for 100,000,000 items per
   install, one post with 1,000,000 comments, a category with 1,000,000 tags
   and a form with 10,000,000 submissions. Keyset pagination only, maintained
   counts, an index for each hot query. Performance is never a reason to keep
   content out of the item model.
4. **Access applies on every read path:** gathers, search, feeds, sitemaps,
   the JSON API, MCP and the page cache.
5. **Never build or extend something the plan will throw away.**

### Systems surveyed

Each decision below has a short survey. The systems and the sources read:

- **Drupal 10 and 11**: Entity validation API, <https://www.drupal.org/docs/drupal-apis/entity-api/entity-validation-api>; constraints on fields, <https://www.drupal.org/docs/drupal-apis/entity-api/entity-validation-api/providing-a-custom-validation-constraint>; `UniqueFieldConstraint`, <https://api.drupal.org/api/drupal/core%21lib%21Drupal%21Core%21Validation%21Plugin%21Validation%21Constraint%21UniqueFieldConstraint.php/class/UniqueFieldConstraint/10>; content entities (comments, terms, users), <https://www.drupal.org/docs/drupal-apis/entity-api/content-entity>; Webform, <https://www.drupal.org/project/webform>; Profile, <https://www.drupal.org/project/profile>; Contact Storage, <https://www.drupal.org/project/contact_storage>; configuration management, <https://www.drupal.org/docs/configuration-management/managing-your-sites-configuration>
- **WordPress**: `wp_comments`, `wp_commentmeta`, `wp_termmeta`, `wp_usermeta` and the `comment_count` and term `count` columns (database description in the WordPress developer handbook); `register_meta`, <https://developer.wordpress.org/reference/functions/register_meta/>
- **Ghost**: members and tiers, <https://docs.ghost.org/members/>; native comments for members, flat tags, no custom fields
- **Wagtail**: form builder, <https://docs.wagtail.org/en/stable/reference/contrib/forms/index.html>
- **Strapi**: model attributes and their validations, <https://docs.strapi.io/cms/backend-customization/models>
- **Directus**: field validation and conditions (the data model documentation of the Directus app)
- **Payload**: fields, <https://payloadcms.com/docs/fields/overview>; field access, <https://payloadcms.com/docs/access-control/fields>; form builder plugin, <https://payloadcms.com/docs/plugins/form-builder>; nested docs plugin, <https://payloadcms.com/docs/plugins/nested-docs>
- **PostgreSQL**: partitioning, <https://www.postgresql.org/docs/current/ddl-partitioning.html>

Every decision's survey names the systems that answer it differently; the
table below gives every system's answer for every decision, so a system a
survey paragraph leaves out is accounted for. Where a system has no such
feature in core, the cell says so. Drupal's answer to each decision is in
that decision's survey paragraph.

| Decision | Ghost | Wagtail | Directus | Strapi | Payload | WordPress |
|---|---|---|---|---|---|---|
| Kinds | posts and pages share one `posts` table told apart by `type` | one page tree, each page type a model; snippets apart | a table per collection | a table per collection | a collection each | `post_type` on `wp_posts` |
| Validation | fixed schema, no site constraints | Django field validators and block validation, in code | required and a validation filter per field, and conditions | required, lengths, bounds in the schema | required, lengths, bounds, `validate` per field | none; REST schema for REST only |
| Unique | database unique on slugs and emails | Django `unique=True`, a database constraint | a unique index per field from the app | checked by query | a database index | none |
| Counts | counted on read | none in core | aggregate queries on read | counted on read | counted on read | columns per kind |
| Comments | members only, one level of replies | none in core | none in core | none in core | none in core | parent id, tree in memory |
| Tags | flat, fixed fields | `django-taggit`, flat | a related collection | a related collection | a collection with nested docs | terms with term meta |
| Profiles | members, fixed fields | the user model, extended in code | `directus_users` gains fields | the user model gains attributes | the users collection, field access | `wp_usermeta` |
| Forms | none in core | form pages, JSON submissions, CSV | none in core | none in core | a plugin: forms and submissions collections | none in core |
| Editable types | no custom types | models in code, migrations | schema in the database, editable; snapshots apply over it | editable in development only | schema in code | types in code |

The WordPress database description page and the Directus fields page refused
an automated fetch when this was written (403 and a 404 after a redirect), so
the facts taken from them are from their documented and widely used behaviour
and are marked as such where they decide something.

## Where `main` stands

Rechecked on `main` at `21912ea9` (2026-12-09). The brief's facts that changed
or were wrong are marked **changed**.

### Comments

- Table `comment` (`crates/kernel/migrations/20260214000001_create_comments.sql`):
  `id`, `item_id` (cascade), `parent_id` (cascade), `author_id`, `body`,
  `body_format`, `status`, `created`, `changed`, `depth`; later `tenant_id`
  (`20260330000007`), `subject` with an inline `char_length(subject) <= 255`
  check (`20261128000001`) and `tombstone` (`20261229000101`). Indexes on
  `item_id`, `parent_id`, `status`, `author_id`, `tenant_id`; none on
  `(item_id, status, created)`. No stage, no revisions, no fields.
- `item.comment_count` is kept by a trigger that adds one on every insert and
  removes one on every delete **whatever the status**, so pending and spam
  comments are counted. Nothing in the kernel reads it. **Changed**: the brief
  did not mention it.
- `depth` is set by a trigger; the thread order is a recursive CTE building a
  sort path per request (`Comment::list_for_item_ordered`), the whole thread
  is loaded and sliced in memory for the item page, and the API and admin page
  use `LIMIT`/`OFFSET`. No keyset pagination anywhere.
- `require_subject_or_body` and `SUBJECT_MAX_CHARS = 255` live in
  `crates/kernel/src/models/comment.rs` and are called from `Comment::update_in`,
  `import/comment.rs`, the new comment form and JSON path
  (`routes/comment.rs`, two places), the JSON `PUT`, the front end edit form and
  the admin moderation edit (`routes/admin.rs`). `SUBJECT_MAX_CHARS` also sets
  `maxlength` on three forms and backs `validate_subject`. MCP has no comment
  tools at all.
- **Changed**: almost everything is kernel code. `plugins/trovato_comments`
  declares six permissions, one menu entry and two migrations (a seeded admin
  gather and the `comment_moderator` role); the kernel mounts the comment
  routes, forms, templates and service only while the plugin is enabled.
- Taps: `tap_comment_insert` and `tap_comment_update` fire after commit with the
  whole serialized `Comment` (`id`, `item_id`, `parent_id`, `author_id`,
  `subject`, `body`, `body_format`, `status`, `created`, `changed`,
  `tombstone`, `depth`; no `tenant_id`); `tap_comment_delete` fires before the
  delete with the same payload; `tap_comment_access` gets
  `{comment_id, item_id, author_id, operation, user_id}`, Deny wins, then Grant,
  else the permission fallback. Import writes SQL and fires none of them.
- Status: 0 unpublished, 1 published, 2 pending, 3 spam. The trust ladder
  (`comment_trust_threshold`, default 3) and `skip comment approval` decide a
  new comment's status. `trovato_spam` queues the **body only** from
  `tap_comment_insert`, classifies it in its queue worker and writes `status`
  straight into the `comment` table through the plugin `db` interface
  (`db_tables = ["comment"]`), so its verdict fires no tap and purges no cache.
- **Changed**: form encoded comment posts (new, edit, delete, moderation) do go
  through `FormService::process` and `tap_form_validate`. JSON posts and the
  JSON `PUT` and `DELETE` do not.
- When this was written, search folded the published comments' subject and
  body into the host item's search vector at weight D (gone
  since part 11); feeds ignore comments; gathers may use `comment` as an admin only
  base table.
- Erasure (`services/user_erasure.rs`) turns an erased account's comments that
  have replies into tombstones and deletes the rest.

### Category tags

- `category` (machine name primary key, `hierarchy` 0 flat, 1 single parent,
  2 several parents, `owner_type`/`owner_id` for a plugin owned category,
  `tenant_id`), `category_tag` (`label`, `description`, `slug` unique per
  category when set, `weight`, `created`, `changed`, `tenant_id`) and
  `category_tag_hierarchy` (`tag_id`, `parent_id`, a NULL parent for a root,
  `tenant_id` with no index). No item to tag join table: a
  `CategoryReference` field stores a JSON array of tag ids in `item.fields`,
  and a filterable one is copied into `item.filter_values` and indexed with a
  GIN over its elements (`gather/field_sql.rs`).
- Gather has `has_tag`, `has_any_tag`, `has_all_tags` (containment) and
  `has_tag_or_descendants` (a recursive CTE). Tag pages are gather routes
  whose `tag_category` parameter resolves a slug. A built in record type,
  `category_term`, lists one category's tags in a gather.
- **Changed**: `tap_categories_term_insert`, `_update` and `_delete` are
  dispatched (B611a) from every tag writer, after the write commits, with
  a `TermEventData` (`id`, `category`, `label`, `description`, `slug`,
  `parent_ids`, `weight`, `tenant`) or, for a delete, the tag's id.
  `tap_vocabulary_owner_access` is dispatched to the owning plugin.
- **Changed**: stages are tags of the built in `stages` category, and
  `item.stage_id` (and the stage column of `url_alias`, `menu_link` and
  `tile`) references `category_tag(id)`. Categories are not stageable.
- `plugins/trovato_categories` holds four permissions, a menu entry and a
  seeded gather; the kernel holds the service, routes and admin pages.
- Tags carry no fields.

### Fields and validation

- `FieldType` (`crates/plugin-sdk/src/types.rs`, `#[non_exhaustive]`):
  `Text { max_length }`, `TextLong`, `Integer`, `Float`, `Boolean`,
  `RecordReference`, `File`, `Date`, `Email`, `Compound`, `Blocks`,
  `PageBuilder`, `CategoryReference`, `Link`, `List`, `Telephone`,
  `Plugin { kind }`. Link and List are on `main` (B302, #360).
- `FieldDefinition` has `field_name`, `field_type`, `label`, `required`,
  `cardinality`, `settings` (JSON) and `personal_data`, and is **not**
  `#[non_exhaustive]`; neither is `ContentTypeDefinition`, which in-tree
  plugins build as struct literals. A new struct field would break them, so
  every addition in this design goes into `settings` JSON or a new SDK
  function.
- Field definitions are `item_type.settings.fields`. `item_type` has **no**
  `tenant_id` (types are shared by every site until BG4l) and no kind flag.
- **Changed**: there is **no single save path**. `ItemService::create_inner`
  and `update_moderated_in` run the shared checks (`check_field_values`:
  cardinality, the shape of List, Link and Telephone values, category
  membership, plugin kind parts; plugin `tap_field_validate`), judging only
  changed fields. `required` is checked only by the HTML form submission
  builder and by `trovato import`; `Text.max_length` only as an HTML
  `maxlength` (and inside compound sections); Integer, Float, Email and Date
  shapes only by the form parser and the JSON shape check. Paths:

  | Path | Before the service | Through `ItemService` |
  |---|---|---|
  | Admin and item forms | submission builder: required, parsing, cardinality, compound, `tap_form_validate` | yes |
  | JSON API create and update | JSON shape, text format, cardinality, `tap_form_validate` as `json_item_{type}`; no required | yes |
  | MCP `item_create`, `item_update` | title and type only; `InvalidFieldValues` comes back as an internal error | yes |
  | Plugin `save-item` | create permission | yes |
  | `trovato import` | JSON shape, required, `check_imported_fields` | **no**, its own SQL |
  | Config import of items | `check_field_values` | **no**, `INSERT ... ON CONFLICT` |
  | `trovato generate`, stage publish, type change | none | no |

- **Changed**: no item update takes a row lock (`SELECT ... FOR UPDATE`).
- No unique index on any field value.

### Users and profiles

- `users` holds the account, including `display_name`, `timezone`,
  `language`, consent columns and `data` JSONB. `data` holds account state
  only: `pending_approval`, `pending_email` and `ai_budget_overrides`.
  Sibling tables hold passkeys, recovery codes, tokens, role assignments and
  per site membership; sessions are in Redis.
- **Changed**: no account fields or profile types on `main`. Unmerged work
  (`origin/jesse/b292-fields-on-accounts-and-profile-types-ite-wip`, B292)
  built account fields and profile types as their own config and tables,
  which is the parallel system this design removes; it is superseded, and the
  profile parts may reuse its screens and people directory.
- Mail opt out is `user_mail_preference(user_id, plugin, token, opted_out_at)`,
  read by the `mail.send-to-user` host call.

### Forms

- `FormService` (`crates/kernel/src/form/`) builds with a chained
  `tap_form_alter`, processes with CSRF, form state, the built in checks and
  `tap_form_validate`, and fires `tap_form_submit` after the caller saved.
  `form_state_cache` is the only form table.
- **Changed**: `trovato_contact` does not hand write HTML: it hands the
  kernel a JSON form through `ApiResponse::with_form` (B83b), mails the site
  contacts and stores nothing.
- **Changed**: `trovato_captcha` validates `cf-turnstile-response` in
  `tap_form_validate` but never renders it, and `FormService` drops values
  the form did not render, so it never refuses anything.

### Stages and tenancy

- Stage revisions (B441, `d018c0f3`, `43498e60`, `903762b0`) are on `main`: an
  edit of a Live item in a stage is a revision of the same item, pointed at by
  `stage_item_revision`. Comments are not staged.
- Per site rows carry `tenant_id` (`tenant_scope::PER_SITE_TABLES`), including
  `item`, `item_revision`, `comment`, `category`, `category_tag`,
  `category_tag_hierarchy`, `url_alias` and `redirect`.

### Documents that disagree with the code

- `Design-Content-Model.md` and the tutorial's part 6 describe comments and
  tags as they are; part 6 **no longer has** a "Why Comments Are Items"
  section (**changed**).
- `docs/alignment/drupal6-mapping.md` **was deleted** by B355d (**changed**);
  the migrator's design ([drupal-migrator.md](drupal-migrator.md)) reports
  fields on comments, tags and users as unmapped, which this design makes
  mappable.
- `docs/design/Overview.md` does not exist; the overview is
  [Design-Overview.md](Design-Overview.md) (**changed**).
- [kernel-minimality-audit.md](../kernel-minimality-audit.md) keeps the
  category service in the kernel as a gather dependency; that stays true.

## What is an item, what is config, what is neither

| Thing | Becomes | Why |
|---|---|---|
| Comment | item of a type of kind `comment` | content a person writes and others read |
| Category tag | item of a type of kind `tag` | content with a name, description and now fields |
| Form submission | item of a type of kind `form` | content a visitor writes, private by default |
| User profile | item of a type of kind `profile` | content a person writes about themself |
| Translation of an item | item of kind `translation`, attached to the item it translates: [translations-as-items.md](translations-as-items.md) | words a person writes, with their own history, drafts and review |
| Category (the container) | config, the `category` row | a definition |
| Form (the definition) | config: an item type of kind `form` | a definition |
| Stage | config: stays a row of the `stages` category | a definition every item row points at |
| Account, password hash, email, passkeys, recovery codes, tokens | `users` and its sibling tables | credentials, never copied into an item |
| `users.data` keys (pending approval, pending email, AI budget overrides) | stay in `users.data` | account state, not profile content |
| Sessions, form state, queues, logs, caches, mail outbox, unsubscribe tokens | stay where they are | generated runtime state |
| Pipeline data a plugin keeps (crawled articles, scores) | plugin record type | see [Record types stay](#record-types-stay) |

Stage rows are the one part of `category_tag` that does not move. Every item
row, alias, menu link and tile references a stage by its tag id, a stage is a
definition, and making stages items would make the item table point at
itself for its own visibility. After the tag move `category_tag` holds only
the `stages` category's rows; renaming it to a stage table is a rename, not a
model change, and is left out of this plan.

## Item kinds

**Survey.** Drupal keeps comments, terms, users and nodes as separate entity
types over one Field API, so a node listing never sees a comment
(content entities, cited above). WordPress puts menu items, attachments and
custom post types in `wp_posts` and tells listings apart by `post_type`
(and `exclude_from_search`, `publicly_queryable` flags on the registered
type). Payload, Strapi and Directus keep each collection in its own table.
Best: one storage with an explicit type flag that every listing reads, as
WordPress does, because it keeps one save path, one access rule and one
query engine, which separate tables per entity type do not; the WordPress
weakness, that each listing must remember the flag, is removed here by
applying it in one helper and testing every path.

**Decision.**

- `item_type.kind`, the name of a row of the global `item_kind` registry
  (`code`, `name`, `searchable`), a foreign key: seeded `content` (default), `comment`, `tag`,
  `form`, `profile`, and a new kind is one more row.
  A type's kind is set when it is created and cannot change once it has items.
- `item.kind`, a `SMALLINT NOT NULL` copy of the type's kind, so listings
  filter without joining `item_type` and partial indexes can be keyed on it.
  0 content, 1 comment, 2 tag, 3 form submission, 4 profile. A `BEFORE INSERT
  OR UPDATE OF type, kind` trigger sets it from `item_type.kind`, whatever the
  writer sent, so the writers that bypass `ItemService` (`trovato import`,
  config import, `trovato generate`) cannot store a submission as content;
  changing an item's type to a type of another kind is refused.
- One helper, `content::kind::listable_predicate()`, adds `kind = 0` to every
  listing that is not about a non-content kind: gathers (an optional
  `kinds` list on the query definition, default `["content"]`, additive JSON),
  the server search, the Pagefind export, feeds (they are gathers), the
  sitemap, `GET /api/v1/items` and `/items/{type}`, autocomplete, MCP
  `list_items`, `trovato://recent-items` and search, the front page, the
  admin content list, the dashboard panel and plugin `item-api`
  `query-items`. The predicate is the literal `item.kind = 0`, never a bound
  parameter, so a generic plan still proves the partial indexes. `item_search_vector` returns an
  empty vector for every kind but `content` and `comment` (comments, below).
- `GET /item/{id}` is content's address. For a comment, a tag or a profile it
  answers 301 to the kind's own URL (`/comment/{id}`, the tag's page,
  `/user/{id}`), but only when that page exists and the viewer may see the
  item. In every other case it answers 404, so the address never says that
  something is there: a submission, a media item, a tile and a menu link
  always do, whatever the viewer's permissions, and submissions are read on
  their admin screen only. `GET /api/v1/item/{id}` does the same, with a
  comment's 301 to its JSON resource, `/api/v1/comment/{id}`; it returns a
  media item to whoever may see it. The edit, delete and revision addresses
  under `/item/{id}` keep working for whoever may use them. `/item/{id}/latest`
  shows the current version itself when no draft is ahead, as there is no page
  to send the reader to.
- Until part 20 lands, non-content kinds are written on Live only: a save in
  a stage of a comment, tag or profile is refused, as comments and categories
  are not stageable today, so their moves keep today's behaviour exactly.
  Part 20 then makes tags, comments and profiles stageable through the same
  stage revisions as content (principle 1). Submissions are never staged: a
  visitor's submission is a record of what was sent, and it is written on
  Live whatever stage the visitor could read.
- What is a listing: a statement that says what "the site's content" is to a
  person or a feed. Each names content only, with the literal `kind = 0`. A
  statement that maintains, counts for maintenance or exports what is stored
  keeps every kind. [Every statement over `item`](#every-statement-over-item)
  lists them all.
- A test holds the helper to every path: one item of each kind, every
  listing of the access table in
  [Design-Content-Model.md](Design-Content-Model.md#the-sql-predicates) plus
  feeds and the admin list, each asserted to return the content item only.

### Every statement over `item`

Every statement of the kernel and the in tree plugins that reads or writes
`item` without naming the ids it is about, as of part 5b, by the function or
file it is in. "Listing" is content only; a new listing goes through
`content::kind::listable_predicate`.

| Statement | Listing | Why |
|---|---|---|
| Gathers, feeds and facets (`gather::query_builder`, `gather::gather_service`, `gather::facet`) | yes | the site's lists; a definition may name other `kinds`, and its facets follow it |
| `aggregate::tag_index` (the items under a tag) | yes | it feeds tag pages; the row is kept for content only, the rebuild walks every item |
| `Item::list_by_type`, `list_of_type`, `list_published`, `list_promoted`, `list_all`, `list_filtered`, `count_filtered`, `count_published`, `count_all`, `list_moderated`, `admin_page` | yes | the front page, `/api/v1/items`, `/api/v1/items/{type}`, MCP `list_items` and recent items, plugin `query-items`, the admin content and moderation lists |
| `Item::list_by_author`, `count_by_author` | yes | what an author wrote as content; no page calls them today (the dashboard's panel has its own statement, below) |
| `Item::find_referencing` | yes | "referenced by" on an item page |
| `search::mod` (count, page and candidate statements) | yes | the server search; the administrator's bypass names content too |
| `search::index_queue::enqueue_type`, `group_type_items`, and the triggers `item_search_index_queue_insert`, `_update` and `_delete` | yes | the static index holds content; the triggers fire for `kind = 0` alone |
| `cron::pagefind` | yes | the static index's documents |
| `routes::sitemap_items` | yes | the sitemap's chunks and their boundaries |
| `routes::admin_dashboard` (your content, its two counts) | yes | what the viewer wrote as content |
| `routes::admin_nav` (unpublished badge) | yes | it links to the admin content list |
| `routes::admin_reports` (missing alternative text in content) | yes | the report's section is about content; images are its other section |
| `routes::admin_audit` (whether a row links to an item's page) | yes | only content has a page |
| `middleware::not_found_log` | yes | an address under `/item/` resolves again only for content |
| `ItemService::title_prefix_candidates` | yes | autocomplete with no field of another kind behind it |
| `ItemService::reference_candidates` | no | autocomplete for a field that declares a target of another kind, cut to what the viewer may browse |
| `content::media` (library, `file_tags`, adoption), `access::files`, `access::sql` (media rule), `aggregate::media_uses`, `theme::uploads`, `routes::admin` and `admin_reports` (files without alternative text), `file::service` | no | about media: the library, a file's access, its uses |
| `content::comment_kind`, `models::comment`, `import::comment` | no | comments only, each with `kind = 1` |
| `menu::item_links`, `content::menu_link_kind`, `models::menu` (a menu in use) | no | menu links only, each with `kind = 7`; the items they lead to are named |
| `group::rules`, `group::service`, `group::flows`, `import::group`, `import::export` | no | who may do what in a group, its members and its export; group listings are gathers |
| `content::references`, `content::item_write`, `content::file_refs`, `aggregate::mod`, `gather::field_index` | no | reference rows, unique claims, counts and field indexes are kept for every kind |
| `Item::expired_ids`, `expired_revisions` | no | retention: every kind ages out |
| `Item::list_owned_by` | no | cancelling an account handles all the account holds, comments apart; its menu links are the site's and stay |
| `services::user_erasure`, `services::anonymous_release` | no | erasure reaches everything a person wrote; menu links are the site's and stay |
| `services::data_export`, `routes::user_data_export` | no | a personal data export holds every kind the person wrote |
| `user_erasure` (the delete account preview) | no | it counts what will be deleted |
| `services::domain_rewrite` | no | an old host name is rewritten wherever it is stored |
| `cron::tasks` (accessibility backfill) | no | it fills a count for every item; the report filters |
| `Item::keyset_page` (`trovato item`), `count_by_type`, `models::language`, `models::stage`, `stage::mod` | no | operator work, and "is anything of this still here" before a delete |
| `stage::execute`, `stage::service`, `stage::status`, `stage::undo`, `stage::review` | no | a publish moves what the stage holds; only content can be in one |
| `config_storage::direct`, `config_storage::site`, `services::tenant_service`, `services::user`, `generate`, `import::item`, `import::book` | no | copying, exporting and loading a site; whether an account may go |
| `host::db` (embeddings) | no | a row is written for the item named |
| `trovato_series` | yes | its items are of the type `blog`, which is content |
| `trovato_book` | no | pages the book's own table names, each decided by `visible-items` |
| `trovato_scheduled_publishing` | no | an item with a due date is published whatever its kind; it hears of media |
| `trovato_doc_ingest` | no | the items of one type its administrator mapped |

A statement that names the ids it is about (`WHERE id = $1`, `id = ANY($1)`)
is a load, not a listing, and stays unfiltered.

## Generic field validation

**Survey.** Drupal validates entities through constraints attached to fields
and entity types, run by the entity rather than the form, so REST, forms and
migrations share them (Entity validation API, cited above); a site can add
constraints per field, and `UniqueField` checks by query. WordPress has no
field constraints: `register_meta` takes a `sanitize_callback` and REST schema
validation applies to REST only. Strapi declares `required`, `minLength`,
`maxLength`, `min`, `max` and `unique` per attribute in the model schema and
enforces them in its document service for every caller. Payload declares
`required`, `minLength`, `maxLength`, `min`, `max`, `unique` and a `validate`
function per field, run on every operation of the local API, and conditions
for the admin only. Directus sets required and a validation filter per field
and conditions that make a field required or hidden from other values (from
its documented behaviour). Best: declarative constraints on the field, stored
with the schema, enforced by the data layer for every caller, with
cross field rules (Directus conditions, Drupal entity level constraints). That
is what this design takes, with one difference from all of them: uniqueness is
enforced by the database, not by a query that a concurrent write can race.

### The constraints

Set per field, on every field of every item type, in the field UI and in
config. Stored in the field's `settings.constraints` (JSON, so existing
config and plugin struct literals keep working); `required` stays the
existing `FieldDefinition.required`.

| Constraint | Applies to | Meaning |
|---|---|---|
| `required` | every kind of field | a value is present and not empty (an empty string, empty array or a `TextLong` whose `value` is blank is empty) |
| `min_length`, `max_length` | `Text`, `TextLong` (the text, not the markup), `Email`, `Link` (the URI), `Telephone` | Unicode scalar count, after trimming |
| `min`, `max` | `Integer`, `Float`, `Date` (ISO date or date time compared as dates) | inclusive bounds |
| `pattern` | `Text`, `Email`, `Telephone`, `Link` | a regular expression of the `regex` crate, anchored, size limited (compiled once per type load; a pattern over 1 KB or that fails to compile is refused when the field is saved) |
| `allowed_values` | `Text`, `Integer`, `List` (already) | the value is one of a list |
| `unique` | `Text`, `Email`, `Integer`, `Link`, `Telephone`, `Date` | see [Unique fields](#unique-fields) |

`Text { max_length }` in `FieldType` is read as the default `max_length`.

### Rules across fields

Stored on the type, in `item_type.settings.rules`, a list:

| Rule | Shape | Meaning |
|---|---|---|
| at least one | `{"at_least_one": ["title", "body"]}` | at least one named field is not empty |
| comparison | `{"compare": {"left": "cfp_closes", "op": "lt", "right": "event_ends"}}` | `lt`, `le`, `gt`, `ge`, `eq`, `ne` between two fields of the same item, of the same comparable kind (numbers, dates, text); skipped when either side is empty, so pair it with `required` when both must exist |
| required when | `{"required_when": {"field": "other_detail", "when": {"field": "topic", "equals": "other"}}}` or `"when": {"field": "company", "not_empty": true}` | `field` is required when the condition holds |

`title` may be named in every rule and gets `required`, `min_length`,
`max_length` and `pattern` like a field; its column caps it at 255.

`required_when` and the existing `visible_when` agree: a field whose
`visible_when` is false keeps its stored value and skips its required check
(as today), and a `required_when` naming a hidden field is refused when the
type is saved, so a form never demands a field it does not show.

A plugin declares rules through new SDK builder functions
(`FieldDefinition::min_length(n)`, `max_length`, `min`, `max`, `pattern`,
`unique`, and `FieldDefinition::rule(Rule)`, which anchors a type rule on the
field's `settings.rules`); `ContentTypeDefinition` gains no field. The type
registry lifts field anchored rules into the type's rules. These are
additions to `trovato-sdk`.

### One enforcement point

`content::constraints::check(def, stored, input) -> Result<(), Vec<FieldError>>`
is the only place the constraints and rules are judged, and
`content::item_checks::check_item` is the only function that calls it with
the existing shape, cardinality, category, page builder, file reference and
plugin kind checks. Every write path calls `check_item`:

- `ItemService::create_inner` and `update_moderated_in` (forms, the JSON API,
  MCP, plugin `save-item`, comments, tags, profiles, submissions);
- `trovato import` and config import of items, which keep their own SQL
  for speed but call `check_item` on each row first (they already call
  `check_imported_fields` and `check_field_values`; those become
  `check_item`);
- stage publish does not re-judge: what it applies was judged when saved.

The side effects that must stay true whatever writes a row (unique claims,
aggregate deltas, the tag parent edges) live in one function,
`content::item_write::apply_row_effects(tx, old, new)`, called in the write
transaction by `ItemService`, `trovato import`, config import, stage publish
(`stage/execute.rs`, which moves rows and applies revisions with its own SQL)
and `trovato generate`. A writer that skips it is a bug the unique and
aggregate parts' tests catch, because each of them writes through every one of
these paths.

The submission builder and the JSON shape check keep parsing (a posted
string becomes a number) and stop judging: the form's own `required` check is
removed and the form shows the errors `check_item` returns. The HTML
`maxlength`, `min`, `max`, `pattern` and `required` attributes are printed
from the same constraints so the browser can say it first.

**What is judged.** On create, everything. On update, a constraint is judged
when the write changes a field it names; a rule when the write changes any
field it names. That is the existing rule ("a field a write leaves as it was is
not judged again") extended to the new checks, so an item saved before a field
became required stays editable, and it is why a rule names its fields.

**Under the row lock.** An update takes `SELECT ... FOR UPDATE` on the item
row inside the write transaction, merges the input over the locked row (not
the cached copy it loaded earlier) and runs the kernel's constraints and rules
again before writing. Two concurrent saves, one clearing `title` and one
clearing `body` of a comment, can then not both pass "at least one of
`title`, `body`": the second sees the first's result. The first check, before
the transaction, gives the fast answer to forms; the second is the guarantee.
Only the kernel's constraints and rules run under the lock: they are pure
functions of the merged values, so the lock is held for microseconds of CPU.
Plugin `tap_field_validate` judges a field's own value, not the locked state,
and runs once, before the transaction; a plugin kind field whose stored value
changed between the two reads is judged against its posted value, which is
what is written.

**One message path.** A failure is `ItemError::InvalidFieldValues(Vec<FieldError>)`
with `FieldError { field, code, message }`, `code` one of `required`,
`min_length`, `max_length`, `min`, `max`, `pattern`, `allowed_values`,
`unique`, `at_least_one`, `compare`, `required_when`, `cardinality`, `shape`.
The message is built in one function per code from the field labels, through
the translation layer. Forms show it next to the field (or above the form
for a rule), the JSON API answers 422 with the list, MCP answers a tool error
with the list (today it answers an internal error), plugin `save-item`
answers `ERR_ITEM_INVALID_FIELDS`, import reports the row and the list. No new
error code is needed. The SDK's `save_item` returns only the code
(`Result<Option<Item>, i32>`), so a plugin could not read the list: part 1
adds, as an addition, the host writing the list as JSON into the call's
output buffer when it answers `ERR_ITEM_INVALID_FIELDS`, and a new SDK
function `save_item_checked` returning `Result<Option<Item>, SaveError>` with
`SaveError { code, errors: Vec<FieldError> }`; `save_item` is unchanged.

**Plugin field kinds** compose: `tap_field_validate` runs inside
`check_item` after the kernel's constraints, for the same changed fields, and
its refusals join the same list. A plugin kind may declare which constraints
it accepts (`required` and `unique` always; others only if its kind says its
value has a text or number part), checked when a field is saved.

### Comments under the generic rules

The default comment type is `comment`, `has_title` with the label "Subject",
not required, and a `TextLong` field `body`:

- `require_subject_or_body` becomes the type rule
  `{"at_least_one": ["title", "body"]}`;
- `SUBJECT_MAX_CHARS = 255` becomes `max_length: 255` on `title` (and the
  column caps it);
- `normalize_subject` (trim, empty to none) becomes the generic trimming that
  every `Text` and title value gets before the checks.

The comment move part deletes `require_subject_or_body`, `NoSubjectOrBody`,
`SUBJECT_MAX_CHARS`, `subject_too_long` and `validate_subject` and all their
callers in `routes/comment.rs`, `routes/admin.rs` and `import/comment.rs`, and
rewrites `crates/kernel/tests/comment_subject_or_body_test.rs` to assert the
same outcomes through the form, the JSON API, import and plugin `save-item`.
A site can then set a minimum body length, require the subject, or add a field
to its comments from the field UI.

## Unique fields

**Survey.** Drupal's `UniqueField` constraint runs a query before save, so two
concurrent saves can both pass. Strapi's `unique` is checked by a query in its
document service, with the same race. Payload's `unique: true` creates a
database unique index on the field. WordPress has none. Best: a database
constraint, as Payload does, so the guarantee holds under concurrency and for
every writer.

**Decision.** A claims table, not one expression index per field:

```sql
CREATE TABLE item_unique (
    tenant_id  UUID        NOT NULL,
    item_type  VARCHAR(32) NOT NULL,
    field      VARCHAR(64) NOT NULL,
    value_key  TEXT        NOT NULL,
    item_id    UUID        NOT NULL REFERENCES item(id) ON DELETE CASCADE,
    stage_id   UUID,       -- the stage the claim was made in, NULL for Live
    PRIMARY KEY (tenant_id, item_type, field, value_key)
);
CREATE INDEX item_unique_item ON item_unique (item_id);
```

- Scoped per item type and per site by the key. `value_key` is the
  normalized value: trimmed, Unicode NFC, lower cased for `Email` (and for
  `Text` when the field's `unique` says `case_insensitive`), the canonical
  form for numbers, dates, links (`content::field_value` already
  canonicalizes) and telephones (`e164`). The stored key is `v:` and the
  normalized value when that is at most 256 bytes, otherwise `h:` and the
  SHA-256 hex of it; the two prefixes are disjoint, so a short value that
  happens to read like a digest can never equal a long value's key. Each
  value of a multi value field is a row.
- Written in the item write transaction: an insert of the new keys
  (`INSERT ... ON CONFLICT DO NOTHING RETURNING`), a delete of keys the item
  no longer holds. A conflict is the `unique` field error naming the field;
  the transaction rolls back. The database decides, so two concurrent
  creates of the same value give one item and one `unique` error.
- Why not a unique expression index per field: it needs DDL on a
  100,000,000 row table each time a site ticks "unique", a failed concurrent
  build leaves an invalid index, a duplicate in existing data fails the build
  with no list of the offenders, and a multi value field cannot be expressed.
  The claims table costs one small row per unique value, only for unique
  fields.
- Turning `unique` on for a field with data queues a batched backfill
  (1,000 rows per transaction, the upgrade rule's size) that claims every
  value; the field's page says it is being checked until it finishes, and the
  definition says `unique` only then. Saves are judged meanwhile against the
  claims already written: a value the walk has not reached is not looked for,
  which a save could only do by reading every item, and is found by the walk.
  Duplicates found are listed on the field's page
  and leave the field not unique until resolved. Turning it off deletes the
  claims.
- Stages: a claim row carries the `stage_id` it was made in (NULL for Live;
  not part of the key). An item's held keys are the union of its Live values
  and the values of each of its open stage revisions, and a write releases
  only the keys no longer held by any of them, so a Live edit never drops a
  stage revision's claim. A new item in a stage claims its values when saved,
  so Live cannot take them meanwhile; a publish moves the stage's claims to
  Live and releases the keys the published values dropped; a discard
  releases the stage's claims that nothing else holds. Strict by design: the
  publish can never fail on uniqueness. A multi value field's repeated value
  is one key.
- **What the later upsert relies on.** A later additive `item-api` host call
  (`upsert-item-by(type, field, value, item)`, for importers and feed
  aggregators) does, in one transaction: take
  `pg_advisory_xact_lock` on a 64 bit hash of
  `(tenant_id, type, field, value_key)`, which serializes every upsert of that
  key (a hash collision only serializes two unrelated keys, never merges
  them); read `SELECT item_id FROM item_unique WHERE <primary key>`; if a row
  is found, update that item through `ItemService`; if not, create the item
  through `ItemService`, whose `apply_row_effects` inserts the claim with the
  new item's id, so no claim row ever exists without its item and the foreign
  key holds. A plain save racing the upsert without the advisory lock loses
  at the primary key and gets the `unique` error; the upsert then sees the
  winner's claim on retry. The primary key above is the whole of what it
  needs; no schema change follows. It can be built as soon as the
  unique part lands, before any of the moves.

## Maintained counts: the aggregate store

**Survey.** WordPress keeps `comment_count` on `wp_posts` and `count` on
`wp_term_taxonomy`, one column per kind, updated by PHP and recountable.
Drupal keeps comment statistics in `comment_entity_statistics`, one row per
host entity and comment field. Ghost and Payload count on read. Best: a
maintained count updated in the same transaction as the write, with a
recount for repair; one generic store rather than a column per kind, because
every kind here needs a count and none should add a column to `item`.

**Decision.** One table, created by this plan's aggregate part unless a
separate kernel aggregates part lands first, in which case that part creates
it in this exact shape and this plan's part only adds its rows:

```sql
CREATE TABLE item_aggregate (
    name   TEXT   NOT NULL,   -- e.g. 'comments', 'submissions', 'tagged'
    key    TEXT   NOT NULL,   -- what is counted: an item or tag id, a form type name
    scope  TEXT   NOT NULL,   -- the access scope the count is for
    value  BIGINT NOT NULL,
    PRIMARY KEY (name, key, scope)
);
```

- Maintained by delta inside the item write transaction
  (`INSERT ... ON CONFLICT (name, key, scope) DO UPDATE SET value =
  item_aggregate.value + EXCLUDED.value`), from one function,
  `aggregate::apply(tx, deltas)`, called from `apply_row_effects` (above) with
  the deltas each kind computes from the old and new row, so every writer,
  stage publish and the importers included, moves the counts. Never a
  trigger, so the deltas stay in Rust next to the kind code.
- Every key names a per site thing. A key whose subject is shared by every
  site (a form type, until BG4l makes types per site) is written
  `<tenant_id>:<name>`, so site A's submissions never count toward site B's
  total or limit.
- One row set per access scope: a count is kept for each scope a reader may
  be in, never filtered at read time. For comments: `public` (published
  comments whose ancestors are all published, what a visitor sees of a host
  the visitor may view) and `all` (every status, what a moderator sees). For
  tags: `published` (published Live content items holding the tag). For
  submissions: `retained` (submissions not yet deleted or swept).
- A count is shown to a reader only when the reader's access to the counted
  rows is exactly the scope's. `tagged` cannot be, because group rules,
  per type view permissions and `tap_item_access` hide some published items
  from some readers; it is therefore shown only to holders of
  `administer categories` and the bypass, and used for sorting tags by use.
  A public tag page shows no total: it pages by cursor with "next" and
  "previous", so it never reveals that hidden items exist.
- `trovato aggregates rebuild [name]` walks the keys by keyset and, for each
  key in its own short transaction, first locks the aggregate row
  (`INSERT ... ON CONFLICT DO NOTHING`, then `SELECT ... FOR UPDATE`), then
  counts the source, then writes the count. A writer's delta needs the same
  row lock, so a writer that committed before the lock is in the count, one
  that holds the lock is waited for (the count statement then starts after its
  commit), and one that comes after applies its delta to the recounted value:
  no committed delta is lost and none is counted twice. It runs online, for
  repair and after a migration.
- Contention: every new comment on one post updates one row and holds its
  lock until the transaction commits; the same lock serializes thread key
  allocation (below). Measured (BG11p8,
  `the_lock_cost_of_twenty_concurrent_comments`: 20 comments posted at once on
  one host, five times over, three runs; a debug build beside PostgreSQL 17 in a
  container on one shared 32 core machine): the lock is held for a median of 6
  to 10 ms (95th percentile 15 to 30 ms, greatest 37 ms), and a comment waits a
  median of 65 to 116 ms for it (95th 200 to 346 ms, greatest 486 ms), which is
  its place in a queue of 20. The hold is the insert of the item, its revision
  and its index rows, and the commit. Comments on different hosts do not wait
  for each other. A change of status and a delete hold the lock longer, because
  they read every key under the one comment to count those a visitor sees:
  hiding a comment took about 60 ms with 20,000 replies and 430 ms with
  200,000, and deleting one with 9,998 replies, just under the queue's limit,
  1.1 s. An erasure holds the lock of every item the account commented on until
  it commits, and counts each of them again once.
- `item.comment_count` and its trigger are dropped by the comment move; it
  counted spam and pending and nothing read it. `group_stats` and
  `item_counter` (view statistics) are left alone: they are not counts of
  items by access scope.

## Comments as items

**Survey.** Drupal comments are fieldable content entities of a comment
type, attached to a host through a comment field, threaded by a `thread`
string (a materialized path of base 36 segments) so one indexed range read
returns a thread in order, with counts in `comment_entity_statistics`.
WordPress stores `comment_parent` only and builds the tree in PHP after
loading every comment of a post (with `wp_commentmeta` for extra values),
which is why large threads are paginated by top level comment and are
slow. Ghost has members only native comments with replies one level deep.
Wagtail, Strapi, Directus and Payload have no comments in core. Best:
the materialized path thread key, because it is the only one here that
reads a page of a million comment thread from an index in order.

### Shape

- A comment is an item of a type of kind `comment`. The default type is
  `comment` (title "Subject", `body`); a site may add comment types with
  their own fields, and each content type names the comment type its items
  use in `settings.comment_type` (default `comment`), beside the existing
  `comment_*` settings.
- Two new columns on `item`, both NULL for every other kind:
  - `host_id UUID REFERENCES item(id) ON DELETE CASCADE`: the item the
    comment is on. A real column because every hot comment query starts
    from it, and deleting the host must delete its thread.
  - `thread TEXT COLLATE "C"`: the thread key, one segment per level joined
    by `.`; a segment is a length digit and a base 36 number (the scheme the
    Drupal thread column uses), so `1a` < `1a.10` < `1a.11` < `1b`. A
    parent's key is a prefix of its descendants', so a subtree is one range.
- The parent comment is a reference field `parent` (a `RecordReference` to
  the comment type, cardinality 1, not editable after create); the thread
  key carries the structure, the field carries it for the API and for
  revisions. `depth` is the number of segments less one, computed, not
  stored.
- Deleting a comment deletes its whole subtree, as the `parent_id` cascade
  does today: in the delete transaction, under the host's `comments`
  aggregate row lock (which a concurrent reply also needs, so no reply can be
  added to the subtree meanwhile), `ItemService` deletes every comment item
  with `host_id = $1 AND thread >= $key AND thread < $key || '/'` (`/` sorts
  right after `.`), applies the count deltas for every deleted row by status,
  and fires `tap_comment_delete` for the comment itself only, as the cascade
  does today. A subtree larger than 10,000 comments is deleted in batches by
  the queue after the root is removed and its subtree hidden, so one request
  never deletes a million rows.
- Allocation: a new top level comment takes the next segment after the
  host's greatest root key, a reply the next after its parent's greatest
  child key. Both are read under the lock of the host's `comments`
  aggregate row, which the insert updates anyway, so two concurrent replies
  cannot get one key.
- Status keeps its four values in `item.status` for kind `comment`: 0
  unpublished, 1 published, 2 pending, 3 spam. A check constraint allows 2
  and 3 for kind 1 only. Every reader that treats `status = 1` as visible
  stays right; the comment items part greps every `status` reader of `item`
  for one that treats anything but 0 as published, and a test feeds a spam
  comment to each listing.
- The trust ladder, the default status and `skip comment approval` decide
  the status of a new comment item in the comment kind's create hook inside
  `ItemService`, exactly as `CommentStatus::for_new_comment` does today.
- `tombstone` becomes a Boolean system field of the comment type, not shown
  on forms; erasure writes it through `ItemService` and deletes the
  comment's earlier revisions (below).

### Reading a thread

- Oldest first: `WHERE host_id = $1 AND kind = 1 AND thread > $cursor ORDER BY
  thread LIMIT $n`, the cursor the last key shown. Newest first: the cursor is
  a pair, the current root and the last key shown inside it; a page reads the
  rest of the current root's subtree by range from that key with
  `LIMIT` the page's remaining budget, then the next roots by `thread DESC`,
  each subtree read with the remaining budget, and stops when `$n` rows are
  read. The page never reads more than `$n` comment rows plus one root key per
  root it starts, whatever a subtree's size, and the next page resumes inside
  the subtree it stopped in. Flat: by `(created, id)` on the same partial
  index family.
- A published reply under an unpublished parent stays hidden, as today: the
  keys of a comment's ancestors are the prefixes of its own, so the page looks
  up the prefixes of its rows that are not on the page (`thread = ANY($2)`, one
  key per level) and drops every row with an ancestor that is not published,
  or not there. A page that starts inside a hidden subtree therefore still
  hides it, in every order. In thread order the read then goes on past the
  whole hidden subtree by moving its cursor there. The statement itself leaves
  out what is not published (`status = 1`), so comments held back by the
  thousand are filtered by the database and none is sent. One read is returned
  short after ten rounds, with its cursor; the item page and the API read on
  until their page is full.
- The item page shows a page of the thread by cursor (`?after=<key>`);
  `/comment/{id}` keeps redirecting to the page holding the comment, now by
  cursor. `?page=N` links from before the move still work for
  `N <= 200`: the Nth page's first key is found by an index only scan of at
  most `200 × per page` keys (10,000 at the default 50), and the link answers
  301 to the cursor URL; a larger `N` answers 301 to the thread's first page.
  The bound is a constant, so a crawler replaying old links cannot make a
  request read a whole thread.

### Writing

- Every comment write goes through `ItemService` with kind `comment`: the
  host must exist, be viewable by the writer and have comments open; the
  parent, when given, must be a comment of the same host. The generic checks
  replace the hardcoded ones. The form, the JSON API, import, the admin
  moderation actions and `trovato_spam` all reach the same function.
- `CommentService` remains as a thin facade over `ItemService` for the
  routes, so the route code changes little; its model SQL on `comment` goes.
- Comment forms are built by `FormBuilder` from the comment type, so a
  comment's extra fields render, save and validate like any item's, and the
  form id stays `comment_form` (and `comment_edit`, `comment_delete`) so
  `tap_form_alter` and `tap_form_validate` handlers keep matching.
- The JSON API comment `POST`, `PUT` and `DELETE` run `tap_form_validate`
  with the same form ids, as the JSON item API does with `json_item_{type}`,
  closing today's gap.
- `trovato_spam` stops writing `comment` through `db`: its verdict is an
  `item-api` `save-item` of the status as the background principal
  (`item_background`), so the verdict fires `tap_comment_update`, purges the
  host's cache and moves the counts. It also classifies the subject and the
  fields the comment type marks for it, not the body alone.

### Search

An item's search vector holds its own words alone. Each comment item has an entry of its
own in `search_vector`, and a comment write writes that one row: it neither locks nor
rewrites the host's. Before, every comment write rebuilt the host's vector over the whole
thread, which grew with the thread, and a `tsvector` cannot exceed 1 MB: a thread
whose words came to more took no comment any more.

**What an entry holds**: what every reader of the comment may see, all at weight D. The
title, the body and the added `Text`, `TextLong`, `List` and `Link` fields; no field limited
to roles, no link to an item (neither id nor text), no value of a field the type does
not have, nothing of a tombstone. It is empty unless the comment is published and every
comment above it is. A field that an enabled plugin may guard is in the entry, and a
search for a viewer that plugin hides it from reads the words of the comment without it.

**The query** (`crates/kernel/src/search/entries.rs`) goes word by word, not comment by
comment. A single `tsquery` asked of the host or of one comment would miss a post that says
one word and is answered with the other. So every piece of what was typed is asked of the
host and of its comments together:

- a word (as a prefix) is there when the host or any visible comment has it;
- a quoted phrase is whole in one entry, the host's or one comment's;
- an excluded word or phrase removes the post when the host or any visible comment
  has it;
- `or` divides what was typed into groups, `(a and b) or c`, and a post is found by any;
- a piece of stop words alone asks nothing.

```sql
-- shape only: $1 is the texts of the pieces, each once, and all that are wanted
WITH found AS MATERIALIZED (
  SELECT id, type, <rank>, <the viewer's SearchVisibility> AS shown FROM item
  WHERE kind = 0 AND (id, <its comments are searched>) IN (
    SELECT h, with_comments FROM (
      SELECT h, bit_or(own) AS own, bit_or(said) AS said FROM (
        SELECT id AS h, <a bit for each piece it has> AS own, 0 AS said
        FROM item WHERE kind = 0 AND search_vector @@ <any wanted>
        UNION ALL
        SELECT host_id, 0, <a bit for each piece it has>
        FROM item WHERE kind = 1 AND status = 1 AND search_vector @@ <any wanted>
      ) rows GROUP BY h) f, (VALUES (TRUE), (FALSE)) v(with_comments)
    WHERE <own, or own | said if with_comments, holds every piece of a group>))
SELECT <the total>, <the types>, <the page> FROM found
```

The posts and the comments are read once each, however many words are typed and however
often one is repeated. The first form of this part asked a subquery for each word: the planner
guessed 200 rows for each, and the same common word typed five times took a minute.
The total, the types to choose from, the page and the posts a plugin may decide are all
of the one set that was found.

An excluded piece is looked for after that: in the comments of each post while the posts found are
2,000 or fewer, else by the index in every comment. Which of the two it is, the database
knows when it has counted them, and it does not begin the other.

**Limits.** A search takes 32 different words and phrases. One with more is refused with a
sentence that says so (400), not made without some of them. A statement of a search may
take 10 seconds, as a gather's may, and is given up then with a page that says so (503):
it holds one of the few connections every page waits for. Words too common to be indexed
ask for nothing and do not count. The chat is not refused: it asks with the first 32 words
of a long question. The time of a search grows with the number of comments that hold its
words, so on a site with several million comments a very short or very common word can reach the 10
seconds, and the person gets the message in place of results.

Each side has a partial GIN index (`idx_item_words`, `idx_item_comment_words`). The host
goes through the same `SearchVisibility` as in every search, in the page and the total
alike, so a comment never surfaces a host its viewer may not see, and is never a result
of its own. Whether comments count is asked of the host as it is: the switch
`search.comments`, a comment mode that is hidden on the item or its type, and a type left out
of search take effect at once and rewrite no comment.

**The order.** A post that holds every searched word itself comes before one that needs its
comments. Then the rank: that of the post's own words, and at least that of one word at
weight D, times the type's boost. Then the newer post. It depends on no page, so the
pages agree.

**Hiding** is immediate. A comment that is unpublished, marked as spam or published again has the
entries under it made again in the same transaction, up to 10,000. Above that the thread
is written down in `comment_search_pending`, whose replies no search reads, and cron makes their
entries in batches (`CronService::drain_comment_entries`).

**A comment type that changes** says something else of its comments: a field is limited, goes,
or has other labels. The save writes no comment, however many there are. The
database notes the type and the fields in `comment_search_fields` (the trigger
`comment_type_changed`), whoever writes the type, a server of the release before too, and from its commit on a search reads the
words of a comment that holds one of those fields from the fields themselves, by what the
type says now. Cron makes the entries again in batches of 1,000 comments, for up to a
minute in each run, and then removes the note. What
becomes visible is found once its entry is made; what is hidden is not found from the
commit on. A comment that is being written while the type changes is waited for (the lock
`comment_type_held` takes), so each entry is either noted or written by the new type. Cron
waits for the same before it begins, because a server of the release before does not.

**The chat** leaves out what ranks below `rag_min_score`, but for a post of which a comment
says a word asked for: that is worth little in a rank, whatever the comment says.

A gather with a full text filter asks the same question, so a listing of posts
finds one by its comments, and a listing of comments each by its own entry.

**What it costs**, measured on a laptop that was busy with other work, with 100,000 posts and
1,000,000 comments. The median of seven requests, in milliseconds, with the part before
and after it; the results and totals are the same in both:

| Search | Posts found | Before | After |
| --- | --- | --- | --- |
| a rare word | 6 | 65 | 64 |
| a word that a tenth of the comments hold | 61,313 | 508 | 1,175 |
| two such words | 37,550 | 420 | 1,221 |
| a rare word and a common one | 3 | 94 | 506 |
| a common word without another | 23,763 | 356 | 1,250 |
| a rare word without a common one | 3 | 43 | 30 |
| either of two words | 61,316 | 560 | 827 |
| a phrase | 8,652 | 923 | 195 |
| the same common word five times | 61,313 | 558 | 1,180 |
| five short beginnings of words | 100,000 | 3,305 | 3,718 |
| twenty of them | 91,824 | 4,071 | 6,157 |

A search reads every comment that holds a word once, where the release before read one row
for a post with all its comments. Making one comment write cheap is paid for here. The
database does not compile the statement (`jit`): it guesses a cost high enough to, and
compiling took longer than finding a rare word many times over. A field that a plugin hides
costs something only for the comments that hold a value in it, whose words are made
again for that viewer: about 3.5 to 5.5 seconds for the 89,883 comments that hold the common word. The same
holds for the fields of a changed type until cron has passed. The save of such a type took
64 ms with a million comments, and the longest wait of a comment posted beside it was 0.3
seconds. The pass takes half a second for 1,000 comments, so about twelve minutes of work
for a million, spread over runs of up to a minute each. The write itself (a new comment, in milliseconds):

| Comments on the post | Before | After |
| --- | --- | --- |
| 10 | 2 | 1 |
| 1,000 | 37 | 1 |
| 100,000 | 2,668 | 1 |

## Tags as items

**Survey.** Drupal terms are fieldable content entities whose bundle is the
vocabulary, with parents in a multi value `parent` base field
(`taxonomy_term__parent`), so a term can have several parents. WordPress keeps
`wp_terms`, `wp_term_taxonomy` (with `parent` and a maintained `count`) and
`wp_termmeta` for extra values, a tree only. Payload's nested docs plugin adds
a `parent` field and stored `breadcrumbs` to any collection. Strapi and
Directus model tags as an ordinary collection with a relation. Ghost has flat
tags with a few fixed fields. Best: tags as ordinary content with fields and
a parent reference field (Drupal, Payload), with an edge table for a graph of
several parents, because the recursive descendant filter needs an indexed
parent lookup that a JSON array cannot give.

### Shape

- A tag is an item of a type of kind `tag`. The default type is `tag`
  (title the label, `TextLong` `description`, `Integer` `weight`, `Text`
  `slug`); a site may add tag types with fields, and each category names its
  tag type (`category.tag_type`, default `tag`). The category stays config,
  with its `hierarchy` and owner.
- One new column, `item.category_id VARCHAR(32) REFERENCES category(id)`,
  NULL for every other kind: every tag query starts from the category, and
  the slug is unique per category.
- Parents: a `parent` reference field to tags of the same category (the
  type's field takes any number; the category's `hierarchy` refuses a second
  parent when it is 1, and any parent when it is 0), and a new table,
  `item_tag_parent(tag_id, parent_id, tenant_id)` with an index on
  `parent_id`, written in the same transaction from the field by
  `apply_row_effects` for every writer of a tag row, as the field index is
  written from `filter_values`. It is an index of the field, not a second
  source of truth: it can be recomputed from the fields, though no command
  rebuilds it yet. Part 13 moved
  the rows of `category_tag_hierarchy` into it and dropped that table, leaving
  a view of that name over it.
- The slug stays unique per category: a unique partial index on
  `(category_id, tenant_id, (COALESCE(fields->'slug'->>'value', fields->>'slug')))`
  `WHERE category_id IS NOT NULL` (only a tag has a category), reading both stored shapes (a bare value and the older
  `{"value": ...}` wrapper) as `gather/field_sql.rs` does, so a slug lookup is
  one index read with no new column.
- Item ids are the tag ids, so every `CategoryReference` value, every gather
  filter value and every stored `has_tag` stays valid with no rewrite.
- Counts: the aggregate part keeps `tagged` per tag in scope `published`
  (published Live content items holding it), from the `CategoryReference`
  deltas of each content item write.
- Tag pages read an ordered index of the field, `item_tag_index(tag_id,
  item_id, created)` with `(tag_id, created DESC, item_id)`, one row per
  published Live content item and tag it holds, written by
  `apply_row_effects` from the same deltas. Like `filter_values` it is a copy
  kept for one query, rebuildable from the fields, not a second source: a GIN
  over the field finds the items holding a tag but in no order, so a common
  tag would fetch and sort every match to show 50.
- The `category_term` record type becomes a gather over items of kind `tag`
  with a category filter; stored gathers naming it keep working through a
  rewrite in the gather service, kept for 1.x.

## Profiles as items

**Survey.** Drupal core puts fields on the user entity itself, and the
Profile module adds profile types as separate fieldable entities owned by a
user, with private fields. WordPress keeps `wp_usermeta` key values. Payload
makes the users collection an ordinary collection with fields and field
level read access. Strapi lets the users and permissions user model be
extended with attributes. Directus lets `directus_users` gain fields. Ghost
members have a fixed set of fields. Best: the profile as its own content
record owned by the account (Drupal's Profile, Payload's field access),
because it keeps credentials out of content (principle 1) and gives revisions,
and field access for free, which fields on the account row do not.

### Shape

- A profile is an item of the one type of kind `profile` its site has, `profile`.
  The kernel ships the type, so every site has it, a site made later too, and it
  is owned and edited as every shipped type is ([hosted
  tenancy](hosted-tenancy.md), "What S5 built"): a site that adds a field, on
  the screens or with a config import, gets a copy that is that site's alone. The
  kernel's six notification fields stay in each copy. A second type of kind
  `profile` is refused, in the catalogue and on a site, so a user has one
  profile, not one per type.
- It belongs to its user through `item.author_id`, with
  `UNIQUE (author_id) WHERE kind = 4`: exactly one profile per user. No new
  column.
- A profile belongs to its account's site: it carries the account's `tenant_id`
  and is read with the ordinary site filter, like every item, so a profile
  never shows on another site. An account belongs to one site too, so the
  unique index above still means one profile per person. An account a new site
  takes over takes its profile along, with all it holds: a value of a field the new
  site's type does not have stays unread. (An earlier version of this page made
  profiles network wide; that was written before accounts had a site.)
- Created with the account, in the same transaction as the `users` row, by one
  database function, `create_profiles`, which every statement that inserts an
  account calls (`User::create` for registration, the installer, admin and bulk
  creation and external login; the importer; the first account of a new site;
  `trovato generate` and its demo site). A test reads the kernel's source and
  fails on an insert into `users` without it. A service account and the
  anonymous one have none. The profile migration makes one for every existing
  account, 10,000 at a time. An account a server of the previous release made
  during the upgrade gets its profile when its person opens
  `/user/profile`, or from `CALL profiles_for_accounts(10000);`; a read by
  anybody else never writes one.
- No screen, tool, import or plugin makes, copies or deletes a profile by
  itself, and its author never changes.
- `display_name`, `timezone` and `language` stay on `users`: they are read on
  every request to render the account, and a profile field must not be on that
  path. The profile type may show them on its form as account elements, not
  fields.
- As old as its account: `created` and `changed` start at the account's own date.
- Listings that show no profile read none, however many accounts there are: the
  indexes that order them leave profiles out (`idx_item_no_profile_created` and
  its siblings, `profile_items_plan_test`).
- A gather that joins `item` or `item_translation`, or asks whether a row of them
  exists, never reaches a profile or a translation of one, for any viewer. A
  gather that lists profiles, or translations, and filters or orders by a field
  leaves out the profiles whose fields the viewer is not shown, and the options
  of an exposed filter never come from them: which rows match, their order and
  their number would tell what the field holds. Every filter that is not a
  comparison of a plain column counts as one by a field, the tag, search and
  plugin operators under any name. `profile_gather_shapes_test` and
  `profile_gather_joins_test` run every shape of a gather with other values in the
  hidden fields and compare the answers: a new operator, place or relationship mode
  goes into their lists.
- No group holds a profile, and no import record changes one, takes the
  kernel's own fields off its type, names a field of it twice, or lets one of the
  kernel's hold more than the kernel reads from it.
- A cached page that lists profiles carries a cache tag of its own, `profiles`,
  which a change of an account's state purges. Every other listing stays cached.
- Made while the account moves to another site, it ends on that site:
  `create_profiles` holds the account as a reference does, and a change of
  `users.tenant_id` waits for that.
- Deleted with the account in the same transaction, with its revisions and
  translations, also when the account's posts are kept under another name. A
  trigger on `users` does the same for a statement that knows no profiles.
- `/user/{id}` and `/users/{name}` render the account with its profile item
  through the profile type's lens; `/user/profile` is the profile item's edit
  form built by `FormBuilder`, with the account elements beside it.

**Built (BG11 part 14, first pull request):** the type, the migration, creation
and deletion with the account, the rule of the Kind step
(`crate::access::profile`, its SQL form and the Lean model), the section
`profile_fields` of the person's data export, and `tap_user_update` for a save.

**Built (second pull request):** who sees each field, below, and the two pages.

- `/user/{id}` and `/users/{name}` draw the profile through the type's `full` lens,
  each field the viewer is shown, and never the six fields about notifications: those
  are settings, not something a person says. Which fields could be shown is known
  before the profile is read, so the page of a site that opened none runs no statement
  it did not run before.
- `/user/profile` has the fields after the account's own elements, in the same form
  (`user_profile_form`, `routes/user_profile_form.rs`). Both halves are checked and
  what is wrong is shown at once, each beside its field. Both are saved in one
  transaction (`ItemService::update_with_account`), so what is refused in one half
  changes nothing in the other, and plugins hear of it once, by `tap_user_update`. The
  account's elements keep their names: no field of a profile can take one of them. A
  post changes the fields it has an element of. The form marks a box or a list that may
  post nothing (`_shown_<field>`), so one that was emptied is told from one a program
  left out. A required field that is empty and stays empty refuses nothing.
- The menus come before the account, and the account before the profile, in this save
  too. It holds the account from the start as its own update does, so two saves of one
  account take turns. A save writes the fields the person changed over those stored when
  its turn comes, so two of different fields keep both, and of two of one field the later
  stays. Changed is measured against what the form showed: a browser posts every field,
  and the form's state has a digest of each as it was drawn (`form/as_posted.rs`). A form
  shown again keeps the digests of the first, so what was typed stays a change.
- No workflow moderates a profile, as none moderates a menu link. The type's form does
  not offer it, and the form, the registry and a config import refuse it; a type that has
  it already is read as one without.
- The type takes no new Media or File field, nor one in a section: `access/files.rs`
  opens a file by the content that shows it, and has no rule for a profile yet.

### Field access per field

Each profile field has `settings.visibility`: `public` (anyone who may view
the profile), `members` (signed in users), `private` (the owner and holders
of `administer users`). New profile fields default to `private`. The kernel
applies it in the existing field access path (`tap_field_access` and the
gather field projection), so a private field never reaches a template, a
gather row, search, the JSON API, MCP or the data export of someone else.

Built as follows.

- **One place.** `ItemService::field_access_decisions_on` closes the fields that the
  setting does not open to the viewer, before a site's limits of a field and before any
  plugin is asked. So a limit or a plugin can take a field away and never open one.
- **The setting is a site's own**, as the profile type is. A read that crosses sites
  (`network_wide`) shows no field of a profile of another site than the request's, whose
  type is the one that is read, and chooses and orders none by one. Only a network
  administrator is shown them: `administer users` is a permission on one site's accounts.
- **A field without the setting is private**, and so is one with a word the kernel does
  not know. The field screen and a config import refuse such a word. The kernel's six
  fields are private always.
- **A gather that filters or orders profiles by a field** asks which fields the viewer is
  shown before it runs. When they are shown every field it reads, it lists the profiles
  by them. When one is closed, or the gather reads something that may hold any
  field (a search, a ranking, a plugin's operator), it leaves out every profile but the
  viewer's own, and that one too while a plugin that guards fields is missing or does not
  answer. A field that a limit or a plugin refuses the viewer lists no profile at all when
  it steers, their own neither, and who administers accounts is held to that as well
  (`ItemService::refused_profile_fields`). One who is refused any field finds only their
  own profile by what may be any. An administrator is refused none, as for content. A joined profile is reached by nobody, whatever its fields say. A list of
  translations asks only when a profile has one.
- **A link to an item** in a profile reads as empty wherever a gather reads the field
  without asking who may open the item: in a filter, an order, a part of the link, the
  choices of a filter, an include matched by it, and in the words a translation has for it.
  So it is for comments, by the same code (`gather/item_links.rs`), for everybody. A row
  shows the link to who may open the item. A filter or an order on the whole of the fields
  reads a profile that holds such a link as one without fields. No other field holds one:
  a write of the profile type is refused when a field that is no `Link`, and is new, of
  another type than before or open to more than the person, has a name under which a
  profile, a translation of one or what a stage holds of either has such a link
  (`profile_kind::refuse_links_left`). It holds the type's row and then, for a new or
  changed field, those of the profiles, so a save that is under way is waited for, and a
  later one is held to the type as it then is.
- **What is left of a deleted field** in a profile is shown to nobody and chooses nobody, by
  the same code: with the field went who may see it. It stays stored, and in the person's
  own download, and a new field of the name shows it to those that field is open to.
- **The values a filter offers** come from the fields the viewer is shown, and those of an
  open field are read each time and never kept, so a closed field, a changed value and a
  blocked person are gone from them at once.
- **A translation of a profile** shows a field when the profile does, to every viewer and
  whoever wrote it: it is decided as the profile it translates, with the person it is about
  and the site it is on (`ItemService::profile_rows`). So nobody sees the words of a deleted
  field, and a limit holds for them.
- **A kept page** names the profile it shows, and a change of the type empties the cache of
  its site, so closing a field takes it off every kept page.
- **The audit trail and stored proposals** still keep no word of a profile, whatever its
  fields say: they are read later, when a field may have been closed.

Profiles are not searchable in this plan: their search vector is empty, as for
every kind but content and comments. A people search is a gather over
profiles that projects `public` fields only.

### Notification preferences

The default profile type ships these fields, so a later notifications
plugin stores preferences as profile fields and never in its own table:

| Field | Type | Meaning |
|---|---|---|
| `notify_email` | Boolean, default true | opt in to notification mail |
| `notify_site` | Boolean, default true | opt in to notifications shown on the site |
| `notify_push` | Boolean, default false | opt in to push notifications, for a plugin that sends them |
| `digest_frequency` | List: `immediately`, `daily`, `weekly`, `never` | how notifications are batched |
| `quiet_hours_start`, `quiet_hours_end` | Text, pattern `HH:MM` | no immediate notifications between them, in the account's `timezone` |

All are `private`. A plugin adds a channel by adding a Boolean field to the
profile type in its install config (`notify_<channel>`), which the editable
types rule below keeps editable. `user_mail_preference` stays: it is the
one click unsubscribe ledger behind a token in each mail, runtime state the
law requires to work without signing in, and the mail host call honours
both it and `notify_email`: `mail.send-to-user` answers that the member opted
out when either says no. A profile without the value, and an account without a
profile, are mailed. The other five fields are stored and read by nothing yet.

## Forms and submissions

**Survey.** Drupal Webform defines a form as config, stores each submission
as an entity with its values in a key value table, and offers handlers
(mail), limits, open and close dates, conditional logic and CSV export;
core's contact forms store nothing unless Contact Storage turns messages
into entities. WordPress has no form builder in core. Wagtail's form builder
makes a form a page with form fields, stores submissions as JSON with the
page, mails them and exports CSV. Payload's form builder plugin has a
`forms` collection and a `form-submissions` collection, mails on submit,
and uses ordinary collection access. Ghost and Strapi have none in core.
Best: a form is a definition built with the same field UI as content, and
each submission is a record of the same model as content (Payload,
Webform's entities), which this design makes literal: a form is an item type,
a submission an item.

### Shape

- A form is an item type of kind `form`, built with the same field UI, with
  form settings in `item_type.settings.form`:

  | Setting | Meaning |
  |---|---|
  | `submit_permission` | the permission needed to submit, `submit <type> form`, granted per role; anonymous when granted to the anonymous role |
  | `confirmation` | a message, or a path to redirect to |
  | `notify` | addresses or roles to mail each submission to, through the mail queue (`EmailService::queue` in the save transaction), and an optional copy to a signed in submitter's own account address; never to an address typed into the form, which would let anyone mail anyone |
  | `limit_total` | a quota on retained submissions, no window: the form closes when the `retained` count reaches it, and deleting a submission frees a place |
  | `limit_per_user`, `limit_per_ip`, each with a window | per signed in submitter (an anonymous submitter is limited per IP) by an index read of at most the limit's rows within the window on `(tenant_id, author_id, type, created) WHERE kind = 3`; per IP by a short lived Redis counter |
  | `opens`, `closes` | open and close dates; outside them the form shows a closed message |
  | `retention_days` | written to each submission's existing `item.retention_days` column; the submissions part adds the sweep that deletes expired submissions (nothing reads the column today), by keyset over `(type, created)` in batches |
  | `listed` | whether the form appears at `/forms` |

- A submission is an item of the form type, `status` 0 always, `author_id`
  the submitter (the nil id when anonymous), on Live, in the site it was
  submitted on. It belongs to its form through `item.type`; no new column.
- The form is served at `/form/{type}` (and any alias), built by
  `FormBuilder` and `FormService` with form id `form_{type}`, so
  `tap_form_alter`, `tap_form_validate` (captcha and spam) and
  `tap_form_submit` run as for every form; the save is `ItemService` with the
  generic checks.
- Comment forms use the same pipeline (above); the form builder does not
  add a second one.
- Captcha: `trovato_captcha` gains a `tap_form_alter` that renders its widget
  into the forms it protects, so its `tap_form_validate` sees the token. Its
  fix lands with the contact part, the first form that needs it.
- Per site forms need per site item types (BG4l). Until then a form type is
  network wide like every type, its submissions are per site, and a site
  administrator cannot create a form; see [Constraints on later work](#constraints-on-later-work).

### Submissions admin and export

- `/admin/structure/forms/{type}/submissions` lists submissions newest first
  by keyset, viewed one at a time, deleted singly or in bulk, gated by
  `view <type> submissions` and `delete <type> submissions`.
- Export uses the kernel's generic gather CSV output: a gather of format
  `csv` over the form's submissions, run on the batch executor by keyset
  cursor into a private file the requester downloads once. There is no
  submissions specific CSV writer. **Dependency**: neither the CSV output nor
  a batch executor exists on `main` (`gather/types.rs` `DisplayFormat` has no
  CSV; `crates/kernel/src/batch/` is a progress tracker with no executor), so
  the plan builds both as generic parts, and drops them if another run builds
  them first.
- `trovato_contact` becomes a builder form shipped as its default config
  (`item_type.contact.yml` of kind `form`: name, email, subject, message,
  notify the site contacts), its route `/contact` an alias of `/form/contact`,
  and its submissions stored and retained 30 days by default (a site may set
  0 days, which stores nothing past the mail). Its permissions keep their
  names.

## Record types stay

**Decision.** Plugin owned record types survive, for pipeline data that is
not content: the articles a news ingest plugin crawls and scores, a feed
aggregator's fetch log, a job's intermediate results. They stay rows in the
plugin's own tables, declared with `[[record_types]]`, listed in gathers by
their declared fields only (the record gather already projects only declared
fields, `docs/plugin-development.md`), with no item access, revisions, stages
or search.

**The line.** A row is an item when a person writes it or a visitor reads it
as content: it needs fields an administrator can add, revisions, access per
viewer, search or a page of its own. A row is a record when a plugin writes it
for its own processing and it reaches people only through what the plugin
makes of it. When a record becomes something people read (a crawled article
promoted to a post), the plugin creates an item from it. A plugin must not use
a record type to hold comments, tags, submissions or profiles of its own.

**Survey.** Payload, Strapi and Directus have only collections, so pipeline
data and content share one model and the admin; Drupal draws the same line
between content entities and custom tables a module keeps for itself.
Keeping records separate is the better choice here because a plugin's
pipeline tables are sandboxed to that plugin (`db_tables`), which items by
design are not.

## Editable types

**Survey.** Drupal installs a module's config once and thereafter the site
owns it: a module update changes it only through an explicit update hook, and
a configuration import replaces the active config with the sync directory's,
admin edits included, which is why Config Ignore exists in contrib. Payload,
Strapi and Directus keep the schema in code or in the database, and an admin
edit to a code defined schema is either impossible (Payload) or written back
to code (Strapi's content type builder in development only). Best: a type
stays editable however it was created, with the rule for each source stated.

**Decision.** Any type or field, whatever created it, is editable in the
admin afterwards; nothing is locked. Each source treats later admin edits so:

- **Admin**: the admin owns it.
- **Plugin** (`tap_item_info`, every boot, as today): the plugin's
  declaration is merged, not imposed. A field the plugin declares and the type
  lacks is added; a field the type has keeps every setting an administrator
  changed (label, required, constraints, visibility, filterable; before
  part 3 a boot kept only `filterable`, `access` and `editor` and put the
  plugin's back for the rest); a field the plugin stops declaring is left in place
  and reported on the plugin's admin page. The registry keeps, per field, the
  plugin's whole last declaration in `settings.declared` and compares setting
  by setting: a setting whose current value still equals the last declared
  value takes the plugin's new value; a setting that differs was changed by an
  administrator and is kept. An admin label change and a plugin `required`
  change to the same field therefore both survive.
- **Config import**: the file is the truth for what it names. Importing an
  item type replaces its label, description, title settings, form settings,
  rules and fields with the file's, so admin edits made since the export are
  replaced, as today. `trovato config import --dry-run` lists, per type, each
  field or setting the import will replace or remove, before anything is
  written; `main` has no admin import screen, and one that previews an import
  calls the same function (`config_storage::preview::item_type_changes`). A
  field present in the database and not in the file is removed only if no item
  holds a value in it, an open stage revision's included; otherwise the import
  stops before writing anything, naming the type, the field and how many items
  hold it, so an import never deletes content. This binds every writer of a
  type through config storage, a plugin's default config included. The stored
  record of a plugin's last declaration is kept through an import, and the
  file's values are compared with it at the next boot like an
  administrator's.
- **Importer** (`trovato import`, the migrator): creates types through config
  import, then the admin owns them.

## Access and privacy

Every kind is decided by `access::decide_item_access`, which gains one step,
**Kind**, right after Bypass: a non-content item is decided by its kind's
rule alone, and the later steps (stage, groups, the published fast path,
`tap_item_access`, roles) never see it. The Lean model
(`verification/Trovato/Access.lean`) gains the same step, with a proof that
a submission is never visible to a viewer without a grant on its form, other
than the site administrator, whom Bypass admits (the background principal
bypasses nothing, so it needs a grant like anyone else), and the differential
test covers it.

| Kind | View | Create | Update, delete |
|---|---|---|---|
| comment | today's rule exactly: the host is viewable, and the comment is published, or the viewer is its signed in author, or holds `administer comments`; no tap is asked for view, as today | host viewable and comments open, `post comments` | today's: `tap_comment_access` (Deny wins, then Grant), else own with `edit own comments` / `delete own comments`, or `administer comments` |
| tag | today's category rule: a published tag of a site wide category is seen by anyone, with no permission read; an owned category's by `administer categories`, the owner's declared permission or its `tap_vocabulary_owner_access` grant | `administer categories`; on a site wide category the term permission (`create category terms`); on an owned one the owner's answer or declared permission, never to the anonymous visitor | same, with `edit category terms` and `delete category terms` |
| form submission | holders of `view <type> submissions` (on that site), and a signed in submitter for their own when the form grants `view own <type> submissions` (never the anonymous visitor, whose nil id authors every anonymous submission); nobody else, not `access content`, not `view any content`, not an editor | `submit <type> form`, within dates and limits | `delete <type> submissions`; submissions are not editable after submit except by `edit <type> submissions` |
| profile | the profile item: own, `administer users`, or `access user profiles` while the account is active, as its page `/user/{id}`; each field: its `visibility` | the kernel only, with the account | own, or `administer users`; it is deleted only with the account |

The role grants that open content (`view any content`, `edit any content`,
`{op} any {type}`) never apply to a non-content kind, because the Kind step
decides first.

Submissions are private by default on every read path: kind 3 is outside the
listable predicate (gathers, search, feeds, sitemaps, `/api/v1/items`, MCP),
their status is 0 so even a listing that forgot the predicate fails closed
on the `status = 1` it already applies, `/item/{id}` answers 404, their pages
send `Cache-Control: private, no-store` and carry no edge cache tags, and
`item_search_vector` returns an empty vector for them. A role may be granted
view per form; a gather over a form's submissions is possible only with an
explicit `kinds: ["form"]` and is checked row by row by the Kind step. The
same holds for unpublished comments (a gather over comments checks each row)
and private profile fields (field access).

Cross site: every new table and column is per site (`item_unique` keys on
`tenant_id`, `item_aggregate` keys on per site items and tags or on
`<tenant_id>:<type>`, the new item columns live on per site rows, profiles
among them), and the comment, tag and
profile rules read the host, category or account within the request's site
through `tenant_scope`, as today. A comment's host and a reply's parent must
be in the comment's site; a tag's parent in its category's site.

Erasure: revisions are append only, so an erased comment, profile or
submission would keep its text in older revisions. Erasure therefore deletes
every revision of the item but the tombstone (for a comment with replies) or
deletes the item with its revisions (every other case), through
`item revision-delete`'s path, in the erasure transaction.

## Performance at scale

Targets: 100,000,000 items, one post with 1,000,000 comments, a category
with 1,000,000 tags, a form with 10,000,000 submissions. Each part adds its
statements to `performance_test` with a seeded scale fixture (`trovato
generate`) and checks the plan below with `EXPLAIN` in a test that fails on a
sequential scan of `item`.

### Partitioning: no

`item` is not partitioned by kind. A partitioned table needs the partition
key in every unique constraint and primary key, so `item.id` would become
`(id, kind)`, and every foreign key to `item` (revisions, aliases, menu links,
file references, stage tables, group tables, and the new `host_id`) would
have to carry `kind` too; that is a rewrite of the schema for a gain that
partial indexes already give, since every hot query below names its kind.
Revisit when one install passes 1,000,000,000 rows or `item` vacuum time
becomes the limit; `item_revision`, which is append only, is the better
first candidate (by time).

### Indexes and plans

All indexes are partial on `kind` and built concurrently in their own
`-- no-transaction` migrations. Plans are described as each part must
observe them on the scale fixture.

| Hot query | Index | Plan |
|---|---|---|
| Thread page, oldest first, of a post with 1,000,000 comments | `(host_id, thread) WHERE host_id IS NOT NULL` (the predicate the `ON DELETE CASCADE` of `host_id` can use too) | Index Scan on it, `host_id = $1 AND thread > $2`, Limit 50: reads 50 index entries and 50 heap rows whatever the thread size |
| Thread roots, newest first | `(host_id, thread DESC) WHERE kind = 1 AND strpos(thread, '.') = 0` | Index Scan, Limit; then one range Index Scan per root subtree on the first index |
| Hidden ancestors of a page's rows | the same index | Index Scan, `host_id = $1 AND thread = ANY($2)`: one entry per level above the page |
| Thread page, flat | `(host_id, created, id) WHERE kind = 1` | Index Scan, forward or backward, with keyset `(created, id)`, Limit |
| Comment count on an item page | `item_aggregate` primary key | Index Scan, one row; no `count(*)` |
| Moderation queue (by status, newest first) | `(tenant_id, status, created DESC, id) WHERE kind = 1` | Index Scan with keyset `(created, id) < ($c, $i)`, Limit |
| Trust ladder: has the author 3 published comments | `(author_id, created) WHERE kind = 1 AND status = 1` | Index Only Scan, Limit 3 |
| Tag by slug | the unique slug index above, queried with the same `COALESCE` expression | Index Scan, one row |
| Tags of a category in order, 1,000,000 tags | `(category_id, tenant_id, COALESCE(trovato_field_numeric(COALESCE(fields->'weight'->'value', fields->'weight')), 0), title, id) WHERE category_id IS NOT NULL` | Index Scan with keyset, Limit; `trovato_field_numeric` (the field index's IMMUTABLE reader) returns NULL for a value that is not a number instead of raising, so no stored value can make a write fail |
| Tag autocomplete | `(category_id, tenant_id, lower(title) text_pattern_ops) WHERE category_id IS NOT NULL` | Index Scan on the prefix range, Limit 10 |
| Children and descendants of a tag | `item_tag_parent (parent_id)` | Recursive CTE, one index range per tag reached (asked as a subquery of each, so no plan joins the whole table); the work is proportional to the subtree, as today. Measured by `tag_items_plan_test` on 10,000 tags: 0.2 ms by slug, 0.6 to 0.8 ms for a page of 50 in order at any depth, 0.1 ms by prefix, 4 ms for a subtree of 1,111 |
| Items holding a tag (tag page), newest first | `item_tag_index (tag_id, created DESC, item_id)` | Index Scan with keyset `(created, item_id) < ($c, $i)`, Limit 50, then the access check; the entries visited are bounded by the page for a common and a rare tag alike, and no total is counted |
| Submissions of a form, newest first, 10,000,000 rows | `(tenant_id, type, created DESC, id) WHERE kind = 3` | Index Scan with keyset, Limit 50 |
| Submission count, total quota | `item_aggregate` | one row |
| Per user limit within a window | `(tenant_id, author_id, type, created) WHERE kind = 3` | Index Only Scan on `created >= now - window`, Limit the limit: expired history and other sites are outside the range and never visited |
| Profile of a user | unique `(author_id) WHERE kind = 4` | Index Scan, one row |
| Unique claim | `item_unique` primary key | Index Scan, one row per value |
| Every content listing | its existing indexes, rebuilt without translations where they serve listings (`idx_item_content_created` with `kind = 0`, the `idx_item_listed_*` with `kind <> 8`; done in BG167), the front page and feed's `(promote, sticky, created)` and `(type, created)` family, the field index `created` indexes) | as today; the predicate is implied by the index, so no filter step |
| Comment search | GIN `(search_vector) WHERE kind = 1` (`idx_item_comment_words`) beside the one of the items, `WHERE kind = 0 OR host_id IS NULL` (`idx_item_words`) | two Bitmap Index Scans for all the words together, two more for the excluded ones when many posts are found, then the hosts by primary key. The work is proportional to the entries that hold the word, so a word in very many comments costs more than it did |

No statement uses `OFFSET`. Every pager that showed a total over a non-content
kind shows the maintained count.

## Plugin API compatibility

The contract is frozen except by addition until 1.0
([Versioning.md](Versioning.md)), so every existing tap keeps firing with the
same payload, through shims driven by item events, for all of 1.x; they may go
only in a 2.0.

- `tap_comment_insert`, `tap_comment_update`, `tap_comment_delete` fire from
  `ItemService` writes of kind `comment`, at the same moments (after commit,
  and before the delete), with the old JSON built from the item:
  `id`, `item_id` (the `host_id`), `parent_id` (the `parent` field), `author_id`,
  `subject` (the title), `body` and `body_format` (from the `body` field),
  `status`, `created`, `changed`, `tombstone`, `depth`. New fields of a site's
  comment type are added under `fields`, an addition.
- `tap_comment_access` keeps its payload and its place in the comment rule:
  asked for edit and delete, not for view, as today.
- `tap_categories_term_insert`, `_update` and `_delete` are dispatched since
  B611a, from the tag writers of today (`gather::term_taps`), with a
  `TermEventData`. The tag items part dispatches them from tag item writes
  with the same payload, so a plugin written against today's taps keeps
  working, and may add the tag's `fields` by addition.
- `tap_vocabulary_owner_access` keeps its payload.
- `tap_item_presave`, `_insert`, `_update`, `_update_index`, `_delete`, `_view`
  and `_access` fire for kind `content` only, so a plugin that mails on every new
  item does not start mailing on every comment. A plugin that wants items of
  another kind declares it in the optional manifest key
  `item_tap_kinds = ["media", ...]` (an addition). It then hears of content as
  well, and every item payload it gets carries `"kind": "<name>"` (an
  addition); a plugin without the key gets the bytes it always got. A name the
  registry does not hold refuses the plugin when it loads, naming the plugin
  and the kind. The rule is one function, `content::item_taps::payload_for`,
  and every item tap is sent through it.
- `tap_item_access` is never asked about another kind, whatever the key says:
  each kind is decided by its own rule, before the plugins.
- A comment item fires `tap_item_insert`, `_update` and `_delete` to a plugin
  that names `comment`, beside the comment taps. It is not indexed, shown or
  altered before its save through an item tap.
- `tap_user_register`, `_update`, `_delete` are unchanged; a profile edit fires
  `tap_user_update` once, as an edit on `/user/profile` does today, and
  `tap_item_update` only for plugins that list `profile`.
- A plugin that declared `db_tables = ["comment"]` (in tree, only
  `trovato_spam`, which moves to `item-api`) reads a view `comment` with the
  old columns over the comment items for 1.x. Such a view would be
  automatically updatable in PostgreSQL, so it carries `INSTEAD OF INSERT`,
  `UPDATE` and `DELETE` triggers that raise; a write through it is refused
  with `ERR_SQL_FAILED` and never reaches `item` past the taps, counts and
  claims. Kernel table shapes are not part of the frozen
  contract, the manifest's meaning is, and a refused write is what an
  undeclared table already gives. Two plugins declared `category_tag`:
  `test_lifecycle_taps`, which reads its tags through `item-api` since part 13,
  and the external `ritrovo_importer`, which finds a topic by its label there.
  The table keeps the stages, so a plugin's raw SQL over it reads no tag after
  the move; `category_tag_rows` has them under the old columns.

## Upgrades

Before launch, faster development beats zero downtime: each move is an
`_incompatible_` migration with planned downtime, documented in
`UPGRADING.md`, and the expand then contract rule is waived for these
migrations by their name, as
[upgrades-and-probes.md](upgrades-and-probes.md#3-the-compatibility-rule-expand-then-contract)
allows.

- One forward move per kind: comments, tags, profiles (submissions are new,
  nothing to move), in three migration files each, because sqlx sends a file
  as one string that PostgreSQL runs as one transaction block, where a
  procedure cannot `COMMIT`: the first file creates the target columns and a
  procedure; the second, `-- no-transaction`, holds only `CALL` of it, which
  is a top level statement and may commit each batch; the third checks the
  counts (stopping the migration if any row is missing) and drops the source.
  The procedure moves 10,000 rows per committed batch, by keyset, so a large
  site never holds one giant transaction, a million comment thread is a
  hundred batches, and a crash resumes where it stopped.
- Comments: the first file fills a work table `comment_move(id, host_id,
  thread)` with every comment's thread key, computed per host in tree order
  (parents before replies, siblings by `created`, then `id`), not by id:
  imported comment ids come from the import file, so a reply's id may sort
  before its parent's. The procedure then moves rows in `(host_id, thread)`
  order, so a parent is always moved in the same or an earlier batch than its
  replies, and the work table's position is the durable cursor.
- Before anything moves, the first file checks that no comment or tag id is
  already an item id (and that no comment id equals a tag id), and stops the
  migration listing the colliding ids if any is; ids from different systems
  imported into different tables could collide. A row counts as moved only
  when an item with its id exists with the right kind and, for a comment, the
  right `host_id`, never by id alone; the count check of the third file uses
  the same test.
- Ids are stable: a comment's item id is its comment id, a tag's item id is its
  tag id. With the collision check above no mapping table is needed, every
  stored reference stays valid, and the moves are idempotent.
- Each moved row gets one `item_revision` with its author, `created` and
  `changed`, and its `tenant_id`. Comments keep status, tombstone, parent and
  a thread key computed from the old tree in creation order. Tags keep label,
  description, slug, weight and parents. The counts are rebuilt
  (`trovato aggregates rebuild`) at the end.
- URLs: `/comment/{id}`, `/comment/{id}/edit` and `/delete`, the comment API,
  the category and tag API, tag gather routes and `/user/{id}` keep answering
  with the same paths and JSON. `/api/v1/tag/{id}` keeps its JSON; a tag's
  `/item/{id}` answers 301 to its route. `?page=N` thread links answer 301 to
  the cursor URL. Nothing that answered 200 answers 404.
- The comment and tag tables' plugin users (`trovato_spam`,
  `trovato_comments`' and `trovato_categories`' seeded gathers on `comment`
  and `category_term`) are rewritten in the same part as the move.
- `category_tag` and `category_tag_hierarchy` are joinable gather tables
  (`gather/joinable.rs`), reachable by stored gathers and plugin `query.run`.
  The tag move re-points those joinable names at the tag items and
  `item_tag_parent` with the old column names mapped (`label` to `title`,
  `description`, `slug` and `weight` to their fields), so a stored gather
  that joins either keeps its rows; `comment` as a gather base is re-pointed
  the same way by the comment move.

## What we chose not to build

- No rules engine. The constraints and the three rule kinds are fixed
  declarative checks; behaviour on events is `rules.md`'s business.
- No conditional form logic beyond `visible_when` and `required_when`: no
  computed values, no branching, no calculated fields.
- No multi page forms, no save and resume drafts of submissions.
- No payments in forms.
- No per field revision history or diff UI beyond what items have.
- No stageable submissions: a submission is written on Live (part 20
  stages the other three kinds).
- No partitioning of `item`.
- No closure table for the tag graph; the recursive CTE with an indexed
  parent lookup stays until a measured page needs more.
- No migration of WordPress or other sources' comments, terms or forms: the
  model is ready for importers, which are their own work.

## Constraints on later work

- **BG15 (files and media, menu links and tiles as items)** takes from this
  design: the kind column and listable predicate (a media item is a new kind,
  or content), the Kind access step, the aggregate store for its counts, the
  generic constraints for its fields, the `host_id` column if an item belongs
  to another (a menu link to its menu), and the rule that a definition (a
  menu, an image style) stays config. It must not add a kind specific table.
  `menu_link`, `tile` and `url_alias` carry a stage like items do; BG15 should
  keep the stage rows in `category_tag` that this design keeps.
  Its design, [media-tiles-menus-as-items.md](media-tiles-menus-as-items.md),
  departs from two suggestions here: a menu link's menu is a column of its
  own (`item.menu_name`), not `host_id`, because a menu is config; and it
  extends the rule grammar of part 2 by addition (a `when` list, `status` in
  a condition).
- **BG4l (per site item types)** is needed before a site administrator can
  create a form, comment type, tag type or profile type of the site's own.
- **The upsert host call** builds on `item_unique` with no schema change.
- **Translations** become items of a kind of their own (`translation`, code 8),
  attached by `host_id` as a comment is. The design and its parts are in
  [translations-as-items.md](translations-as-items.md). No part of this plan
  adds a table or a history for the translations of its kind, and a listing
  that means "not a comment" uses that design's standalone predicate, because
  `kind <> 1` would list translations.
- **Importers** map comments, terms, users' extra fields and form submissions
  onto items; the migrator's "unmapped" reports for fields on comments, terms
  and users become mappings once the moves land.
- **A notifications plugin** stores preferences in profile fields.

## Part plan

Each part is one pull request of under two hours of agent work, based on
`main`, with its tests written first and failing on `main` before the code.
Each part updates the documents its change makes wrong (the content model,
the tutorial, the plugin guide, `UPGRADING.md` for a migration) and the
`performance_test` counts when it changes a page's statements. Suggested run
ids follow BG11a.

Order: validation first (parts 1 to 4), so every move lands on the generic
checks and nothing is built on the hardcoded ones; unique fields as part 4, so
the upsert host call can follow right after it without waiting for any move;
kinds and their access step (5, 6) before any kind exists; the aggregate
store (7) before its first consumers; then comments (8 to 11), tags (12, 13),
profiles (14), forms (15 to 19), because the form builder needs all of the
above and nothing needs it; and stages for the moved kinds last (20), once
every kind is an item.

1. **Field constraints, enforced once (BG11b).**
   Scope: `settings.constraints` (`min_length`, `max_length`, `min`, `max`,
   `pattern`, `allowed_values`) and `required`, judged by
   `content::constraints::check` inside a new `content::item_checks::check_item`
   that `ItemService`, `trovato import` and config import of items all call;
   the submission builder and JSON shape check stop judging `required`; the
   update path takes `SELECT ... FOR UPDATE` and re-runs `check_item` on the
   locked row; `FieldError { field, code, message }` and its mapping in the
   form, the JSON API (422), MCP (a tool error, not internal) and plugin
   `save-item`; HTML attributes printed from the constraints; SDK builder
   functions for the constraints (an addition).
   Files: `crates/kernel/src/content/{constraints,item_checks,item_service,submission,field_value,field_values}.rs`,
   `crates/kernel/src/import/item.rs`, `crates/kernel/src/config_storage/yaml.rs`,
   `crates/kernel/src/tools/builtin.rs`, `crates/kernel/src/routes/item.rs`,
   `crates/plugin-sdk/src/types.rs`, `docs/design/Design-Content-Model.md`.
   Tests first: `crates/kernel/tests/field_constraints_test.rs`: a type with
   `max_length` 5, `min` 1 and a `pattern`; the same bad value through the
   form, the JSON API, MCP, plugin `save-item` (via `test_item_writer`) and
   import each refused with the same code and message (on `main` the JSON API
   and MCP accept it); a required field missing in a JSON create is refused
   (accepted on `main`); inside the test plugin, `save_item_checked` returns
   the field, code and message list (on `main` the plugin sees only the code);
   an update that leaves an invalid legacy value alone saves; a unit test of
   each code's message.
   Depends on: nothing.
   Shipped in two pull requests. The first (BG11p1, #578) has the
   constraints, `required` judged on every path, `check_item` with the
   locked recheck on every update branch (Live, forward draft, stage), and
   the codes in the form, the JSON API, MCP and plugin `save-item`. Left for
   the second: the plugin half (the host writing the field error list as JSON
   into the `save-item` output buffer, SDK `save_item_checked` and
   `SaveError`, the SDK builder functions such as
   `FieldDefinition::min_length`, and the test plugin reading the list) and
   the form half (the submission builder and the JSON shape check stop
   judging `required`, and the HTML `maxlength`, `min`, `max`, `pattern` and
   `required` attributes printed from the constraints). MCP stores every
   write as a proposal, so its refusal reaches the person who applies it.

2. **Rules across fields (BG11c).**
   Scope: `item_type.settings.rules` with `at_least_one`, `compare` and
   `required_when`, judged by `check_item` with the same error path; the
   field anchored rules a plugin declares (`FieldDefinition::rule`) lifted by
   the type registry; a type save refuses a rule naming an unknown field, a
   `compare` across incomparable kinds and a `required_when` on a field with a
   `visible_when` that can hide it; the concurrency guarantee for rules.
   Files: `crates/kernel/src/content/{constraints,type_registry}.rs`,
   `crates/plugin-sdk/src/types.rs`.
   Tests first: `crates/kernel/tests/field_rules_test.rs`: a type "event" with
   `cfp_closes < event_ends` refuses the reverse on create and on an update
   that changes either date, and saves an update touching neither; "at least
   one of title, body" refuses both empty; `required_when` topic = other;
   two concurrent updates, one clearing `title` and one clearing `body`, held
   by a test barrier (a `#[cfg(test)]` hook in `ItemService` between the first
   check and the transaction) until both have passed their first check, leave
   exactly one refused; with the locked recheck disabled the same test fails
   every time. All fail on `main`, which has no rules.
   Depends on: 1.
   Done (BG11p2, #586). The rules are judged in `content::rules`
   (`crates/kernel/src/content/rules.rs`), called beside
   `content::constraints::check` from `check_item`, its locked recheck,
   `trovato import` and config import; a save that changes only the title is
   judged too. The title's constraints live in
   `item_type.settings.title_constraints`. A type whose `at_least_one` rule
   names the title lets the form and the JSON API leave the title empty. The
   test barrier and the locked recheck switch are in
   `content::item_checks::test_hooks`, compiled with the kernel's
   `test-hooks` feature, which only its dev dependency
   `trovato-kernel-test-common` enables. Rule messages, like part 1's, are
   built in English by one function per code; they do not yet go through
   the translation layer.

3. **Constraints in the field UI and config; editable types (BG11d).**
   Scope: the field edit form gains the constraints (per field type), the
   type form gains a rules editor (rows of rule kind and fields, no
   JavaScript required); config export and import round trip both; plugin
   declared fields keep admin edits of every setting through
   `settings.declared`, compared setting by setting; `config import --dry-run` lists what an import
   replaces; an import that would remove a field
   holding values stops.
   Files: `crates/kernel/src/routes/admin_content_type.rs`,
   `crates/kernel/src/content/type_registry.rs`,
   `crates/kernel/src/config_storage/{yaml,direct}.rs`, `crates/kernel/src/main.rs`,
   `templates/admin/` field and type forms, `docs/` admin and CLI references.
   Tests first: `crates/kernel/tests/field_constraints_admin_test.rs`: set
   `max_length` and a rule in the admin, export, import into a clean type,
   compare; a plugin declared field whose `required` an admin changed keeps
   it after a reboot of the registry (lost on `main`); an admin label change
   and a new plugin declaration changing `required` on the same field both
   survive the next boot; a dry run lists a
   changed label; an import dropping a field with values stops.
   Depends on: 2.
   Done (BG11p3). The field form offers the constraints of
   `content::constraints::applies` and refuses through
   `constraints::definition_problems`, each beside its control; the type form
   has the title's constraints and a rules editor of rows
   (`routes/admin_type_rules.rs`) whose rows are added and removed by
   submitting, each row checked alone by `rules::type_problems`. The merge of a
   plugin's declaration is `content::declared`, run under the row's lock, the
   record kept in the field's and the type's `settings.declared` and stripped
   from every definition the registry reads and from config export; a config
   import keeps the stored record. The first boot with no record keeps every
   setting that differs from the plugin's and logs it once. A field the
   plugin stops declaring is listed on the plugins page. There is no admin
   import screen on `main`, so the preview is `trovato config import
   --dry-run`, built on `config_storage::preview::item_type_changes`, which a
   screen can call later. An import removing a field that items hold
   (live or in an open stage revision) is refused in validation and again
   under the type's lock (`content::type_import`). A constraint stored items
   break is allowed, with their count on the field form.

4. **Unique fields (BG11e).** Split in two:
   **4a (BG11p4, done):** `item_unique` and the `unique` setting, claims
   written by `content::item_write::apply_row_effects` in every item write's
   transaction (`ItemService`, `trovato import`, config import of items,
   `trovato generate`, stage publish and discard), stage claims, the `unique`
   error code; `unique` turned on only for a field with no values yet, and
   claims deleted when it is turned off. **4b (BG11p4b, done):** the batched
   backfill when `unique` is turned on for a field with values
   (`content::unique_check`), its progress and the duplicate list on the field's
   page, and the box "No two items may have the same value" on the field form.
   The text below is the part as first planned.
   Scope: `item_unique` as specified; claims written and released in the item
   write transaction; `unique` in the field UI and config; turning it on queues
   the batched backfill with a duplicate report; stage claims and release on
   discard; the `unique` error code.
   Files: a kernel migration, `crates/kernel/src/content/{unique,item_service,item_checks}.rs`,
   `crates/kernel/src/stage/execute.rs` (discard), `crates/kernel/src/routes/admin_content_type.rs`.
   Tests first: `crates/kernel/tests/unique_fields_test.rs`: two concurrent
   creates of one `email` value on one site give one item and one `unique`
   error; the same value on two sites and on two types both save; an update to
   a taken value is refused; deleting the owner frees the value; a stage
   revision's claim survives a Live edit of the same item and its publish
   releases the old value; two rows of one `trovato import` file and one
   config import with the same value are refused; a short value that reads
   like a hashed key and the long value it would hash to both save; enabling
   `unique` on a field
   with duplicates lists them and leaves it off. All fail on `main` (no
   `unique`).
   Depends on: 1. The `item-api` upsert host call can follow right after.

5. **Item kinds and listing exclusion (BG11f).** Split in three: 5a (BG11p5, the
   kind columns, the triggers, `item_search_vector`, the gather `kinds` key and
   the listings in `models::Item`: gathers, feeds, `/api/v1/items`, MCP
   `item_list` and recent items, the front page, the admin content list, the
   dashboard drafts panel and plugin `query-items`, and one partial index,
   `idx_item_author_content_published_created ON item (author_id, created DESC,
   id DESC) WHERE status = 1 AND kind = 0`, because the follow feed's index
   `idx_item_author_published_created` does not cover `kind = 0` and the
   planner abandoned it; the old index stays until 5c), 5b (BG11p5b, the raw SQL
   listings: server search, Pagefind, the sitemap, autocomplete and the
   dashboard counts; `/item/{id}` for a non-content kind; the item taps by
   kind, `item_tap_kinds`; non-content kinds refused in a stage; **built**, with
   the inventory in [Every statement over `item`](#every-statement-over-item))
   and 5c (BG11p5c, the partial indexes `WHERE kind = 0` and
   the `EXPLAIN` tests). Each concurrent index needs a `-- no-transaction`
   file of its own, and no `(promote, sticky, created)` index exists on `main`
   to rebuild.
   Scope: `item_type.kind` and `item.kind`; the listable predicate on every
   path named in [Item kinds](#item-kinds); the gather `kinds` key;
   `item_search_vector` per kind; listing indexes rebuilt `WHERE kind = 0`
   concurrently; `/item/{id}` for a non-content kind; non-content kinds refused
   in a stage.
   Files: kernel migrations (one `-- no-transaction` file per index),
   `crates/kernel/src/content/kind.rs`, `crates/kernel/src/gather/{types,query_builder}.rs`,
   `crates/kernel/src/search/mod.rs`, `crates/kernel/src/cron/pagefind.rs`,
   `crates/kernel/src/routes/{sitemap,item,front,admin_content,admin_dashboard}.rs`,
   `crates/kernel/src/tools/builtin.rs`, `crates/kernel/src/models/item.rs`.
   Tests first: `crates/kernel/tests/item_kinds_listing_test.rs`: a type of
   each kind with one published Live item; every listing (gather, feed,
   search, Pagefind documents, sitemap, `/api/v1/items`, `/items/{type}`,
   autocomplete, MCP list and recent and search, front page, admin content,
   dashboard, plugin `query-items`) returns the content item only (on `main`
   there is no kind, so the test cannot even create the types); a kind 3
   item written by `trovato import` and by config import gets kind 3 and stays
   unlisted; changing an item's type across kinds is refused; `EXPLAIN` of the front page and
   feed statements uses the rebuilt partial indexes.
   Depends on: nothing; may run beside 1 to 4.

6. **The Kind access step (BG11g).** **Built (BG11p6):** `step_kind`
   right after `step_bypass` in `access::decide_item_access` denies every kind
   but content (`AccessStep::KindDeny`), keyed by the row's code
   (`ItemFacts.kind`, read from `item.kind` by every statement that loads an
   item, the gather access columns and the search plugin region); the site
   rule, the plugin region and the group predicate carry the literal
   `item.kind = 0`. The Lean model gains the field, the step and
   `non_content_denied` ("every non-content item is denied to every viewer but
   the administrator", which implies the submission property). Bypass admits the
   administrator alone: the background principal bypasses nothing, so it is
   denied a non-content item too until that kind's rule grants it.
   Scope: `decide_item_access` gains Kind after Bypass, with a deny rule for
   every non-content kind until its part supplies the rule (no such items
   exist before then); the Lean model and its theorems gain the step and the
   "a submission is never visible without a grant, Bypass aside" property; the differential
   test and `access_agreement_test` cover kinds; `view any content` and the
   other role grants proven not to reach a non-content kind.
   Files: `crates/kernel/src/access/{decide,sql}.rs`, `verification/Trovato/Access.lean`,
   `verification/Trovato/AccessTheorems.lean`, `crates/kernel/tests/access_*`.
   Tests first: cases in `crates/kernel/tests/fixtures/access_cases.json` for a
   kind 3 item and a holder of `view any content` (allowed on `main`, since
   there is no kind step), and the Lean differential test.
   Depends on: 5.

7. **The aggregate store (BG11h).** **Built (BG11p7):** `item_aggregate`
   and `item_tag_index` (migration `20261231003402_item_aggregate`),
   `aggregate::apply` called from `content::item_write::apply_row_effects`
   (and before a delete, and after a stage publish moves items made in the
   stage), `tagged` shown on the tags admin screen to holders of `administer
   categories` and used to order it, the tag page read by cursor with no
   total, and `trovato aggregates rebuild [name] [--site]`. The listing index
   is `(tag_id, created DESC, item_id DESC) INCLUDE (tenant_id)`: the keyset
   reads ties newest id first, and the site rides in the index. A
   `has_tag_or_descendants` page keeps the counted path. The text below is
   the part as first planned.
   Scope: `item_aggregate` as specified, `item_tag_index`, `aggregate::apply` called by
   `ItemService` with per kind deltas, `trovato aggregates rebuild`; its first
   consumer is `tagged` (published Live content items per tag) from
   `CategoryReference` deltas, shown to category administrators and used to
   sort tags by use; the tag page drops its `count(*)` and pages by cursor over
   `item_tag_index` (BL-166). If a separate kernel aggregates part has created
   the table first, this part only adds `tagged`, the tag index and the
   rebuild.
   Files: a kernel migration, `crates/kernel/src/aggregate/mod.rs`,
   `crates/kernel/src/content/item_service.rs`, `crates/kernel/src/main.rs`,
   `crates/kernel/src/gather/gather_service.rs` (tag page by keyset over
   `item_tag_index`, no total),
   `AGENTS.md` facts (a new CLI subcommand).
   Tests first: `crates/kernel/tests/item_aggregate_test.rs`: tagging,
   untagging, unpublishing and deleting a post move `tagged` by one each;
   20 concurrent taggings end at 20; `rebuild` restores a hand corrupted row,
   and a tagging committed while `rebuild` holds a key between its count and
   its write (a test barrier) is still in the final value; the tag page reads
   `item_tag_index` by keyset, its `EXPLAIN` visits at most one page of index
   entries for a tag on 100,000 posts at a deep cursor, and an anonymous
   visitor sees no total;
   a tagged post created in a stage counts once its stage is published, and
   a post brought in by `trovato import` counts; the tag page runs no
   `count(*)` (on `main` it does).
   Depends on: 5 (the count is of kind 0).

8. **Comment items: the kind in `ItemService` (BG11i).**
   **Built (BG11p8):** `crates/kernel/src/content/comment_kind.rs`,
   `crates/kernel/src/access/comment.rs`. Differs from the scope below in three
   ways. Hidden ancestors are found by the prefixes of a page's keys, so there
   is no `status <> 1` index. The thread index is partial on `host_id IS NOT
   NULL`, so the foreign key's cascade uses it. And an
   account's erasure deletes its comment items and counts their hosts
   again; the replies to them are then seen by nobody, and tombstones that keep
   them come with the move (part 9), before anything a visitor writes is stored
   here. The shape of a comment item in an account's export is part 9's too.
   Scope: `host_id` and `thread` columns and their partial indexes; the
   `comment` type seeded (title "Subject", `body`, `parent`, `tombstone`, the
   at least one rule, `max_length` 255); `ItemService` create, update and
   delete for kind 1 (host, parent, open check, thread allocation under the
   aggregate row lock, status with the trust ladder, counts `public` and
   `all`); the comment Kind rule (today's rule exactly, `tap_comment_access`);
   tap shims with the old payload; keyset thread reads (oldest, newest, flat,
   hidden subtrees) as new functions. The routes still use the `comment`
   table; nothing is migrated yet.
   Files: a kernel migration, `crates/kernel/src/content/comment_kind.rs`,
   `crates/kernel/src/content/item_service.rs`, `crates/kernel/src/access/decide.rs`.
   Tests first: `crates/kernel/tests/comment_items_test.rs`: create a thread
   of comment items through `ItemService`; keys sort into thread order; a
   reply to another host's comment is refused; 20 concurrent replies to one
   parent get 20 distinct keys; a hidden parent hides its subtree, also on a
   page that starts inside that subtree; deleting a comment deletes its
   subtree and moves the counts by the subtree's size, and a reply posted
   concurrently to a comment being deleted is either refused or deleted with
   it, never orphaned; a newest first page of a root with 100,000 replies
   reads at most one page of rows and the next page resumes inside it; the
   lock hold of 20 concurrent inserts on one host is measured and recorded;
   counts
   follow status changes; a recording plugin receives `tap_comment_insert`
   with exactly today's JSON keys; the access cases of today's comment rule
   pass on comment items. Fails on `main`: no kind 1.
   Depends on: 1, 2, 5, 6, 7.

9. **Comments move (BG11j).** **Built (BG11p9):** the migrations
   `20261231185516` to `20261231200626`, `crates/kernel/src/content/comment_kind.rs`,
   `crates/kernel/src/services/comment.rs`, tests
   `crates/kernel/tests/comment_move_test.rs`. It was split otherwise than below:
   first every statement on the table behind the model and the service, then the
   move with erasure and spam. Decided on the way:
   - The readers of `item.comment_count` stay, though the column goes: the front
     page, a theme's list rows, "Most discussed this week" and a gather row read
     the `public` count of `item_aggregate` by its primary key in the statement
     they had.
   - That count follows the thread, so a published reply under a hidden comment
     is no longer counted. It is the one number that differs after the move.
   - The spam verdict is saved with `expected_revision_id`, and only over the
     subject, the body and the status that were judged.
   - The view `comment` is the gather base of that name, under the old columns,
     so a stored gather and the one `trovato_comments` seeds needed no rewrite.
     An item gather of `kinds: ["comment"]` listed nothing then: the site rule in
     SQL admits no comment. It lists them since BG172, each decided by the comment
     rule after it is read, with the items they are on read once a batch.
   - A thread is paged by number up to 200 pages, and by first and next links
     past them. The moderation screen shows up to 200 pages.
   - 100,000 comments, half of them replies, moved in 28 seconds.
   Scope: the `_incompatible_` batched migration from `comment` to items
   (ids kept, thread keys from the old tree, one revision each, counts
   rebuilt, `item.comment_count` and its trigger dropped, the `comment` table
   replaced by a read only view); `CommentService` becomes a facade over
   `ItemService` and the new reads; item page, `/comment/{id}`, API, admin
   moderation and import on items; `?page=N` to cursor 301s; JSON comment
   writes run `tap_form_validate`; `require_subject_or_body`,
   `NoSubjectOrBody`, `SUBJECT_MAX_CHARS`, `subject_too_long`,
   `validate_subject` and their callers deleted; `trovato_spam` moves to
   `item-api` and classifies subject and body; erasure on comment items;
   `UPGRADING.md` downtime note.
   Files: a kernel migration, `crates/kernel/src/models/comment.rs` (most of it
   deleted), `crates/kernel/src/services/{comment,user_erasure}.rs`,
   `crates/kernel/src/routes/{comment,admin,item}.rs`, `crates/kernel/src/import/comment.rs`,
   `plugins/trovato_spam/`, `plugins/trovato_comments/migrations/` (the seeded
   gather), `docs/tutorial/part-06-community.md`.
   Tests first: rewrite `crates/kernel/tests/comment_subject_or_body_test.rs`
   to assert the generic `at_least_one` code and message through the form,
   the JSON API, import and plugin `save-item`; a migration test seeding 3
   level threads in the old table on a fresh database and asserting ids,
   order, status, counts and URLs after, with a thread larger than one
   batch whose replies' ids sort before their parents'; a comment whose id
   equals an existing item's id stops the migration naming it; `?page=N` up
   to 200 answers 301 to the right cursor and a larger N to the first page;
   a site setting `min_length` 10 on
   `body` refuses a short comment through every path (impossible on `main`);
   `trovato_spam`'s verdict fires `tap_comment_update`; an `UPDATE` through
   the `comment` view is refused; a stored gather on the `comment` base
   returns the same rows before and after.
   Depends on: 8. Split if the agent's first hour shows it will run over:
   the move of reads and writes is one part, erasure and spam a second.

10. **Comment fields and forms (BG11k).** **Built (BG11p10):**
    `crates/kernel/src/content/comment_fields.rs`,
    `crates/kernel/src/routes/comment_fields.rs`, tests
    `crates/kernel/tests/comment_fields_test.rs`,
    `crates/kernel/tests/comment_fields_access_test.rs`,
    `crates/kernel/tests/comment_field_links_test.rs` and
    `crates/kernel/tests/comment_types_per_site_test.rs`. How it works is in
    [Design-Content-Model.md](Design-Content-Model.md#comment-items). Decided on
    the way:
    - A content type names one comment type. A comment keeps the type it was
      made with, and a reply takes the type its host names now.
    - The subject and the body keep the elements and messages they had, so a
      comment type without fields of its own gives the HTML it gave.
    - A form with added fields is posted by the browser. The script that posts a
      comment without leaving the page sends the subject and body alone, so it
      leaves such a form to the browser.
    - A field an older comment never had is not asked of its edit, though it is
      required.
    - A gather that chooses comments by a field its viewer may not see, or reads
      it through a join of `item`, finds no comment of the type that hides it.
    - A content type names a comment type of its own site. Only the main site
      makes one; a site changes those it has.
    - Files and media are not offered on a comment type.
    Scope: comment forms built by `FormBuilder` from the comment type (form
    ids kept); the field UI for comment types; `settings.comment_type` on
    content types; extra comment fields in the thread templates, the API JSON
    (under `fields`) and the shim payload.
    Files: `crates/kernel/src/routes/{comment,admin_content_type}.rs`,
    `templates/elements/comment-single.html`, `templates/admin/`.
    Tests first: `crates/kernel/tests/comment_fields_test.rs`: add a required
    `rating` Integer field with `min` 1 `max` 5 to the comment type in the
    admin; the comment form renders it, refuses 6, saves 4, the thread shows
    it and the API returns it. Fails on `main`.
    Depends on: 3, 9.

11. **Comment search entries (BG11l).**
    **Built (BG11p11):** `crates/kernel/src/search/entries.rs` and nine migrations from
    `20270102202604_search_index_without_comments.sql`. Differs from the scope below in six
    ways. A search goes word by word over the post and its comments together
    ([Search](#search)): the union of two searches this part first drew missed a post whose
    words are divided between the two. The static index still queues the host once
    for a comment write, because a page of the static index holds its comments; only the
    database search stops touching the host. The entries of the replies to a hidden
    comment are made in its own transaction, and by cron above 10,000 of them,
    not by the search index queue. Everything in a comment weighs D, and
    a post with every word itself comes first. A comment mode that a type hides leaves its
    comments out of search now, as it did only on the item itself. And a comment type
    has no search settings screen.
    Scope: the host fold removed from `item_search_vector`; the comment
    branch of the search union with its partial GIN; the incremental index
    queue entries for a comment write limited to the comment.
    Files: a kernel migration, `crates/kernel/src/search/mod.rs`,
    `crates/kernel/src/cron/search_index.rs`.
    Tests first: `crates/kernel/tests/comment_search_test.rs`: a word only in
    a published comment finds the host; only in a spam comment, nothing; only
    in a published reply under an unpublished parent, nothing, and after the
    parent is published again, the host; a
    host the viewer cannot see is not found through its comment; writing a
    comment on a host with 10,000 comments enqueues one row, not the host
    rebuild: the queued row is the comment's id and the host's row and
    `search_vector` are not rewritten by the comment write (on `main` the
    trigger queues the host and recomputes its vector over the whole
    thread).
    Depends on: 9.

12. **Tag items: the kind in `ItemService` (BG11m).**
    **Built (BG11p12):** `crates/kernel/src/content/tag_kind.rs`,
    `crates/kernel/src/access/tag.rs`. Differs from the scope below in five
    ways. `item_tag_parent(tag_id, parent_id, tenant_id)` is a new table,
    written from the `parent` field by `apply_row_effects` for every writer of
    a tag row; `category_tag_hierarchy` is untouched, and part 13 moves its
    rows. A change of parents locks the category's row before it reads the
    tree, so no cycle is stored, not by two changes at once either; a parent
    must be a tag of the same category on the same site, and the category's
    `hierarchy` gives how many. The three partial indexes are on
    `category_id IS NOT NULL` (kept to tags by the check
    `item_category_of_kind`), not `kind = 2`, and lead with
    `(category_id, tenant_id)`: the foreign key's cascade asks for
    `category_id = $1` alone, and every read keeps its site. The tag rule is
    today's category rule, which reads no `access content`: a published tag
    of a site wide category is seen by anyone, and the term permissions
    (`create category terms` and the others) write a site wide category's
    tags, as the categories admin admits. And the term taps already fired on
    `main` (B611a); tag item writes send them with the same payload. A tag has
    no author: the anonymous account stands in. A write to an owned category
    names its owner as the owner route does, by the route's key
    (`NewTag::owner_key`), which the owner plugin resolves; a write that names
    none asks with the stored owner id. A tag write is otherwise judged as
    every item write: the fields its writer may not edit are kept, no file the
    writer may not view is attached, and the fields are checked again against
    the locked row. Every tag write locks the category before the tag's row,
    config import too. A tag is translatable, as the translation kind (BG167)
    holds. The text below is the part as first planned.
    Scope: `item.category_id`, the `tag` type seeded, `category.tag_type`,
    the `parent` field and `item_tag_parent` written in the transaction,
    the slug and ordering indexes, the tag Kind rule (today's category rule,
    `tap_vocabulary_owner_access`), `tap_categories_term_*` dispatched.
    Files: a kernel migration, `crates/kernel/src/content/tag_kind.rs`,
    `crates/kernel/src/content/item_service.rs`, `crates/kernel/src/access/decide.rs`.
    Tests first: `crates/kernel/tests/tag_items_test.rs`: tag items with
    several parents in a hierarchy 2 category; a parent from another category
    refused; a duplicate slug refused; descendants through `item_tag_parent`;
    a recording plugin receives `tap_categories_term_insert` (it fired on
    `main` already, from the tag writers of B611a; the test holds the tag
    item writes to the same payload); an owned category's access answer
    applies.
    Depends on: 1, 5, 6, 7.

13. **Tags move (BG11n).**
    **Built, first half (BG11p13):** the move, in the three
    `*_incompatible_tags_into_items*` migrations, and every reader and writer of
    tags but the tag admin forms. Differs from the scope below in four ways.
    `category_tag_hierarchy` is dropped, not renamed: nothing reads it for the
    stages, which have no parents. A view of that name and its columns over
    `item_tag_parent` takes its place, a root with one row of no parent, and
    `category_tag` keeps the stage rows alone (a check refuses any other). A
    gather, a `query.run` and the `category_term` record type that name
    `category_tag` read `category_tag_rows`, a view of the tag items and the
    stages under the old columns (`gather::joinable::sql_table`), rather than
    a rewrite to a gather over the items: the stored definitions, the old
    column names and the stages all answer through it. The release before
    stored a parent link without a cycle check, so the move cuts the link that
    closes each cycle (walking up from each tag in id order, the link back to a
    tag of the walk), lists it in a notice and in the tag's revision log, and
    moves every other link as it is, a parent in another category or in a flat
    category included: `row_effects` judges a parent field only when a write
    changes it. And the tag items are written by `CategoryService`, config
    import and `trovato generate` through one core in `content::tag_kind`
    (`insert_tag_item`, `edit_tag_item`, `delete_tag_items`), the one
    `ItemService`'s tag writes use once they have judged the writer, so a
    category's delete takes its tags in one transaction with the tag delete's
    code.
    **Built, second half (BG11p13):** the tag admin forms keep their ids
    (`category_tag_form`, `category_tag_delete_form`) and their own elements
    for the label, description, slug, weight and parent, under the names they
    had, and add every other field of the category's tag type as `FormBuilder`
    builds it for an item form, with the field modes of the viewer; the
    submission builder reads those back. A save is `ItemService::create_tag`
    or `update_tag` (the added fields in `NewTag::fields` and
    `TagChange::fields`), so the type's field checks judge it, a refused value
    shows beside its field, the tag rule decides the writer (with the owner
    route's key on an owner's screens) and the label, the parents and the
    fields are one revision and one `tap_categories_term_update`; the edit
    form links to `/item/{id}/revisions`. `/item/{id}` of a tag with no page
    of its own answers 301 to its category's tag list for a viewer who may
    open it, and 404 to anyone else, as before; the JSON address keeps its
    404. A tag's config file carries its added fields under `fields`, only
    when it has any; an import judges them with `item_checks::check_write`
    before anything is written, rewrites the ids they name when it copies the
    set into a site, and leaves them as they are for a file without the key.
    The parent selector shows a tag's first parent; a save that leaves it
    there keeps every parent (`TagChange::parent_ids` is `None`), so a second
    parent and one of another category survive an edit. The added fields are
    built by the item form's own builder
    (`item_form::field_builder`), so a Media field offers the media the editor
    may choose and a reference shows its title. They have no "add another" of
    their own on the tag form: a repeating multi value field shows its stored
    values and an empty slot while it has room, and a List or Media field of
    several values is one control, as on every item form. A workflow stage
    stays a row of `category_tag`: its form has no added fields and no
    revisions link.
    Scope: the batched `_incompatible_` migration of every non-stage
    `category_tag` row to tag items (ids kept, one revision each, counts
    rebuilt), `category_tag_hierarchy` re-pointed and renamed, stage rows
    left; `CategoryService` reads and writes tag items; the `category_term`
    record type rewritten to a tag gather; the tag admin forms built by
    `FormBuilder` with the tag type's fields; API JSON unchanged; a tag's
    `/item/{id}` 301.
    Files: a kernel migration, `crates/kernel/src/gather/category_service.rs`,
    `crates/kernel/src/models/category.rs`, `crates/kernel/src/content/record_type.rs`,
    `crates/kernel/src/routes/{admin_taxonomy,category}.rs`, `docs/design/Design-Content-Model.md`.
    Tests first: a migration test seeding categories with a graph of tags and
    tagged items, asserting ids, slugs, parents, `has_tag_or_descendants`
    results and the API JSON byte for byte before and after; a stored gather
    joining `category_tag` and `category_tag_hierarchy` returns the same rows
    after; a field added to
    the tag type shows on the tag form and saves (impossible on `main`).
    Depends on: 3, 12.

14. **Profiles as items (BG11o).**
    Scope: the `profile` type seeded with the notification preference fields;
    created in the account's own transaction; the batched migration
    creating one per existing account; `settings.visibility` per field in
    field access, gathers, search, the API, MCP and the data export;
    `/user/{id}`, `/users/{name}` and `/user/profile` on the profile item;
    the Kind rule for profiles; erasure; the B292 branch's people directory
    and screens reused where they fit.
    Files: a kernel migration, `crates/kernel/src/content/profile_kind.rs`,
    `crates/kernel/src/services/{user,user_erasure}.rs`,
    `crates/kernel/src/routes/{user_profile,user_data_export}.rs`,
    `crates/kernel/src/access/decide.rs`, `templates/user/`.
    Tests first: `crates/kernel/tests/profile_items_test.rs`: registering
    creates exactly one profile; a second profile, and a second type of kind
    `profile`, are refused; profiles never appear in search; a `private` field is
    absent for another viewer on the page, in a gather row, in search, in the
    API and in MCP and present for the owner; `digest_frequency` saves from
    `/user/profile`; a profile never shows on another site than its
    account's; erasure leaves no profile revision. Fails on
    `main`.
    Depends on: 1, 3, 5, 6.

15. **Batch executor for gathers (BG11p).**
    Scope: a generic executor that runs a stored gather by keyset cursor in
    queue jobs of bounded size, writing to a private file and reporting
    through the existing `batch` progress tracker; the file downloadable once
    by its requester. Dropped if another run has built it.
    Files: `crates/kernel/src/batch/`, `crates/kernel/src/gather/`, a route.
    Tests first: `crates/kernel/tests/gather_batch_test.rs`: a 25,000 row
    gather runs in jobs of at most 1,000 rows, the file holds every row once,
    another user cannot download it, and no statement uses `OFFSET`.
    Depends on: nothing.
    Built: [the batch executor for gathers](gather-batch-executor.md).

16. **Gather CSV output (BG11q).**
    Scope: `DisplayFormat::Csv` (an addition): a header from the gather's
    projected fields, values rendered as text (escaping per RFC 4180, cells
    starting with `=`, `+`, `-` or `@` prefixed against formula injection),
    run on the batch executor; field access applied per row.
    Files: `crates/kernel/src/gather/{types,gather_service}.rs`.
    Tests first: `crates/kernel/tests/gather_csv_test.rs`: a gather with a
    private field and a `=SUM(...)` value exports the escaped value and not
    the private field. Fails on `main`: no CSV.
    Depends on: 15.

17. **The form builder (BG11r).**
    Scope: kind `form` types created in the field UI; the form settings;
    `/form/{type}` through `FormBuilder`, `FormService` and `ItemService`;
    submissions written with status 0 on Live; the submit permission per form;
    limits, open and close dates; notification mail through the queue in the
    save transaction; the form Kind rule; `submissions` counts.
    Files: `crates/kernel/src/content/form_kind.rs`,
    `crates/kernel/src/routes/{form_builder,admin_content_type}.rs`,
    `crates/kernel/src/access/decide.rs`, `templates/`.
    Tests first: `crates/kernel/tests/form_builder_test.rs`: build a form in
    the admin with a required email and a `required_when`; an anonymous
    visitor submits when granted and is refused when not; the 4th submission
    over a quota of 3 is refused and deleting one frees a place; a signed in
    submitter with 50 submissions from earlier windows submits under a per
    user limit of 1 per day, and the per user check's `EXPLAIN` visits no
    expired row; two anonymous visitors from different
    addresses under a per user limit of 1 both submit, and an anonymous
    visitor granted `view own` sees no submission; submissions on two sites
    count toward each site's own `limit_total`; the submitter copy goes only
    to a signed in submitter's account address; a closed form refuses; one
    notification mail is queued;
    the submission is absent from every listing of the kinds test and from
    `/item/{id}` (404) for a holder of `view any content`. Fails on `main`.
    Depends on: 2, 3, 5, 6, 7.

18. **Submissions admin and export (BG11s).**
    Scope: the submissions list (keyset), view, delete, bulk delete,
    the retention sweep over `retention_days` (a cron job, batched), CSV export through the gather CSV
    output; the per form view and delete permissions.
    Files: `crates/kernel/src/routes/admin_form_submissions.rs`, `templates/admin/`.
    Tests first: `crates/kernel/tests/form_submissions_admin_test.rs`: a
    holder of `view contact submissions` lists and exports; a holder of
    `administer content` without it gets 403; an expired submission is swept;
    the export of 25,000 submissions holds them all. Fails on `main`.
    Depends on: 16, 17.

19. **Contact form on the builder (BG11t).**
    Scope: `trovato_contact` ships `item_type.contact.yml` (kind `form`) as
    default config and its `/contact` route becomes an alias of
    `/form/contact`; mail to the site contacts as today; submissions stored
    and kept 30 days by default; `trovato_captcha` gains `tap_form_alter` so
    it protects the contact form and any builder form that names it; the
    "target" notes in the content model doc, tutorial part 6 and the
    migrator doc removed if every earlier part has landed.
    Files: `plugins/trovato_contact/`, `plugins/trovato_captcha/`, docs.
    Tests first: `crates/kernel/tests/contact_form_test.rs`: a contact post
    stores one submission, queues one mail and appears in the submissions
    list; a post without a captcha token is refused when captcha is enabled
    (accepted on `main`, since the token is never rendered).
    Depends on: 18.

20. **Stages for tags, comments and profiles (BG11u).**
    Scope: a save of a tag, comment or profile item in a stage becomes a
    stage revision like a content item's (`stage_item_revision`), and a new
    one an item on that stage; the publish plan's item steps cover them; tag
    hierarchy edges, thread keys, aggregate deltas and unique claims are
    applied at publish through `apply_row_effects`; the Live only refusal is
    removed for those three kinds. Submissions stay Live only.
    Files: `crates/kernel/src/stage/{plan,execute}.rs`,
    `crates/kernel/src/content/{item_service,item_write}.rs`.
    Tests first: `crates/kernel/tests/stage_non_content_kinds_test.rs`: a tag
    renamed and a new tag added in a stage are invisible on Live until the
    publish and then both appear with the right parents and counts; a comment
    edited in a stage keeps its Live text on Live until publish; a submission
    saved while reading a stage lands on Live. Fails before this part, which
    refuses the stage saves.
    Depends on: 9, 13, 14.

Twenty parts, about 1.5 to 2 hours each: roughly 37 hours of agent work.
Parts 1, 5 and 15 have no dependencies and can start at once.

## Where each requirement is answered

| Requirement | Section |
|---|---|
| Comparison and "required when" rules | [Rules across fields](#rules-across-fields), part 2 |
| The unique field part and the upsert's index shape | [Unique fields](#unique-fields), part 4 |
| Notification preference profile fields | [Notification preferences](#notification-preferences), part 14 |
| The record types decision | [Record types stay](#record-types-stay) |
| The aggregate store for counters | [Maintained counts](#maintained-counts-the-aggregate-store), part 7 |
| Submissions export through the gather CSV output | [Submissions admin and export](#submissions-admin-and-export), parts 15, 16, 18 |
| Kinds and listing exclusion | [Item kinds](#item-kinds), part 5 |
| Generic validation and the comment rules | [Generic field validation](#generic-field-validation), parts 1 to 3, 9 |
| Partitioning | [Partitioning: no](#partitioning-no) |
| Security of submissions, comments, profiles | [Access and privacy](#access-and-privacy) |
| Tap compatibility | [Plugin API compatibility](#plugin-api-compatibility) |
| Migrations and URLs | [Upgrades](#upgrades) |
| Config import and admin edits | [Editable types](#editable-types) |
| Constraints on BG15 | [Constraints on later work](#constraints-on-later-work) |
| Stages for the moved kinds | [Item kinds](#item-kinds), part 20 |
