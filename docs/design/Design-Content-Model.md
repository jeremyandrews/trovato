# Trovato Design: Content Model

Content in Trovato is an item: one row with its fields in a single JSONB
column, a revision row for every save, a stage that says who sees it, and
category tags that classify it. This page describes how those parts are
stored and how a save moves through them. The shape follows one choice: keep
every custom field in one column so that loading an item never joins a table
per field.

> **Target model.** This page describes the code as it is. Comments, category
> tags and form submissions are moving into the item model with
> fields and generic field validation, as designed in
> [everything-is-an-item.md](everything-is-an-item.md). Until those parts land,
> the comment and category sections below describe the current code, and that
> document describes the target. Field constraints (part 1 of its plan), rules
> across fields (part 2), the admin screens and editable types (part 3) and
> unique fields (part 4a) are in the field validation section.

---

## Items and the content type system

### Why fields live in JSONB

A system that lets a site add custom fields to any kind of item needs
somewhere to put them. A table per field means that loading an item joins
every table that holds one of its fields, and that cost grows with each field
a type gains. Trovato stores all custom fields of an item in one JSONB column,
`item.fields`, so a load is one row read. A GIN index on the column
(`idx_item_listed_fields`) serves containment queries. Comparisons on a single field
are served by the field indexes in the [Gather query engine](Design-Query-Engine.md#indexes-for-field-queries).

The trade is the reverse of a table per field. Loading is cheap, and a
filter or sort on one field needs an expression index, which the kernel builds
for fields a site marks as filterable.

### Tables

| Table | Holds |
|---|---|
| `item_type` | One row per content type: `type` (the machine name, the primary key), `label`, `description`, `has_title`, `title_label`, `plugin` (the plugin that declared it) and `settings` (JSONB). And `kind`, the name of a row of `item_kind` (`content` by default), set when the type is created. |
| `item` | One row per item. |
| `item_revision` | One row per saved version of an item. |

The field definitions of a type are not rows of their own. They are the
`fields` array inside `item_type.settings`, each entry a `FieldDefinition`
from `trovato-sdk` (name, `FieldType`, label, required, cardinality and
settings). A plugin declares them from `tap_item_info`; an administrator edits
them on the content type screens; `config export` and `config import` carry
them with the type.

`item` has these columns:

| Column | Type | Meaning |
|---|---|---|
| `id` | UUID | UUIDv7 primary key. |
| `current_revision_id` | UUID | The revision the row currently shows. |
| `type` | VARCHAR(32) | References `item_type(type)`. |
| `title` | VARCHAR(255) | The title. |
| `author_id` | UUID | References `users(id)`. |
| `status` | SMALLINT | 0 unpublished, 1 published; for a comment also 2 pending and 3 spam, which a check constraint keeps out of every other kind. |
| `created`, `changed` | BIGINT | Unix timestamps. |
| `promote`, `sticky` | SMALLINT | Front page and list placement flags. |
| `fields` | JSONB | The custom fields. |
| `search_vector` | tsvector | Full text search column, kept by database triggers. |
| `stage_id` | UUID | References `category_tag(id)`: the stage the row is on. |
| `language` | VARCHAR(12) | References `language(id)`, default `en`. |
| `item_group_id` | UUID | Ties the copies of one logical item together. |
| `filter_values` | JSONB | A copy of the filterable fields, kept by a trigger. |
| `comment_mode` | TEXT | A per item override of the type's comment setting. |
| `retention_days` | INTEGER | A per item retention period. |
| `tenant_id` | UUID | The site the row belongs to. |
| `kind` | SMALLINT | What the item is: 0 content, 1 comment, 2 tag, 3 form submission, 4 profile, 5 media, 6 tile, 7 menu link, 8 translation. A copy of its type's kind, set by a database trigger. |
| `host_id` | UUID | A comment's host, the item it is on, or a translation's original. References `item(id)` and goes with it. NULL for every other kind, which a check (`item_host_by_kind`) holds. |
| `menu_name` | VARCHAR(64) | The menu a menu link item is in, by the name of its `menu` record. NULL for every other kind, which a check holds. |
| `thread` | TEXT | A comment's place in its host's thread: one segment per level joined by `.`, so that keys sort into thread order. NULL for every other kind. |
| `category_id` | VARCHAR(32) | A tag's category. References `category(id)`, and goes with it. NULL for every other kind, which a check constraint keeps. |

### Item kinds

Content, comments, category tags, form submissions and user profiles are all
items in the one `item` table, told apart by a kind. A type has a kind
(`item_type.kind`, a name), and each item row carries a copy of it as a code
(`item.kind`) so that a listing filters without joining `item_type`:

| `item_type.kind` | `item.kind` |
|---|---|
| `content` (default) | 0 |
| `comment` | 1 |
| `tag` | 2 |
| `form` | 3 |
| `profile` | 4 |
| `media` | 5 |
| `tile` | 6 |
| `menu_link` | 7 |
| `translation` | 8 |

The kinds are rows of a global `item_kind` registry table (`code`, `name`, `searchable`; no `tenant_id`), not code: a kind is registered by inserting one row, and `item_type.kind` is a foreign key to `item_kind.name`. The first five above are seeded by the item kinds migration; `media` is one more row, inserted by its own migration (BG15 part 2a), and so are `tile` (BG15 part 13), whose eight types the kernel seeds, `menu_link` (BG15 part 18), whose type `menu_link` the kernel seeds, and `translation` (BG167) with its type `translation`.

A **profile** (BG11 part 14) is made by the kernel with its account and deleted
with it: every person's account has one, a service account and the anonymous one
have none. Its type `profile` is the one type of the kind, to which a site adds
fields. It is on its account's site, its author is the account and never changes
(`UNIQUE (author_id) WHERE kind = 4`), and it holds no name, address, password or
state of the account. It is never among what the account wrote: no listing,
count, export of posts or change of author meets it.

A field of the profile type has one setting more than another field, `visibility`:
`public` (whoever may see the profile), `members` (of them, who is signed in) or
`private` (the person and holders of `administer users`), which is also what a field
without the setting is. It is applied where every field access is decided, before a
limit of the field and before `tap_field_access`, which can narrow it and never open
it. The page `/user/{id}` shows the fields, and `/user/profile` edits them with the
account.

A `BEFORE INSERT OR UPDATE OF type, kind` trigger on `item` sets `kind` from the
type, whatever the writer sent, so the writers that bypass `ItemService`
(`trovato import`, config import, `trovato generate`, a stage publish) cannot
store a submission as content. Changing an item's type to a type of another
kind is refused, and so is changing a type's kind once it has items (a
`BEFORE UPDATE OF kind` trigger on `item_type`). A plugin declared type is
always `content`; a site's own type is content. `item_search_vector` returns an
empty vector for a kind whose `item_kind.searchable` is false (all but `content` and `comment` as seeded).

Every listing of the site's content (gathers, feeds, search, the sitemap, the
static index, autocomplete, the dashboard, the listings in `models::Item`)
returns content only unless it asks for another kind. The predicate is the literal SQL text
`kind = 0` (`content::kind::listable_predicate()`), never a bound parameter, so
a generic plan can still prove a partial index; it is added beside the site
filter, never instead of it. A load by id, and a count that must include every
kind (deletion, erasure, a type's item count before the type is deleted), are
not listings and stay unfiltered. The indexes that only serve listings
(`idx_item_listed_*`) leave translations out: PostgreSQL uses one where the
statement itself says `kind = 0`, `kind <> 8` or `kind NOT IN (1, 4, 7, 8)`, so a
listing always says one of them. The design is in
[everything-is-an-item.md](everything-is-an-item.md#item-kinds), with
[every statement over `item`](everything-is-an-item.md#every-statement-over-item)
and why it is a listing or not.

Three more things are content's alone:

- **The address.** `/item/{id}` answers 404 for another kind, or 301 to the
  address of a comment, a tag or a profile when the viewer may open it.
- **The item taps.** A plugin hears of content, and of another kind only when
  its manifest names it in `item_tap_kinds`
  ([plugin-development.md](../plugin-development.md#items-of-other-kinds)).
- **Stages.** A save in a stage, or a move to one, of an item of another kind
  is refused with a message that names the kind (`content::kind::LiveOnly`):
  on the form, 409 from the API, a conflict from MCP and
  `ERR_ITEM_INVALID_FIELDS` from a plugin's `save-item`.

### Comment items

A comment is an item of the kernel's type `comment` (kind
`comment`, code 1): its title is the subject, its fields are `body`, `parent`
(the comment it answers) and `tombstone`, and it needs a subject or a body.
`ItemService::create_comment`, `update_comment`, `delete_comment` and
`comment_thread` (`crate::content::comment_kind`) are its operations. A generic
create refuses the type, because a comment needs its host; so does config import.
`trovato import` takes comments as records of their own type. Comment items are Live only, are in no listing, and
fire the comment taps, never the item taps. A comment type is not offered where
content types are listed: the content types screen lists it apart, as a
comment type.

A site may give comments fields of its own
(`crate::content::comment_fields`):

- A comment type is an item type of kind `comment`. `comment` is the one the
  kernel ships; an administrator of the main site makes others at
  **Structure > Content types**, and gives any of them fields and rules on the
  screens a content type has.
- As with every item type, each site has its own. A site's owner changes the
  comment types the site has, for that site alone, and puts `comment` back as
  shipped there. A type a site writes itself is a content type, so its owner
  makes no comment type: a new site gets a copy of each the main site made, and
  `trovato site adopt-template` gives one to an older site.
- `item_type.settings.comment_type` of a content type names the type of the
  comments on its items, `comment` when it is absent. It is a type of the same
  site: any other name is refused when the content type is saved, in the admin
  and by config import, a content type a site adopts brings the comment type it
  names, and a comment type that a content type names is not deleted. Changing it is for new comments: an older one keeps its type and its
  fields, so one thread may hold comments of two types. A reply takes the type
  its host names now, not its parent's.
- The subject and the body keep their place, names and messages. The fields the
  type adds come after the body, in the type's order, on the comment, reply,
  edit and moderation forms, and are checked, limited to roles, drawn and
  formatted as the fields of any item are.
- `body`, `parent` and `tombstone` are the kernel's: they cannot be edited or
  deleted there, and `parent` and `tombstone` are shown nowhere. A field may not
  take the name of a control of the comment form (`subject`, `parent_id`,
  `status` and the like), and a media, file or page builder field is not offered.
- A required field added later is not asked of the comments made before it: an
  edit that leaves it empty is saved.
- A gather over comments drops an exposed filter or a sort on a field its viewer
  may not see. One that chooses comments by such a field itself, in a filter a
  visitor cannot change or in a relationship, or that reads one through a join
  of `item`, finds no comment of the type that hides it: the rows, their order
  and their number are the same whatever the field holds.
- A link of a comment to an item is shown only to those who may open the item: in
  the thread, in the API, in the edit form, in a gather's row and in an export. In
  the edit form such a field is empty and not asked for, as one the comment never had.
  Where a gather reads the field without a reader to ask about (a filter, a sort, a
  part of the value such as `fields.see.title`, a join of `item`, an include matched
  by it, the choices of a filter), a `Link` field of a comment that names an item
  reads as empty for
  everybody, an administrator too, also when everybody may open the item. A link to
  an address is read there as any value is. A filter or a sort on the whole of
  `fields` finds no fields in a comment that holds a link to an item, or a value left
  under a name its type has no field for. A `Link` field of a profile is read by the
  same rule (`gather/item_links.rs`); the links of content are found as they are stored.
- A comment saved by somebody who may not open an item it links to keeps the link:
  a field left out or cleared stays as it is, and a new value takes the place of the
  link. So does a link to an item that is gone. An empty value for a link field in
  which its writer is shown nothing is taken as not sent, whether a link is there or
  not, so the answer is the same and the stored comment keeps what it has by the time
  it is written. A form remembers the links it showed, for its own comment alone, and one
  that comes back as it was, or empty where none was, is no change, whoever may open the
  item by then: a link to an item never becomes the item's address. A field emptied in
  the form takes away the link it showed while its item is still open to the writer: one
  whose item was hidden or deleted since stays, and so does another link stored since. A
  new text for that link is saved alike whether its item is hidden by then or gone, and a
  field its condition hides is not written. A link somebody else stores while a save waits stays, unless the save has
  a new one of its own. No answer tells of the link: the rules across fields judge the
  comment as its writer sees it, and the link sent as it is stored is a value like any
  other.
- A name a comment type has ever used for a `Link` is never another kind of field on
  that type, whatever its comments hold. The table `comment_link_name` remembers the
  names, and a trigger on the types writes and reads it, so the field screens, a
  config import, an adopted template, putting the type back as shipped, deleting a
  site's copy and plain SQL are refused alike, with a message that says so. A site's
  type is held to its own names and those of a type every site reads, and such a type
  to every site's. A template is the main site's own type: its names are that site's,
  and no other site minds them. The upgrade also remembers the names under which a
  comment, or a past version of one, held a link to an item before. The names go with
  their site, and when their site reads no type of that name any more.

`CommentService` is a thin layer over these operations for the routes, the
moderation screen, mail and votes. `comment`, the name of the table comments
were in, is a view with its columns that refuses every write. Each
comment has a search entry of its own, by which a search finds its item. See part 9 of
[everything-is-an-item.md](everything-is-an-item.md#comments-as-items).

### Tag items

Every category tag but the workflow stages is an item of the kernel's type `tag` (kind
`tag`, code 2) in its category (`item.category_id`; a category names its tag
type in `category.tag_type`, `tag` by default): its title is the label, its
fields are `description`, `weight`, `slug` and `parent` (the tags of the same
category it is under). `ItemService::create_tag`, `update_tag`, `delete_tag`,
`tag_by_slug`, `tags_in_order`, `tags_by_prefix`, `tag_children` and
`tag_and_descendant_ids` (`crate::content::tag_kind`) are its operations. A
generic create refuses the type, because a tag needs its category; a generic
edit or delete of a tag item is the tag's. `CategoryService` and the tag model
(`models::Tag`) read and write tag items behind the signatures they had, through
the same write (`tag_kind::insert_tag_item`, `edit_tag_item`,
`delete_tag_items`), and deleting a category deletes its tags with it in one
transaction. The tags of `category_tag` moved to items in part 13 of
[everything-is-an-item.md](everything-is-an-item.md#tags-as-items), with their
ids: `category_tag` holds the workflow stages alone, `category_tag_hierarchy` is
a view of the tags' parents with its columns, and `category_tag_rows` a view of
the tag items and the stages under the columns of `category_tag`, which a
gather or a plugin's read naming `category_tag` reads.

A category's tag type may have fields beyond a tag's own
(`tag_kind::OWN_FIELDS`). The tag admin form adds them as `FormBuilder` builds
them for any item form, and saves them with the tag through `create_tag` and
`update_tag` (`NewTag::fields`, `TagChange::fields`), judged by the type's field
checks; a tag's config file carries them under `fields` when it has any.

`item_tag_parent` holds one row per tag and parent, an index of the `parent`
field written by every writer of an item row in the write's own transaction
(`content::item_write::apply_row_effects`), so an import follows the same rules
as the service: a parent is a tag of the same category on the same site, a
flat category takes none and one of `hierarchy` 1 at most one, and no change
makes a tag its own ancestor. A write that changes a tag's parents first locks
its category's row, then reads the tree. A slug is unique in its category on
its site (`idx_item_tag_slug`), refused as the `unique` code of the `slug`
field. Deleting a tag leaves its children, without it as a parent, and the
items holding it, and its count. Tag items are Live
only, are in no listing, and fire the category tag taps with today's payload,
never the item taps.

### Media items

A media object (an image, a document, a video, an audio file, a remote video)
is an item of a type of kind `media`. Its title is the media name, filled from
the file name on upload. A media type names its **source** and its source
field in `item_type.settings.media`:

```json
{ "media": { "source": "image", "source_field": "file" } }
```

The sources are a registry in the kernel, `content::media::SOURCES`, each a
plain definition: an id, a label, the kind of its source field (`File`, or a
`Link` holding an absolute `http` or `https` address), the MIME types it
accepts and the metadata fields it writes:

| Source | Source field | Accepts | Metadata |
|---|---|---|---|
| `image` | File | `image/*` | `width`, `height`, `mime`, `filesize` |
| `file` | File | any | `mime`, `filesize` |
| `video_file` | File | `video/*` | `mime`, `filesize` |
| `audio_file` | File | `audio/*` | `mime`, `filesize` |
| `oembed` | Link (external) | none | `provider` (the address's host) |

Every save of a type of kind `media` is checked: it names a known source and a
field of the source's kind. The metadata fields are system fields
(`settings.system` on the field): never on a form, written by the source on
create and whenever the source field changes, and kept as stored otherwise.
An image's width and height are read from its stored bytes with the `image`
crate; a file the reader cannot parse leaves them empty, never an error. The
`trovato_media` plugin ships five default types: `image`, `document`,
`video`, `audio` and `remote_video`. A site adds fields to them in the field
UI and may add media types of its own on any source.

The binary stays in `FileStorage`. A file names its owner in
`file_managed.media_id` (`REFERENCES item(id) ON DELETE SET NULL`, with an
index): a file belongs to at most one media item. Replacing the file in a new
revision uploads a new `file_managed` row owned by the same media item, and
the earlier file keeps its owner. Deleting a file deletes the media item made
for it while that item is untouched (unpublished, with only the revision it
was made with, its current source field holding the file); a media item
someone published or edited stays, and is deleted as an item. Every write
that attaches a file, through a `File` value or by its `/files/` address in a
text (`ItemService`, `trovato import`, config import) calls `content::media::adopt_files` in its
transaction: a file no media item owns gets a new unpublished media item of
the type whose source accepts its MIME type, authored by the file's
uploader, on Live and in the item's site. When no media
type takes the file (`trovato_media` not enabled), the kernel adds the default
type of its family (`image`, `document`, `video` or `audio`) through the SQL
function `media_type_ensure`, so no used file is without a media item. An
uploader with no account on the item's site is replaced as author by that site's
`system` account. A media item's own
source file is its own, never another media item's, and of a MIME type its
source accepts. The usage of a media item is the item reference index: a
`File` value, or a `/files/` address in a text, names the media item owning its
file. A write that takes a file at the same moment as another waits for it:
both lock the file's row. An image's alternative text is its media item's `alt`
field, edited on the media item's form; the file has none. Media items are Live
only for now: a media item's save in a stage is refused, and every writer
puts a new one on Live. `file_managed.media_stage_id` is there for a
replacement made in a stage; nothing sets it yet. Who may open a file follows
from its media item: see
[Serving](Design-Infrastructure.md#serving).

The files of a site older than this were given their media items by the files
move (BG15f, `UPGRADING.md`), so every permanent file has one. A site's items of
`trovato_media`'s old `media` content type became media items of a type `media`,
in place.

Beside the GIN indexes there are B-tree indexes on `type`, `author_id`,
`status`, `created`, `changed`, `stage_id`, `language` and `item_group_id`.

`item_revision` copies `title`, `status` and `fields` for each save, with
`author_id`, `created`, a `log` message, a `moderation_state` (`draft`,
`published` or `archived`, set on a moderated type), `change_summary`,
`ai_generated`, `stage_id` and `tenant_id`. A database trigger refuses every
update of a revision row. The one exception is that deleting a user may
replace the revision's `author_id` with the nil UUID, which anonymizes it.
Revisions are append only, so history cannot be rewritten.

### Tile items

A tile is an item of a type of kind `tile` (BG15 parts 13 and 15), and a row of
`tile_placement` says where it is drawn: a theme or every one, a region, a
weight, whether it is shown, and conditions. A
tile type names the kernel renderer that draws it in
`item_type.settings.tile.renderer` (`text`, `menu`, `gather`,
`language_switcher`, `user_login`, `search_form`, `section_menu` or `chat`),
and its fields hold what the tile screens and files call its `config`, one field
per key. The kernel seeds eight tile types, one per `tile_type` those know:
`basic` (their `custom_html`), `menu`, `gather_query`,
`language_switcher`, `user_login`, `search_form`, `section_menu` and `chat`,
each with `has_page` off. A site may add fields to them, and add tile types of
its own on the `text` renderer.

The model `Tile` is one placement with its tile, in the words the screens, the
tools, `trovato import` and `tile.*.yml` have always used: its id, machine name,
region, weight and visibility are the placement's, its label, type, config and
dates the item's. `models::tile_store` turns the one into the other
(`content::tile_kind` for the config, `models::tile_conditions` for the
visibility). A tile made there has one id for the item and its placement. A
change of its words is a revision of the item and shows wherever it is placed; a
delete takes the placement, and the item with the last one.

A page reads its placements with their tiles in one statement and draws those
whose conditions hold. A tile is drawn only when published. Outside a region (the JSON
API, MCP, `item-api.get-item`, a gather) it is seen and changed only by a
holder of `administer site tiles` or `administer site`, the permissions that
open the tile screens. It has no page (`/item/{id}` answers 404), is in no
listing, search or sitemap, and is Live only for now: a tile item's save in a
stage is refused ([media-tiles-menus-as-items.md](media-tiles-menus-as-items.md#tiles)).

### The Item struct

The kernel's `Item` (`crates/kernel/src/models/item.rs`) maps the columns
above onto one row, and `ItemRevision` maps a revision row. Neither carries
revision fields on the item: to see the history, the kernel reads
`item_revision`. A revert is a new save whose values are an old revision's, so
history only grows.

### Field storage format

The `fields` object is keyed by field name. A field's `FieldType` decides the
stored shape, and the one place that knows each shape is
`content::field_value`. The kinds are `Text`, `TextLong`, `Integer`, `Float`,
`Boolean`, `RecordReference`, `CategoryReference`, `File`, `Date`, `Email`,
`Link`, `List`, `Telephone`, `DateTime`, `Media`, `Plugin` (a kind a plugin declares: one JSON object of named parts), `Compound`, `Blocks` and `PageBuilder`.
`FieldType` is `#[non_exhaustive]`, so a new kind is an addition.

| Kind | Stored as |
|---|---|
| `Text`, `Email`, `Date`, `List` | A JSON string. A `List` stores the chosen key. |
| `TextLong` | A JSON string, or `{"value": "...", "format": "filtered_html"}` when a text format was chosen. |
| `Integer`, `Float`, `Boolean` | A JSON number or boolean. |
| `RecordReference` | A UUID string, or an object holding `target_id`. |
| `Media` | A media item's UUID string, or an array of them when the field's cardinality is not 1, as `RecordReference`. |
| `File` | A file's UUID string, or an array of them. Deprecated for new fields: use `Media`. |
| `CategoryReference(category)` | A JSON array of tag UUID strings, whatever the field's cardinality. |
| `Link` | `{"uri": "...", "title": "...", "new_tab": true}`, the last two left out when empty. In place of `uri` it may name an item of the site, `{"target_item": "<uuid>"}`, and then prints that item's address as it is now, in the language of the page, to who may see the item. A value with both is refused. |
| `Telephone` | `{"value": "as entered", "e164": "+..."}`, `e164` left out when no country prefix is recognisable. |
| `DateTime` | `{"value": "2026-12-01T22:00", "zone": "America/New_York", "utc": "2026-12-02T03:00:00Z"}`: a wall clock time (`YYYY-MM-DDTHH:MM[:SS]`), an IANA zone and the UTC instant. A writer sends `value` and `zone`; the kernel computes `utc` on every write and ignores one it is sent. A zone the database does not know, a missing zone and a local time inside a spring forward gap are refused; a time that happens twice (a fall back overlap) is the earlier instant. Gather sorts and compares by `utc`; search does not index it. |
| `Compound`, `Blocks` | A JSON array of `{type, weight, data}` sections. |
| `PageBuilder` | A component tree: `{"root": {...}, "content": [...]}`. |

Readers are tolerant of the older `{"value": ...}` wrapper and of a reference
written as `{"target_id": ...}`. A save that changes nothing keeps the stored
value exactly as it was, so what a field holds does not depend on which form
last saved it.

### Field validation

Validation runs in Rust in the kernel, not in a plugin. One function judges
an item's field values on every write,
`content::item_checks::check_item` (`crates/kernel/src/content/item_checks.rs`).
It runs, in order:

1. **Plugin kinds.** Each plugin field kind's `tap_field_validate`, which may
   refuse a value or normalise the ones it accepts.
2. **Constraints.** `content::constraints::check`
   (`crates/kernel/src/content/constraints.rs`), the only place a field's
   declared constraints are judged (below).
3. **Shape, counts and references.** `check_field_values`
   (`crates/kernel/src/content/field_values.rs`) checks each value's shape
   (`check_value_shape`: a valid address for `Link`, an allowed key for
   `List`, digits and separators for `Telephone`), the number of values
   against the field's `cardinality`, and that every value of a
   `CategoryReference` names a tag of that field's category. One query
   answers the tag lookup for the whole set.
4. **Rules across fields.** `content::rules::check`
   (`crates/kernel/src/content/rules.rs`): the type's rules and the title's
   constraints (below), on the title and fields the write stores.

File references are checked and recorded in the same transaction as the save,
and page builder content is validated against its component registry. The
JSON shape check (`check_json`: a number for `Integer`, a permitted text
format for `TextLong`) and the form parser run before the service, on the
JSON API and the forms.

**Constraints.** A field's constraints are stored in its definition's
`settings.constraints`, a JSON object, so a definition written as a struct
literal keeps compiling and a stored type needs no migration. `required` is
the definition's own `required` flag, and a `Text` field's `max_length` in its
type is the default `max_length`.

| Constraint | Field types | Meaning |
|---|---|---|
| `required` | every field type | a value is present and not empty (an empty string, an empty array, or a `TextLong` whose `value` is blank is empty) |
| `min_length`, `max_length` | `Text`, `TextLong` (the text, not the markup), `Email`, `Link` (the URI), `Telephone` | Unicode scalar count, after trimming |
| `min`, `max` | `Integer`, `Float`, `Date` (an ISO date or date time, compared as dates; the bounds are `YYYY-MM-DD`) | inclusive bounds |
| `pattern` | `Text`, `Email`, `Telephone`, `Link` | a `regex` crate expression, anchored to the whole value, at most 1 KB; compiled expressions, and the refusal of one that does not compile, are kept in a bounded process-wide cache |
| `allowed_values` | `Text`, `Integer` | the value is one of a list; a `List` field keeps its own `settings.allowed_values` |

A field holding several values has each judged; an empty value is judged by
`required` alone. A definition whose constraints cannot be used (an unknown
key, a constraint on a type it does not apply to, a pattern over 1 KB or that
does not compile, a minimum above its maximum) is refused when it is saved,
by `field_definition_problem`, the one gate the admin field form, a plugin's
type declaration and config import share. One stored before that gate existed
is judged without the unusable constraint, with a warning.

**Rules across fields.** A type's rules are stored on the type, in
`item_type.settings.rules`, a list of `trovato_sdk::types::Rule`, whose
`required_when` may also take a list of conditions (the kernel reads them as
`content::rules::TypeRule`):

| Rule | Shape | Code | Meaning |
|---|---|---|---|
| at least one | `{"at_least_one": ["title", "body"]}` | `at_least_one` | at least one named field is not empty |
| comparison | `{"compare": {"left": "cfp_closes", "op": "lt", "right": "event_ends"}}` | `compare` | `lt`, `le`, `gt`, `ge`, `eq`, `ne` between two fields of one comparable kind: numbers (`Integer`, `Float`), dates (`Date`, `DateTime`, compared by date) or text (`Text`, the title, by Unicode code point of the trimmed values); skipped while either is empty |
| required when | `{"required_when": {"field": "other_detail", "when": {"field": "topic", "equals": "other"}}}`, or `"when": {"field": "company", "not_empty": true}` | `required_when` | `field` is required while the condition holds; `equals` compares the value as the form posts it |
| required when, every condition of a list | `{"required_when": {"field": "alt", "when": [{"field": "decorative", "equals": ""}, {"field": "status", "equals": "1"}]}}` | `required_when` | `field` is required while every condition holds; a Boolean compares `"1"` checked and `""` not, every unchecked value (`false`, `0`, `"off"`, absent) included |

`title` names the item title in every rule, and
`settings.title_constraints` gives it `required`, `min_length`, `max_length`
(at most 255, its column's size) and `pattern`, judged as a field's are.
`status` names the item's status in a condition, and nowhere else: `"1"`
published, `"0"` not; a change of status is a change the rule names. A
plugin anchors a rule on one of its fields (`FieldDefinition::rule`, stored in
the field's `settings.rules`); the type registry lifts those into the type's
rules (`ContentTypeRegistry::rules_of`), so a rule is judged the same wherever
it was declared. A type save refuses a rule naming a field the type does not
have, a `compare` across kinds or on a field of no comparable kind, a
`required_when` on a field with a `visible_when` (a form would demand a field
it can hide), an empty `when` list or a condition that says neither `equals`
nor `not_empty`, `status` outside a condition and an unusable title
constraint (`rules::type_problems`): the
registry's create, replace, update and field edit, a plugin's declaration
(refused at boot, logged with the plugin) and config import. Deleting a field
a rule names is refused until the rule is changed. A type whose
`at_least_one` rule names the title, or whose title constraints are set, lets
the item form, the JSON API and `trovato import` leave the title empty; the
rules decide.

**Set in the admin.** The field edit form offers a control for each
constraint the field's type can hold (`constraints::applies`) and refuses what
`constraints::definition_problems` refuses, beside the control; the content
type edit form edits `settings.title_constraints` and `settings.rules`, one
row per rule, checked row by row by `rules::type_problems`. A rule a plugin
anchors on a field is judged too and is not edited there. A constraint items
already stored break is allowed, and the form says how many items hold such a
value; they keep it and still save while it is left alone. A site's own types
(`administer site item types`) use the same forms.

**Editable types.** Every type is editable whatever created it. A plugin's
declaration (`tap_item_info`) is merged at every boot setting by setting
(`content::declared`): beside each field it declared, the registry keeps the
plugin's last declaration of it in the field's `settings.declared`, and beside
the type the type's label, description and title label and the names of the
fields declared, in the type's `settings.declared`. A setting (a top-level key
of the field, one key of its `settings`, one constraint) still equal to the
last declaration takes the plugin's new value; one that differs was changed by
an administrator and stays. A field the plugin stops declaring stays, and the
plugins page lists it. The record is bookkeeping: the registry strips it from
every definition it reads, so no form, template or API sees it; config export
leaves it out; a field edit and a config import keep the stored one. A config
import replaces a type with the file's definition, lists what it would replace
in `--dry-run` (`config_storage::preview`), and refuses to remove a field that
any item holds a value in, an open stage revision and a translation included
(`content::type_import`).

**What is judged.** Every write path reaches `check_item`: `ItemService`
create and update (the admin and item forms, the item JSON API, MCP, plugin
`save-item`), `trovato import` (`ItemService::check_imported_fields`) and
config import of items (the pure part, `check_write`, with the categories of
the set it imports). On a create every field is judged. On an update a field
the write leaves as it was is not judged again, so an item saved before a
field became required or got a shorter `max_length` stays editable while the
edit leaves that field alone. A rule is judged when the write changes any
field it names, and the title's constraints when it changes the title; a save
that changes only the title is judged against the rules too.

**Under the row lock.** An update is judged twice. The first judgement, before
the write transaction, runs everything above and gives a form its answer. The
write transaction then locks the item row (`SELECT ... FOR UPDATE`, its first
statement), builds the save over what it reads there (the item row for a Live
save, the revision a draft or a stage save continues), and runs the kernel's
pure checks again with those values as the stored ones, rolling back on a
refusal (`LockedCheck::run`). The rules run there on the save merged over
the locked row, so two concurrent saves, one clearing `title` and one clearing
`body`, cannot both pass "at least one of title, body": the second sees the
first's result. The copy the update started from can come from
the in-process item cache and be stale; the locked row cannot. Plugin
`tap_field_validate` runs only in the first judgement, because a plugin call
must not hold a pooled connection.

**One refusal.** A refusal is `InvalidFieldValues`, a list of
`FieldValueError { field, code, message }`, with `code` one of `required`,
`min_length`, `max_length`, `min`, `max`, `pattern`, `allowed_values`,
`at_least_one`, `compare`, `required_when`, `cardinality`, `shape` or `unique`
(below). Each message is built by one function per code from the field
labels. A rule's refusal names its first field (`title` for the title). The
admin form shows each message beside its field, and an `at_least_one` or
`compare` refusal above the form; the item API answers 422 with a detail per
refusal carrying its code, MCP answers an invalid input naming each field
(`/fields/<name>`, or `/title`) with its code and message, plugin `save-item`
answers `ERR_ITEM_INVALID_FIELDS`, and `trovato
import` and config import report the record with the messages.

### Unique fields

A field is unique when its definition's `settings.constraints.unique` is
`true` (or, for a `Text` field, `{"case_insensitive": true}`). Six kinds take
it: `Text`, `Email`, `Integer`, `Link`, `Telephone` and `Date`; the type save
refuses it on any other (`content::unique::setting_problem`, through
`field_definition_problem`). A unique field never holds the same value twice
within one type on one site, and the database decides it, for every writer.

**Claims.** `item_unique` holds one row per value of a unique field, keyed
`(tenant_id, item_type, field, value_key)`, with the item that holds it
(`ON DELETE CASCADE`) and the stage the claim was made in (`NULL` for Live,
not part of the key). `value_key` (`content::unique`) is the normalized value:
trimmed and in Unicode NFC, lower cased for `Email` and for a
`case_insensitive` `Text`, the whole number of an `Integer`, the date of a
`Date`, the URI of a `Link`, the E.164 form of a `Telephone`'s entered text
(the text itself when it has none), and in NFC again after lower casing; stored as `v:` and that value when it is at most 256 bytes,
otherwise `h:` and its SHA-256 hex, so the two never meet. Each value of a
multi value field is a claim; a value repeated within one item is one.

**`apply_row_effects`.** The claims are written by
`content::item_write::apply_row_effects(tx, old, new, stage)`,
the one function for an item row's side effects, called in the write's own
transaction by every writer: `ItemService` creates, updates and stage saves
(through `Item::create_with_file_refs`, `Item::update_with_file_refs` and
`Item::insert_stage_revision_checked`), `trovato import`, config import of
items, `trovato generate` (and its `--demo` posts), a stage publish and a
stage discard. It inserts the
keys the write adds with `INSERT ... ON CONFLICT DO NOTHING RETURNING`; a key
another item holds is the `unique` refusal of its field, and the transaction
rolls back, so two concurrent creates of one value give one item and one
refusal. A key that was held when the insert ran but is free when its holder
is read is claimed again. A write that leaves the type and fields as they
were runs no statement for it; any other takes the type's shared unique lock
and reads the type's definitions (two statements), so it judges against the
definitions as they are, not as the writer read them before its transaction.
The caller holds the item's row lock, so two writes of one item's claims never
interleave. A type change claims, in the new type, what the row and each open
stage revision of the item hold. The item reference index
([below](#item-references)) is written by the same function; later parts add
their effects (aggregate deltas, tag parent edges) to it too.

**Stages.** An item holds the keys of its row's values and of each open stage
revision of it. A write releases a key only when none of those still holds
it, so a Live edit never drops a stage revision's claim. A new item made in a
stage claims its values when it is saved. A publish makes the stage's claims
Live's and releases the keys the published values dropped; it cannot fail on
uniqueness, because the stage's values were claimed when they were saved. A
discard releases what only the discarded revision held.

**Turning it on and off.** A definition says `unique` only when the database
enforces it. A trigger on `item_type` and `site_item_type`
(`item_unique_definition_guard`) sees to it, whatever writes the definition. It
takes the type's unique lock exclusively first, so an item write that read the
definitions before the change waits or is waited for. `unique` is turned on, or
its rule changed (its `case_insensitive`, or the field's kind), at once for a
field that holds no value on any item of the type or any stage revision of one.
Turning it off, or removing the field, deletes the field's claims in the same
statement. So does turning it on where no value is held: a claim found there is
nobody's. A new rule for a field that has values leaves the old claims to the
check, since the statement holds the lock that saves wait for.

The exclusive lock is waited for half a second at most (`item_unique_alone`),
because every save that comes meanwhile queues behind the wait. The writer then
says to try again (`unique_check::Busy`); a plugin's declaration at boot is tried
five times.

**A field that holds values is checked first** (`content::unique_check`). The
trigger stores the definition without `unique` and starts a check, one row of
`item_unique_check` per type, site and field. A writer says first that it knows
of checks (`unique_check::may_start`); the previous release does not, and is
refused. `Writer::Replace` is a whole definition (config import, a template), in
which a missing `unique` stops a check; `Writer::Keep` changes a part (the admin,
a plugin's declaration) and leaves one alone, unless the write names the field
as one not to be unique (`unique_check::stop_with_write`, the cleared box).
An import that says the same again goes on with the check that runs, and starts
one that found duplicates over; a plugin that declares the same at each boot
does neither.

- *The walk.* Jobs of the kernel's queue `__kernel_unique_check`, run by cron and
  the queue runner. Each takes the items of the type in the order of
  `(tenant_id, id)`, 1,000 in a transaction, their stage revisions with them, and
  claims what they hold. The position is stored with the claims, so a job that
  died loses nothing: the next pass queues another. A job runs for 5 seconds and
  queues the next. It waits at most 100 milliseconds for a lock a save holds,
  then gives way and tries again.
- *Saves meanwhile.* `apply_row_effects` reads the checks in the statement that
  reads the definitions, and treats a checked field as a unique one: it claims
  what a save changes, and refuses a value another item has claimed. What the
  walk has not reached is not looked for. A save that leaves the value alone is
  never refused, nor is a stage publish of a value nobody changed: the walk finds
  it. With no check running a save runs no statement more. Claims an earlier check
  left are deleted first; the saves claim from the moment they are gone.
- *The end.* Nothing held twice: one transaction takes the type's row, the check
  and the exclusive lock, stores `unique` and deletes the check. Values held
  twice: the check stops, its claims are deleted in batches, and the field's page
  lists them until "Check again" or "Cancel the check".
- *The list.* `item_unique_duplicate` names the items of the first 100 values of
  each site, by id. Neither table holds a value: the page reads it from the items,
  as its viewer may see them. A value the viewer may not see, a field whose guard
  fails among them, is counted.
- *Whose type.* A check of a site's own type walks that site. One of the shared row
  walks every site that reads it, and compares each site's items with each other.
  A site that makes its first change to the type meanwhile gets a check of its own,
  and each transaction of the shared one asks, with the check locked, whether the
  site it stopped at still reads the shared row. A site that asks for `unique`
  itself keeps its copy, and so its check, even when the copy says nothing else.
  Where the main site has a type of its own, its page shows the shared row's check
  beside its own.

Every kind of item whose type has fields may have one: content, comments, tags,
forms, profiles, media, tiles and menu links are walked alike. A translation makes
no claims, so its values are not compared. A profile's field must be one that
everybody who may see the profile sees (`profile_kind::makes_closed_unique`); that
holds from the start of a check, and is asked once more at its end.

*Locks.* This is the one list of the order in which a type, its checks and its
items are locked. Who takes two of them takes the upper one first.

1. The sites being made and deleted, advisory `(96, 2)` and then `(96, 1)`.
2. `comment_type:<site>:<type>`, advisory. A write of a site's type takes it alone
   (`ItemType::wait_for_comments`); the database takes it shared for a comment that
   is written (`comment_type_held`).
3. The type's rows: the one of `item_type`, then those of `site_item_type` by site.
   A new item holds the row of its type `FOR KEY SHARE`.
4. The type's items, by id, where the write of the type changes or counts them: it
   builds their search vectors again, drops a field that may hold values, or
   gives a profile's field another kind. Never the items of a comment type.
5. The rows of the type's checks.
6. `item_unique:<type>`, advisory. The write that starts, ends or stops a check, or
   changes what is unique, takes it alone (`item_unique_alone`).

A save of an item that is there holds its row (4) and then asks for 2, when it is a
comment, and for 6, both shared. So 4 comes before 6, and a write of a comment type,
which holds 2 alone, must lock no comment: 2 holds every comment back that it
would lock. A save asks for no row of a check and, unless it gives the item another
type, for no row of a type.

The batches of a check go the other way, from its row (5) to the items (4), and
wait for neither longer than 100 milliseconds: they give way.

Three writers leave the list where nobody can wait for them in a ring. A site's first
change of a shipped type makes its copy, whose trigger copies the checks (5), before it
locks the items (4). `adopt_item_type` locks the items before the site's row of the type
(3). A plugin's declaration (`register_type`) may hold 6 from the shared row when it comes to
the checks of a site's copy (5). No save takes 5 or changes 3, and whoever else takes
them in the other order, a batch, the end of a check, "Check again" and "Cancel the
check", waits for a short time only.

### Item references

`item_reference` records which items reference which: one row per
`(target_id, source_id, field, stage_id)`, the primary key, with
`source_live_published` and the source's site in `tenant_id`. Both item
columns reference `item(id)` `ON DELETE CASCADE`, so deleting either side
deletes its rows. It is a lookup index, rebuildable from the fields, never a
second source of truth (`content::references`). Its rows come
from `RecordReference` and `Media` fields, and from `File` fields and `/files/`
paths embedded in any text (through the media item that owns the file).
A `Link` value that names an item (`target_item`) is indexed too. Its row
does not open a media item to the people who see the page, as the row of a
`File` field does: a link shows nothing of what it leads to.

**What a row means.** A reference value is a uuid string, `{"target_id": …}`
or `{"value": …}`, or a list of those; each names one target. A row is
written only for a target that is an item of the source's site and is not
the source itself. `stage_id` is the stage whose values hold the reference:
the item row's own (`LIVE_STAGE_ID` for a Live item, the stage of an item
made in one), or the stage of an open stage revision. `source_live_published`
is true on a Live row of a source that is Live and has status 1.

**Writing.** `apply_row_effects` writes them with the unique claims, in the
write's transaction, so every writer named above keeps them: once it has
read the type's definitions, a type with a field that names items rewrites
the holder's rows for its stage in one statement (insert the new, delete the
gone, set `source_live_published` on the rest) when its references change.
The definitions are those of the item's own site, so a site's override of a
type counts. A status change sets `source_live_published` on the item's Live
rows through the `item_reference_published` trigger on `item`, whatever
statement changes it; a write that changes no status runs nothing for it. An
import (`trovato import`, `trovato config import`) writes its items'
references again once all of its items are stored, so a reference to an item
a later record creates gets its row (`references::refresh`). A stage save
writes the revision's whole set for its stage, even when it is Live's, so a
Live edit never drops a reference a stage still holds. A type with no field
that names items runs nothing for them.

**Stages.** A publish of a stage revision deletes the stage's rows of the
item and rewrites the Live rows from the published values; a publish of an
item made in a stage, and a workflow move of an item, move its rows to the
new stage with `source_live_published` from the item as it is then
(`references::move_rows`, beside `move_claims`). A discard deletes the
stage's rows of the item.

**Reads.** `item_reference_source (source_id)` serves a source's rows (what a
write rewrites, and the cascade of a source's delete); the primary key serves
a target's (the cascade of a target's delete, and "what links here");
`item_reference_published (target_id) WHERE source_live_published` answers
"does a published Live item use this target" with one probe. No read uses
`OFFSET`.

**Rebuild.** `trovato references rebuild [--site <name>]` rewrites every
item's rows, and its open stage revisions', 1,000 items per transaction with
their rows locked, in each site's own scope so its types' definitions apply.
It runs online and is idempotent; it fills the table after the upgrade that
adds it (the migration creates it empty) and repairs what nothing else
rewrites: a change of a type's field definitions that turns a field into, or
out of, one that names items leaves the rows of stored values until it runs.

### Saving an item

`ItemService` (`crates/kernel/src/content/item_service.rs`) is the one path
for item writes. A create or update runs in this order:

1. Check access for the operation and the gates on the values: `publish
   content` for a status change, the promotion and authoring gates, and field
   level write access.
2. Fire `tap_item_presave` with the title, fields and status. Each plugin may
   return changed fields, which are merged into the input.
3. Check the page builder content, owned category references, field values
   (`check_item`, above) and file references, after presave so that what is
   stored is what passed.
4. Write the `item` row and a new `item_revision` row in one transaction, and
   point `current_revision_id` at the new revision. An update locks the item
   row first and judges its field values again against it. The row's side
   effects (`apply_row_effects`: the unique claims) are written in the same
   transaction, and so is the item's web address (`content::item_alias`),
   which the revision records in `item_revision.alias`: a value of the
   revision, written before it because revisions are immutable. An address
   another item holds, on Live or in an open stage, refuses the save as the
   `unique` error of `url_alias`. A Live update that keeps the address
   follows the type's pathauto pattern here too, when one is set and no
   address of the item follows it yet, so the revision records the address
   the update ends at; a revert to a revision that recorded none keeps the
   current address, the pattern not applied either.
5. Purge the CDN tags for the item, and fire
   `tap_item_insert` or `tap_item_update`. These are notifications: a
   handler's answer is not read and a failure is logged.
6. Fire `tap_item_update_index` and refresh the item's embedding so search
   and semantic gather filters see the change.
7. Drop the item from the cache and write the audit entry.

A plugin whose handler is already running a write is not called again for the
writes that handler causes, so a plugin cannot re-enter itself through a write tap.

On a moderated type a save over a published item may only add a draft
revision. Then the item row, its file references and the search index keep
the published revision, and the update taps do not fire. An address change
made with such a save is written on the item's row in the draft's own
transaction, after its checks, and answers at once, as before addresses were
revision values: a refusal of either saves neither.

**Config import** writes items with SQL of its own
(`config_storage/direct.rs`, `save_item`) and keeps the same promise: an item
it creates or changes gets a version, which becomes the current one in the
same transaction, whatever the item's type. Its author is the `system` account
of the item's site and its log line is `Config import`. On a moderated type it
holds the state the workflow gave the item. An item the file leaves as it is
gets none, so importing the same files again adds nothing. A change of
anything the file sets counts, the status or `promote` as much as the words.

**Words that no version holds.** Something else may have changed the row
alone: an import by a release before this rule, or SQL. Before it overwrites
such an item, the import records the stored words as a version
(`Item::keep_words`, the database function `keep_item_words`), so the history
holds both. The function dates that version after the current one and before
any draft that is ahead of it, so a waiting draft stays the item's latest
version. The migration `versions_for_item_words` did the same once for every
item earlier imports left.

Loading goes through the same service. Items are cached per server in
memory. A write drops its item from the cache of its own server and bumps the
`Items` cache generation, which tells every other server to clear its item
cache; see [cache-invalidation.md](cache-invalidation.md).

### Item Access: One Rule

Whether a viewer may view, update or delete an item is decided in one place:
`crate::access::decide_item_access` (`crates/kernel/src/access/decide.rs`), a
pure function over plain facts (`AccessFacts`: the viewer, the item, its
stage, its groups and the viewer's standing in them, and the plugins'
`tap_item_access` answers). It reads nothing else, so a later proof model can
mirror it step for step. `ItemService::check_access` gathers the facts and
returns its answer; `GroupRules::decide` asks the same function and reports
which group step, if any, it decided by. There is no second decision
function.

The decision order, each step a small named function; the first that decides
is the answer:

1. **Bypass.** The site administrator is allowed everything. The kernel's
   background principal (the `system` account) is not: it is decided by the
   steps below from its role's grants.

   **Kind**, right after Bypass (BG11 part 6): an item of any kind but content
   (a comment, a category tag, a form submission, a profile; `item.kind`, a
   row of the `item_kind` registry) is decided by its kind's rule alone, and
   none of the steps below sees it: no stage, no group, no plugin, and no role
   grant for content (`view any content`, `edit any content`, `{op} any
   {type}`). A media item (kind `media`, code 5) is decided by the media rule
   (BG15 part 4, `crate::access::media`): an item whose stage cannot be found
   is denied, and one on an Internal stage is denied to the anonymous visitor,
   as for content; then, to view it, `administer media`, `access media
   overview` or `edit any media` (each sees every media item of the site,
   published or not), its signed in author, or an item using it that the
   viewer may view, whatever the media item's status; to update it,
   `administer media`, `edit any media`, or `edit own media` for its signed in
   author; to delete it, `administer media`, `delete any media`, or `delete
   own media` for its signed in author (whether a used media item may then be
   deleted is the delete's own check); to create one, `administer media` or
   `create media`. "Used by an item the viewer may view" is a fact the caller
   reads (`ItemFacts::used_by_viewable`): the item reference index names the
   content items of the media item's site whose own values use it, read a
   page at a time together with those items' rows, and the item check runs
   on each page, stopping at the first page with one the viewer may view.
   Every create of a media type asks the media rule's create
   (`ItemService::may_create_type` at the routes, the tools and the item host
   API, and the create itself), never `create {type}
   content`; a media item's translation is an edit of it, never `translate
   content`. A gather that lists media is read by the access scan for a
   viewer who does not see every media item, because the SQL form of "used
   by" counts only a using item on Live in no group; its narrowing by status
   and by group rules holds for content rows alone. A comment item (kind
   `comment`, code 1) is decided by the comment rule (BG11 part 8,
   `crate::access::comment`), after the same two stage denials: to view it, the
   viewer must be allowed to view its host (`ItemFacts::host_viewable`, a fact
   the caller reads), and it must be published, or theirs as its signed in
   author, or they hold `administer comments`; for any other operation the
   answers of `tap_comment_access` come first (a Deny denies, then a Grant
   allows), then `administer comments`, `edit any comment` or `delete any
   comment`, `edit own comments` or `delete own comments` for its signed in
   author, and `post comments` to create one. The SQL forms of the rule admit
   no comment row, since nothing lists comment items yet. A tag item (kind
   `tag`, code 2) is decided by the tag rule (BG11 part 12,
   `crate::access::tag`), today's category rule, after the same two stage
   denials: a published tag of a site wide category is seen by anyone; a tag
   of a category a plugin owns with `administer categories`, the permission
   the owner's declaration names, or the owner plugin's grant
   (`tap_vocabulary_owner_access`, `view`); an unpublished tag, which only an
   import can store, with `administer categories` alone. To create, edit or
   delete one, `administer categories`; otherwise, on a site wide category,
   the operation's term permission (`create category terms`, `edit category
   terms`, `delete category terms`), and on an owned one, for a signed in
   viewer, the owner plugin's answer (`administer terms`: a Deny denies, a
   Grant allows) or the owner's declared permission. The SQL forms of the rule
   admit no tag row either. A menu link item
   (kind `menu_link`, code 7) is decided by the menu link rule (BG15 part 18,
   `crate::access::menu_link`), after the same two stage denials: to make,
   change or delete it, the viewer must hold the permission that changes the
   menus of its site (`services::site_menu::permission_here`), who also see
   every link of it; anybody else sees an enabled link they may follow, one to
   an item they may view or to a path nothing closes to them, while it is on
   Live. A translation item
   (kind `translation`, code 8) is decided by the translation rule (BG167,
   `crate::access::translation`), after the same two stage denials, by what the
   viewer may do with the item it is a translation of (`OriginalFacts`, which
   the caller reads with this same check): a published one is seen by who may
   view the original; one that is not published is seen, and any is written, by
   who may translate the original, as `ItemService::may_translate` decides it
   (they may edit it, or it is content they may view and they hold `translate
   content`); and it is deleted by who may delete the original. A profile
   (kind `profile`, code 4) is decided by the profile rule (BG11 part 14,
   `crate::access::profile`), after the same two stage denials, as the
   account's page `/user/{id}` is: its person and holders of `administer users`
   see and change it, holders of `access user profiles` see that of an active
   account (`ItemFacts::account_active`), and nobody creates one. No
   other kind has its rule yet, so each is denied (`AccessStep::KindDeny`);
   each kind's own part replaces the deny with its rule.
2. **Stage.** An item whose stage cannot be found is denied. An item on an
   Internal stage is denied to the anonymous visitor.
3. **Groups.** An item a group type governs for the operation (it is in a
   group of such a type, or is such a group) is decided by group rules alone:
   an active member holds the type's insider roles and their individual
   roles, anyone else (a pending or invited member included) its outsider
   roles, and nothing in a private type. `bypass group access` skips this
   step. Group facts that cannot be read deny.
4. **Published fast path.** Viewing a published item on a stage that is not
   Internal is allowed with `access content`. Plugins are not asked, so a
   plugin cannot deny such an item: unpublish it instead.
5. **Plugins.** A plugin's Deny denies; otherwise a plugin's Grant allows.
   A Grant of anything but `view` to a viewer who is not signed in counts as
   Neutral (B378).
6. **Roles.** `{op} any content`, `{op} any {type}` and `{op} {type} content`
   allow on anyone's item; `{op} own content` and `{op} own {type}` on a
   signed in viewer's own (the anonymous visitor is nobody's author, though
   their nil id is the author of every config imported item); `view own
   unpublished content` lets a signed in author view their own unpublished
   item. Nothing granting is a deny.

`check_access` reads each fact only when the steps before the one that needs
it have not decided: an administrator costs no read, an item of another kind
costs none past its kind, the stage row is read off Live only, the group facts
past step 2, and plugins are asked past step 4 (never about an item of another
kind).

#### The SQL predicates

Listings pre select visible items in SQL. Each is either **exact** (it admits
exactly what the rule allows, within the listing's own scope) or an **over
approximation** that a `check_access` pass then narrows. The site rule's SQL
(`crate::access::sql::site_rule_sql`) is generated from the same table of role
grants (`ROLE_GRANTS`) step 6 reads; the group predicate
(`GroupRules::predicate_expr`) from the same group clause table step 3 reads.
The Kind step is the literal `item.kind = 0` (never a bound parameter) on every
allowing branch of the site rule, on the plugin region and on the group
predicate, which also never counts a row of another kind as governed: no SQL
form of the rule admits such a row to a viewer the bypass does not admit,
but a media row by the media rule. A gather that lists translations is read
by the access scan for everyone but the administrator. The site rule's media branch is the literal
`item.kind = 5` with the media permissions and the author, and, to view, a
subquery over the item reference index that counts a source on Live in no
group which the content rule admits: a source the item check reaches only
through a group or another stage is left to the check, so the SQL never admits
a media row the check refuses. "The media the viewer may use" (the library,
the browse API, the picker) is `access::media::may_use_sql`, read through
`content::media::may_use_among` and `may_use_page`: every media item of the
site for a holder of `access media overview`, `edit any media` or `administer
media`, and their own for anyone else signed in.

| Listing | Predicate | Kind |
|---|---|---|
| Search pages, `/api/v1/search`, MCP search, AI chat retrieval | `ItemService::search_visibility` and `SearchVisibility` (`crates/kernel/src/search/mod.rs`) | exact over the requested stages, plugin answers included (below); `filter_search_results` checks each page |
| MCP `trovato://recent-items` | `ItemService::recent_published_for` | exact over published Live items: the group predicate in the query, which is the whole answer for a caller holding `access content` (the resource requires it); any other caller's rows go through `check_access` |
| Sitemap | `routes::sitemap::sitemap_item_rows` | exact over published Live items when the anonymous role holds `access content`; otherwise an over approximation, then `check_access` |
| Pagefind static index | `cron::indexable_documents_for` | over approximation (published Live, group predicate), then `check_access` |
| Gather | `GatherQueryBuilder::add_access_predicate`, `add_select_fields` | over approximation (group predicate; `status = 1` for an anonymous viewer whose role grants, read from `ROLE_GRANTS`, give nothing beyond the published fast path), then `check_access` |
| `GET /api/v1/items`, MCP `list_items` | `ItemService::list_filtered` | over approximation of the published items (group predicate), then `check_access` |
| `GET /api/v1/items/{type}` | `Item::list_of_type` | over approximation (group predicate), then `check_access` |
| `/api/v1/items/autocomplete` | `ItemService::title_prefix_candidates`; `reference_candidates` for a field whose declared target is a type of another kind | over approximation of the published items (content only, or the target's kind; group predicate), then `check_access`, and for media what the viewer may browse |
| Front page | `Item::list_promoted` | over approximation (published, promoted, Live), then `check_access` |
| Plugin `query-items` | `Item::list_filtered_on_stages` | over approximation (requested stages), then `check_access` for a user |
| Series and book listings (plugins) | `trovato_series` `tap_item_view`, `trovato_book` `load_book`, `load_books`: plugin `query-raw` | over approximation (type, status, a JSON field, a plugin table), then `visible-items`, which decides each id with `ItemService::access_batch` |
| Dashboard "your content" panel | `routes::admin_dashboard::your_content` | not a visibility predicate: the viewer's own items (`author_id`), each checked for `edit` then `view` before it is linked; its two counts are of the viewer's own items |

Administration listings (`/admin/content`, moderation, reports) are gated by
administration permissions and are not in this table.

**Plugins.** A plugin's `tap_item_access` answer cannot be written in SQL. The
over approximations leave it to their `check_access` pass, except that Gather's
anonymous `status = 1` does not foresee a plugin granting the anonymous
visitor an unpublished item (no in-tree plugin does). Search asks the plugins
itself: when a plugin answers the tap, it finds the matching rows a plugin may
decide (`crate::access::sql::plugin_region_sql`: ungoverned, on a stage the
viewer may read, not opened by the published fast path), runs the rule over
each with and without the plugins' answers, and adds the rows a plugin grants
to both statements and takes out the rows a plugin denies, so its total and
pages match the check. A search matching more such rows than
`crate::search::PLUGIN_REGION_LIMIT` leaves them to the per page check.

`crates/kernel/tests/access_agreement_test.rs` holds every row of this table
but the dashboard to the rule: 2,000 generated items and 30 viewers, the exact
ones compared for equality and the over approximations for containing every
item the rule allows. The sitemap and Pagefind are compared on what they
finally list, which shows they never leave out an item the rule allows; the
items are of types no plugin answers for.
`crates/kernel/tests/search_plugin_access_test.rs` holds search's plugin
answers, a Grant and a Deny, to the check. `crates/kernel/tests/access_properties_test.rs` checks properties of
the rule itself, and `crates/kernel/tests/fixtures/access_cases.json` holds 34
hand written cases with their answers. `the_site_rule_sql_agrees_with_the_rule_on_every_kind`
in the agreement test holds the site rule and the group predicate to the rule on
an item of each seeded kind.

#### Proven properties

A Lean 4 model of the rule (`verification/Trovato/Access.lean`, B400a) mirrors
`decide_item_access` step for step, and the Lean kernel proves its properties
(`verification/Trovato/AccessTheorems.lean`): default deny; every item of a
kind but content, media, comment, menu link and translation is denied to every viewer but the administrator
(`non_content_denied`), so a form submission is never visible without a grant
on its form; a media item is decided by the media rule alone
(`media_decided_by_its_rule`), is visible only to the administrator, a holder of
`administer media`, `edit any media` or `access media overview`, its signed in
author or a viewer who may view an item using it (`media_visible_only_if`), and
no content grant reaches it (`no_content_grant_reaches_media`); the anonymous
visitor never gets an item on an Internal stage; exactly which steps can show an
unpublished item; a plugin's Deny beats every role grant unless the bypass, the
stage, group rules or the published fast path decided first; private groups
hide their content from outsiders, pending and invited members, a group listed
in them included, unless another group it is in allows them or the viewer is an
active member of that group item;
and more grants, `bypass group access` among them, never take access away. One
principle holds across group rules: an exemption from them (the bypass
permission, or active membership of a group item for the groups it is listed
in) drops a group's Deny but never its Allow (B480). The administrator skips group rules, and a type that does not govern `view`
hides nothing. The proofs are about the model. A differential test
(`crates/kernel/tests/access_lean_differential_test.rs`) holds the Rust function
to it, comparing the two on generated facts in CI: agreement on every case
tried, not a proof of equality. [verification/README.md](../../verification/README.md) states each
property in full and says what to do when either side fails.

---

## Stages and revisions

### Why stages and not a published flag

Revisions give version history. Stages give separate working states: Live, a
draft stage and a campaign stage can exist at once, each with its own version
of the same item. That is more than a published flag, and the item table has
carried a stage from the start so that adding stages did not mean migrating
the most important table.

### What a stage is

A stage is a category tag in the built in `stages` category, so the stage
screens reuse the category machinery. `stage_config` adds one row per stage
tag with the stage's `machine_name`, its `visibility` and whether it
`is_default`:

| Visibility | Meaning |
|---|---|
| `public` | Visible to every visitor. At most one stage, Live, has it. |
| `internal` | Visible only to people who hold `use stages`. |
| `accessible` | Reachable by direct address, left out of listings. |

Live is a seeded tag with the fixed id `0193a5a0-0000-7000-8000-000000000001`.
At most one stage is the default for new content. `item.stage_id` holds the
stage tag's UUID, and `url_alias` carries a stage the
same way; a menu link is an item, and has the item's. Moves between stages follow the `workflow.editorial` variable, and
the whole transition rule is in [stage-workflow.md](stage-workflow.md).

### How a change is held

Three tables hold what a stage changes, and none of them touches the Live
row until a publish.

- **A new item** is an `item` row whose `stage_id` is the stage. It is seen
  only while reading that stage.
- **An edit to a Live item** is a pending revision. `item_revision.stage_id`
  names the stage a revision was written in, and `stage_item_revision`
  (`stage_id`, `item_id`, `revision_id`, `base_revision_id`, `staged_by`,
  `staged_at`) holds one row per stage and item pointing at the stage's
  pending revision. `base_revision_id` is the item's current revision when the
  stage first edited it, which lets a publish see whether Live moved since.
  The `item` row, its search entry and every cache stay Live's.
- **A deletion** is a `stage_deletion` row (`stage_id`, `entity_type`,
  `entity_id`, `deleted_at`, `deleted_by`). The item is not removed until the
  publish, and discarding the row undoes it. Aliases and menu links record
  deletions the same way. The undo of a publish that made a menu link records the
  link with its translations as they were: one added or published on Live since is a
  conflict, as it is for an item. A draft over published words is not.
- **An address** changed in a stage is the stage's pending revision's value
  (`item_revision.alias`), a `url_alias` row of the item on the stage, and a
  deletion record of the item's Live row. The stage's lookup reads its own
  rows before Live's and skips the Live rows it removes, so the old address
  answers on Live and not in the stage until the publish carries out the
  deletion and moves the row. An address removed in a stage is the deletion
  record alone. `url_alias.item_id` names the item a row belongs to and
  `revision_id` the revision whose value it indexes; every address of an
  item is claimed in `item_unique` (item type `*`, field
  `alias:<language>`) whatever writes the row, so no two items hold one
  address on Live or in any open stage. A translation's address is changed
  on Live only. An extra Live address of the item that becomes its address
  in the stage is hidden there too, so the publish makes way for the stage's
  row. The stage's row and its removal of the Live row belong to the pending
  revision: they are discarded with it, never alone, and a publish that
  skips the revision, or the stage's address, keeps the Live one.

`stage_published_revision` records each stage revision that a publish made
current, with the time and a time ordered `publish_order`, so the history of a
Live item can include published stage revisions in the order they went live.

A revision holds a title, fields and a status. A save in a stage that would
change promotion, sticky placement, author or authored on time is therefore
refused rather than saved without it. The full account is
[stage-workflow.md section 11](stage-workflow.md#11-an-edit-in-a-stage-is-a-stage-revision-of-the-item-b441).

### Reading a stage

A read in a stage asks for Live plus that stage. Item loads overlay the
stage's pending revision on the Live row with one primary key lookup on
`stage_item_revision` (`ItemService::load_in_stage`). A page of items does it
in one query, and a gather adds one `LEFT JOIN` of the stage's pointers and
revisions only when it is read in a stage. Live reads add no join and no
condition, and no cache key contains a stage. Only a holder of `use stages`
reads a stage; everyone else reads Live. See
[stage-workflow.md section 8](stage-workflow.md#8-reading-a-stage-b69-part-3).

Search holds one entry per item, Live's. A save in a stage does not reindex
it, so a search inside a stage finds an item by its Live text.

### Publishing

A publish applies a stage to Live in one transaction. One pure function,
`stage::plan::plan_publish`, turns a snapshot of the stage and Live into an
ordered list of steps or a cancel. `stage::execute` loads the snapshot inside
the publish transaction and carries out only the steps the plan names. The
steps run in phases: items first (moves, then publishing pending revisions,
then deletions), then dependents (alias and menu link deletions and moves).
A new item moves by changing its `stage_id` to Live. A pending revision
becomes the item's current revision. A deletion removes the item, along with
the aliases and menu links that pointed at it.

Before any write the plan reports conflicts: another stage holds the same
logical item (`item_group_id`) or alias, Live changed after the stage's
version was made, or a staged alias points at an item that will not be on
Live. The publisher resolves each with Skip, Overwrite or Cancel. A review
step shows what a publish would change and the publish then runs only if the
snapshot still matches. If any step fails, the transaction rolls back and the
stage is unchanged. Caches are invalidated after the commit. See
[stage-workflow.md section 9](stage-workflow.md#9-publishing-a-stage-b400e).

---

## Categories

### Data model

A category is a named group of tags. The kernel calls them categories and
tags.

| Table | Holds |
|---|---|
| `category` | `id` (VARCHAR(32) machine name, the primary key), `label`, `description`, `hierarchy` (0 flat, 1 single parent, 2 multiple parents), `weight`, and an optional `owner_type` and `owner_id` pair for a vocabulary a plugin owns. |
| `category_tag` | `id` (UUID), `category_id`, `label`, `description`, `slug` (unique within its category when set), `weight`, `created` and `changed`. |
| `category_tag_hierarchy` | One row per parent link: `tag_id` and `parent_id`. A root tag has one row with a NULL parent. |

A tag may have more than one parent when its category's `hierarchy` is 2, so
the hierarchy is a graph rather than a tree. Two categories are seeded, `tags`
(flat) and `topics` (multiple parents), and the `stages` category holds the
stage tags. `CategoryService` (`crates/kernel/src/gather/category_service.rs`)
reads and writes categories and tags, with a cache that is cleared across
servers by the `Categories` cache generation. Its hierarchy reads, such as
ancestors, descendants and breadcrumbs, use recursive CTEs over
`category_tag_hierarchy`.

### Tags on items

A `CategoryReference(category)` field holds tags of one category as a JSON
array of tag UUID strings:

```json
{ "field_topics": ["550e8400-e29b-41d4-a716-446655440005", "550e8400-e29b-41d4-a716-446655440012"] }
```

There is no separate index table. The array is in `item.fields`, and Gather
filters on it. Every write checks that each value names a tag of the field's
category and that there are no more values than `cardinality` allows. The
item page resolves the field into `referenced_tags` (labels, slugs, route
URLs and ancestors) in two queries.

### Filtering by tag

Gather has four tag operators, all applied to a `CategoryReference` field:

- `has_tag` matches items holding one tag.
- `has_any_tag` matches items holding any of several tags.
- `has_all_tags` matches items holding every one of several tags.
- `has_tag_or_descendants` matches items holding a tag or any tag below it.

The first three test array containment on the field, using the field's
index when it is marked filterable. The last one runs a recursive CTE over
`category_tag_hierarchy` from the chosen tag down, and tests whether the
field contains any tag found. That is the costly one on a large site, and a
route such as `/topics/{slug}` resolves the slug to a tag and passes it to a
gather as a filter value. The filter operators and their SQL are in the
[Gather query engine](Design-Query-Engine.md).
