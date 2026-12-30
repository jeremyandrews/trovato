# Content import: `trovato import` (B167)

A site moving to Trovato brings its content with it: users, items and their
revision history, comments, URL aliases, redirects and tiles, each with the id
and the dates it already has. Before this command, every port wrote
`item`, `item_revision`, `comment`, `url_alias`, `redirect`, `tile` and
`users` with SQL in one transaction and then restarted the server, because
nothing told the running servers to drop their caches. Those ports depended on
table layouts that are not an interface, and skipped every check the kernel
makes on a write.

`trovato import <file>` is the interface instead. A port writes a file in the
format below; the kernel validates every record the way its own forms do,
writes the whole file in one transaction, and tells the running servers.

## Why a command, and only a command

Choosing a record's id and its created and changed dates is a migration
power. No form, route, JSON API or plugin host function offers it, and this
design adds it to none of them:

- The importer is a module of the kernel crate (`crates/kernel/src/import/`),
  reached only from `trovato import` in `main.rs`: in the command's own
  process, or in the running server through an import job the command queues
  ("Imports run inside the server", below), which no route, API or plugin can
  queue (`import_job` is a protected table). Its write statements are
  private to that module. No `CreateItem`, `UpdateItem`, `CreateComment` or
  other input struct gains an `id` or a date field, so no existing caller can
  set one by accident or by being asked to.
- The command runs as the operator, the same bypass every other command runs
  with (`docs/cli-reference.md`): whoever can run it already has the database.
  There is no acting user to gate, so the per-user write gates (publish,
  promotion, authoring, field access) are not asked; the checks on the
  *values* are, as for an administrator.
- Passwords are never read from argv or written to the log. A user record
  carries a password **hash**, never a password, and only a hash the kernel
  verifies.

## The file

Newline delimited JSON (`.ndjson`): one JSON object per line, UTF-8. Blank
lines and lines starting with `#` are skipped, so a port can comment its
output. Every record has:

| Key | Meaning |
|---|---|
| `type` | `user`, `file`, `item`, `revision`, `translation`, `comment`, `alias`, `redirect`, `tile`, `grouptype`, `membership`, `invitation`, `relationship`, `book_page` or `delete`. |
| `id` | The record's id, a UUID the caller chooses (a `grouptype` has none: its `machine_name` is its identity; a `book_page` has none either: its `item` is). It is the record's identity: importing the same id again updates that record, never a second one. |

and the keys of its type below. A key the type does not have is an error
(a misspelt `chnaged` fails the import rather than being ignored). Dates
(`created`, `changed`) are either Unix seconds (`1554112800`) or an RFC 3339
string (`"2019-04-01T10:00:00Z"`).

**Order.** A record may refer only to records on earlier lines or already
stored: users before the items they wrote, an item before its revisions, its
translations and its comments, a translation before its own revisions, a parent
comment before its replies. A port that writes the file in
that order (which a dump of the old site's tables naturally is) never notices
the rule; a reference to a later line fails with that line's number.

### `item`

The item as it is now: its current revision.

| Key | Required | Meaning |
|---|---|---|
| `item_type` | yes | Content type machine name; must exist. A different type from the stored item's changes its type (below). |
| `title` | yes | Non-empty, at most 1000 bytes (the forms' limit). |
| `author_id` | yes | A user id, stored or on an earlier line. |
| `created` | yes | Authored on. |
| `changed` | yes | Last changed; the current revision's date. Not before `created`. On a change, not before the stored `changed`. |
| `status` | no | 0 or 1; default 1. |
| `promote`, `sticky` | no | 0 or 1; default the content type's publishing defaults. |
| `language` | no | A configured language; default the site's default language. |
| `fields` | no | The field values, as the JSON API takes them; default `{}`. |
| `revision_id` | no | The current revision's id. Default: a new one. |
| `revision_author_id` | no | Who saved the current revision. Default `author_id`. |
| `log` | no | The current revision's log message. |
| `comment_mode` | no | `inherit`, `open`, `closed` or `hidden` (B239); default `inherit`. |

The comparison that decides *unchanged* covers the item: `title`, `author_id`,
`status`, `promote`, `sticky`, `language`, `fields`, `created`, `changed` and
`comment_mode`. `revision_id`, `revision_author_id` and `log` describe the
revision a create or a change writes, and do not make a change on their own.

**Changing an item's type.** An `item_type` that differs from the stored
item's changes the item to the new type, as a new revision, so a post a
migration filed wrongly (a story that was really a blog post) is corrected by
importing again. The record carries the new type's fields, and they are
checked against the new type alone: the stored fields belong to the old type
and are never consulted, so a value the new type refuses fails the import
naming the field, and a type that does not exist fails it too. A type change
counts as a change even when every other value matches. The revision `log`
defaults to `Type changed from A to B`. The old revisions stay as they were,
under the item. The item keeps its id, comments, translations,
URL aliases and redirects (author and dates are the record's, as for any change): an alias is never rewritten by a type change, so
old URLs keep working. File references are synced to the new fields as for
any change. A change that involves a group type, or moves content of a group, is refused. The change is written by `ItemService::change_type_in`, inside the
import's transaction. Revisions do not record the type they were written under, so a `revision` record is checked against the item's current type.

`comment_mode` is the item's own override of its content type's comment
setting (`crates/kernel/src/content/comment_settings.rs`): `inherit` defers to
the type, and the other three win over it for this item alone. A site
migrated from Drupal 6 maps `node.comment`: `0` (disabled) to `hidden`, `1`
(read only) to `closed`, `2` (read and write) to `open`.

### `revision`

A past revision of an item, for the history the revisions page lists, or of a
translation, for the history of its language.

| Key | Required | Meaning |
|---|---|---|
| `item_id` | yes | The item or the translation, stored or on an earlier line. |
| `author_id` | yes | Who saved it. |
| `title` | yes | As for `item`. |
| `created` | yes | When it was saved; not after the item's current revision. |
| `status` | no | 0 or 1; default 1. |
| `fields` | no | As for `item`. |
| `log` | no | Log message. |
| `source_revision_id` | no | Of a translation's revision only: the item's version that these words were made from. Without it, it is recorded as not known. |

### `translation`

An item's words in one language as they are now (BG167,
[`translations-as-items.md`](translations-as-items.md)). The words of the item's
own language are the `item` record's.

```json
{"type":"translation","id":"0193a5a0-0000-7000-8000-000000001a01","item_id":"0193a5a0-0000-7000-8000-000000001001","language":"it","title":"Il casale","author_id":"0193a5a0-0000-7000-8000-000000000003","created":"2019-05-02T10:00:00Z","changed":"2021-06-01T14:30:00Z","fields":{"body":{"value":"<p>Pietra antica.</p>","format":"filtered_html"}}}
```

| Key | Required | Meaning |
|---|---|---|
| `item_id` | yes | The item that is translated, stored or on an earlier line. |
| `language` | yes | A configured language, not the item's own. |
| `title` | yes | Not blank, at most 255 characters, as the translate form has it. |
| `author_id` | yes | Whose the translation is. |
| `created` | yes | When the item was first translated into the language. |
| `changed` | yes | Last changed; the current version's date. Not before `created`. On a change, not before the stored `changed`. |
| `status` | no | 0 or 1; default 1. With 0 readers get the item in its own language. |
| `fields` | no | The translated values, by field; default `{}`. A field left out, or `null`, is not translated, and reads as the item's. |
| `revision_id`, `revision_author_id`, `log` | no | As for `item`, of the translation's current version. |
| `source_revision_id` | no | The item's version that the words were made from, stored or on an earlier line. The translate screen says that the original changed since when a later version differs. Default: the item's current version. |

The past versions of the language are `revision` records whose `item_id` is the
translation's `id`, on lines after it. One of `status` 0 reads as the language taken off
the site, and going back to it does that.

**An id keeps its item and its language**, and an item has one translation into
a language: a second record for the same pair under another `id` is refused,
naming the id that holds it. A language that somebody added on the site has an
id too, so a file that brings that language names it.

**Which fields it holds** is the type's to say ("Which fields it holds" in the
design). The importer loses nothing quietly, so where a form leaves a value out,
the record is refused, by field:

- A field that is the same in every language (a number, a date, a photo without
  the setting "translatable") may be left out or have the item's own value.
  Another value is refused.
- Of a link, the title is translated. The record gives the link whole, with the
  item's address; another address is refused, unless the field is translatable.
- A field the type does not have is refused, and so is `_words`, the key under
  which titles of links are stored.

A **past** version is not refused for it: the item may have had another price then.
The value is left out. When it is not what the item holds now, the import warns,
with the line and the field, because it is kept nowhere unless the file brings the
item's own history too. Many lines of the same fields make one warning, which names
the first ten. A field that the type has dropped is kept, as in the versions that
were made here.

**Unchanged** compares `title`, the fields, `status`, `author_id`, `created` and
`changed`; of a `revision`, everything it says. What the item holds today, and which
fields are translated today, do not count, so a rerun writes nothing, also when a
value of the record was stored another way or not at all:

- A link without a title and one with an empty title are the same.
- What is stored and is not what the record says is another version: a
  `translation` record writes it, and a `revision` record is refused.
- What the record has and is not stored was left out when it was imported, and the
  record is unchanged. When it would be stored today, because the field is translated
  since, the import warns, with the line and the field. So a field added to a record
  that is imported already needs a later `changed` to be written.
- A version of the item named by `source_revision_id` may be gone. It is looked for
  only when something is written.

**A change** writes one version, dated `changed`, and the words it replaces stay in
the history of the language, whoever wrote them. When a later version is there
already, as a draft that waits is, it is dated after that one. A record earlier than
what the site has is refused, as for an item. The version says what its words were
made from; a record that changes a date and not the words, and does not say, keeps
what the version before it said. Other words clear the mark of a machine's draft; a
record that only changes a date leaves it.

**Kept time** (`retention_days`): a past version has none, as an item's has none, or
the next cron would delete an old history and the next import bring it back. The
current version keeps to the item's, so once it is replaced it expires as one that
was made here.

**A draft that waits** beside the published words is never lost. On a type
without moderation the import publishes its words and the draft goes on waiting. On
a moderated type the workflow holds as for an item: a change beside a waiting draft
is refused, a new translation takes a state of its `status`, and a transition that
`--as` does not allow is refused.

**What is refused**, besides: an item that is not there or is of another site; a
comment, a form submission or a translation as the item; and every translation, when
the site's default stage is not Live and the item is not on that stage: words in a
stage are not imported.

Measured on files of 200 records, a new translation takes about 14 statements (an
item 16), one that is there already 4, a past version of one 17, and a past version
that is there already 6.
A file without translations runs none of them.

### `comment`

| Key | Required | Meaning |
|---|---|---|
| `item_id` | yes | The item commented on. |
| `parent_id` | no | The comment replied to, on the same item. |
| `author_id` | yes | A user id. |
| `body` | no | Optional when `subject` is given: a comment needs a subject or a body, and a record with neither (or only whitespace) is refused with `a comment needs a subject or a body`. Left out or empty, it is stored as the empty string. |
| `body_format` | no | A text format that exists; default `filtered_html`. |
| `subject` | no | At most 255 characters (the comment form's limit). Trimmed; blank is no subject. |
| `status` | no | 0 unpublished, 1 published, 2 pending, 3 spam; default 1. |
| `created`, `changed` | yes | `changed` not before `created`. |

Whether the item's content type takes new comments is not asked: that setting
decides what visitors may post, and a closed thread keeps the comments it
already has. Older sites (Drupal 4 and 5) stored comments with a subject and
no body; such a record imports, and the thread shows its subject with no empty
body under it. The rule is the one the comment forms and the JSON API apply
(`require_subject_or_body` in `models/comment.rs`). A stored comment is not
moved to another item or parent (its depth was set when it was written); its
other values are updated in place.

### `alias`

| Key | Required | Meaning |
|---|---|---|
| `source` | yes | The system path, `/item/<id>` for an item. |
| `alias` | yes | The address, as the alias form normalises it (leading `/`). |
| `language` | no | Default the site's default language. |
| `created`, `changed` | yes | |

The stage is the live stage, as for every alias the forms create on it.

### `redirect`

Needs the `trovato_redirects` plugin's table.

| Key | Required | Meaning |
|---|---|---|
| `source` | yes | The old path, canonicalised as the redirect form does. |
| `destination` | yes | A local path or an `http(s)://` URL, as the form allows. |
| `status_code` | no | 301, 302, 303, 307 or 308; default 301. |
| `language` | no | Default none (every language). |
| `created` | yes | The table has no `changed`. |

### `tile`

| Key | Required | Meaning |
|---|---|---|
| `machine_name` | yes | As the tile form checks it. |
| `label`, `region` | yes | |
| `tile_type` | no | Default `custom_html`. |
| `config` | no | For `custom_html`, `{"body", "format"}`; the format must exist. |
| `visibility` | no | As the tile form stores it. |
| `weight` | no | Default 0. |
| `status` | no | 0 or 1; default 1. |
| `created`, `changed` | yes | |

### `user`

| Key | Required | Meaning |
|---|---|---|
| `name` | yes | As the "Add user" form checks it; unique ignoring case, among the accounts of the run's own site. The login name; never changes meaning. |
| `mail` | no | Unique ignoring case when given; empty or left out is an account with no address, which logs in by name only. |
| `display_name` | no | Shown to readers in place of `name` (item bylines, comments, feeds). At most 255 characters, trimmed, no control characters. Empty or left out shows `name`. Never unique: it names nobody. |
| `status` | no | 0 blocked, 1 active; default 1. |
| `created` | yes | |
| `password_hash` | no | An Argon2 PHC string (`$argon2id$…`) or a hash from the site being migrated (below). Anything else is refused. Without one the account has no password and cannot sign in until `trovato user reset-password` (or a password reset) sets one. |
| `roles` | no | Role names that exist; never the superuser flag. |

A hash from the site being migrated is stored as given and verified by
`models/legacy_password.rs`. Four forms are known:
`$2y$` bcrypt (Drupal 10.1 and later),
`$S$` salted SHA 512 (Drupal 7 to 10.0),
`$P$` and `$H$` portable MD5,
and the `U$` prefixed form of an account Drupal 6 upgraded.
A hash whose work factor is out of range is refused like any other format: a
bcrypt cost outside 4 to 16, or a portable hash iteration count outside 2^7 to
2^20.
The account signs in with its old password, and that sign in replaces the hash
with an Argon2id hash, with no security event: the credential is the same, so
`password.set` and `password.changed` would not be true. A sign in against such
a hash still makes one Argon2id verification, so its time does not tell the
account from any other. A hash in any other format is refused, and the refusal
never repeats it.

A user record without `password_hash` leaves a stored password alone, so a
password set with `reset-password` after the first run survives every later
run. Roles listed are granted; none is taken away. The users table has no
`changed`. A refused hash is never repeated in the error. No
`tap_user_register` fires, so a migrated account gets no welcome mail.

Tiles are on the live stage; a `machine_name` another tile holds there is
refused, naming that tile.

### `file`

A file a migration already copied into the site's own file store (a local
directory, `UPLOADS_DIR`, or an S3 compatible bucket with `FILE_STORAGE=s3`),
from the old site's export. The importer never uploads, moves or rewrites a
byte of it: it only reads the file at `path` through the site's own file
store ([`FileStorage::read`]) to check and measure it, then registers a
`file_managed` row pointing at that same path. On a local directory, a
symlink on the path is resolved and checked to still lead inside the
directory before the file is trusted at all; an S3 compatible bucket has no
directory for a symlink to escape, so that check does not apply there.

| Key | Required | Meaning |
|---|---|---|
| `owner_id` | yes | A user id, stored or on an earlier line. |
| `path` | yes | Where the bytes already sit, relative to the file store, and the address the file is served at (`/files/{path}`). On a `host` mode install, for a site's import (`--site`), relative to the site's prefix: copy the file to `{site id, simple}/{path}`. No absolute path, no `..`, and on a local directory, no symlink leading outside it; on a site, not under `styles/` or `site-static/`. |
| `filename` | yes | The name shown to users. Its extension must agree with `mime_type` ([`EXTENSION_MIME_TYPES`]). |
| `mime_type` | yes | Checked against the bytes' magic numbers and the allowlist, exactly as an upload's declared type is ([`FileService::validate_file`]). |
| `created` | yes | When the file was first stored on the old site. |

```json
{"type":"file","id":"0193a5a0-0000-7000-8000-00000000f001","owner_id":"0193a5a0-0000-7000-8000-000000000003","path":"2019/04/conference-photo.jpg","filename":"conference-photo.jpg","mime_type":"image/jpeg","created":"2019-04-01T10:00:00Z"}
```

Importing a `file` before the items that reference it (by its id in a File
field, or its `local://path` / `/files/path` embedded in a rich text field)
lets those items resolve it exactly as they would resolve an uploaded file:
`content::media::adopt_files` finds a managed file by id or URI alone, gives it
its media item, and does not care how it got there. A `file` record is written `Permanent`
(not the temporary status a fresh upload gets), since it is already attached
to the content that references it. Size is measured from the bytes the file
store holds, never trusted from the record. The file's storage path (and so
its URI) is fixed at creation: a later record for the same id may update its
owner, name, type and date, but not move it to another path.

**A site's files (hosted tenancy S16).** On a `host` mode install a
site's record is read from, and stored at, `local://{site}/{path}`, so every
object the site's files occupy is under its prefix; its `public_path` is
`/files/{path}`, so the content that names `/files/{path}` keeps working, on
that site's addresses only, and two sites may each import one `path`. A
`path` that starts with a site's id (another site's tree) is refused. An item's
`/files/{path}` reference finds the file by that address. Two files of one
site may not share an address. A file a site imported before this, stored at
`local://{path}`, keeps that URI on a rerun until `trovato files relocate`
moves it. The network's own records, and every record on a single site, keep
`path` as the storage key.

A ported site should also set `SERVE_UNMANAGED_FILES=false` once every file
has a `file` record: until then, a copied file with no record yet is served to
anyone as an unmanaged file (see `docs/design/production-hosting.md`).

### Groups

A site with groups (`docs/groups.md`) imports four more record types, and
`trovato export groups` writes them. A group itself is an `item` record whose
`item_type` is a group type, with the fields, dates and revision of any other
item; the records below add what a group is around that item.

Order, as for every record: a `grouptype` before the groups of that type, the
groups before the records that name them, and users and content before the
memberships and relationships that name them.

#### `grouptype`

A group type, identified by its `machine_name`; it has no `id`. Every other key
is a setting of `docs/groups.md` ("Concepts") and is optional, with the default
the admin screen gives: `label` (required), `visibility` (`public`, `private`),
`join_policy` (`open`, `request`, `invite`, `closed`), `creator_membership`,
`creator_roles`, `content_types` (a list of `{"item_type", "cardinality"}`),
`max_members`, `invite_expiry_days`, `path_key`, `governs` and `roles` (each
`{"name", "label", "scope", "site_roles", "admin", "permissions"}` with `scope`
one of `outsider`, `insider`, `individual`). The type is checked as the admin
screen checks it: names, permissions, creator roles, cardinality of at least 1,
no group type listed as content, no content type dropped while items of it are
still in its groups. The item type of the same name must exist already, so a
port imports the site's content types (`trovato config import`) first. In a run
for a site (`trovato import --site`) that is one of the site's own content
types (`site_item_type`) or one of the network's; in a run for the main site,
one of the network's. A stored
type that differs is changed to what the record says; one that is the same is
unchanged.

#### `membership`

| Key | Required | Meaning |
|---|---|---|
| `id` | yes | The relationship's id. |
| `group_id` | yes | A group, stored or on an earlier line. |
| `user_id` | yes | A user, stored or on an earlier line. Never the anonymous user. |
| `state` | no | `active` (default) or `pending`, a request waiting for approval. |
| `roles` | no | Individual roles of the group's type; none by default. |
| `owner_id` | no | Who made it, a user. |
| `created` | yes | When the user joined. |

A user is in a group once: a second record for the same pair under another `id`
is refused, naming the relationship that holds it. An `id` keeps its group and
its user.

#### `invitation`

An invitation still open: a membership in the state `invited`. Keys: `id`,
`group_id`, `user_id`, `created`, `expires` (when it lapses; the next expiry run
deletes a lapsed one) and `invited_by` (a user, optional). The export leaves a
lapsed invitation out.

#### `relationship`

An item placed in a group. Keys: `id`, `group_id`, `item_id`, `owner_id`
(optional) and `created`. The item must exist, not be a group, and be of a type
the group's type lists.

#### What is checked

A record that breaks one of these fails the import with its line number and
nothing is written, as for every record; none is dropped quietly.

- `max_members`: an `active` membership that would take the group past the
  limit of its type. A `pending` or invited row does not count.
- `cardinality`: a relationship that would put an item in more groups of one
  type than the content type allows.
- A role that is not an individual role of the group's type, a content type the
  type does not list, a group that is not a group, a user that is not a user.

The join policy is not checked: a migration brings the memberships a site
already has, whatever the policy it now sets.

#### Counts, caches and reruns

`group_stats` is recounted from the relationship rows of every group a record
names, so a group's `member_count` and `content_count` are right after the
import and a rerun repairs a count that drifted. A new group starts with counts
of zero. Servers drop their copy of the group types and the grants computed from
them when the import commits. A rerun of the same file reports every record
unchanged. No plugin tap fires and no invitation or approval mail is sent.

A `grouptype` record belongs to the site the run is for: the network's type in a run for the main site, one site's type in a run for that site. A name is one owner's, so a site run refuses the name of a network type.
A type record that lowers `max_members` or a cardinality below what is stored,
or drops a content type still in use, fails on its line. `trovato export groups`
reads everything from one database snapshot and logs on standard error, so its
standard output is only the file.

Memberships, invitations and relationships have no `delete` record: remove them on
the group's own screens. A group is an item, so an `item` delete record removes it.

#### Export

`trovato export groups [--output <file>]` writes these records, in this order:
every group type, every group (as `item` records), every membership, every
open invitation and every content relationship, with the ids and dates stored.
It writes nothing else, so users, content types and the items placed in groups
move by their own records. Importing the file into a site that has those, and
none of the groups, reproduces every group, membership, role and relationship;
importing it again changes nothing.

### Book outlines

`trovato_book` keeps an outline as one row per page, `book_page`, keyed by the
item. The `book_page` record places one item in one book:

```json
{"type":"book_page","item":"0193a5a0-0000-7000-8000-0000000b0001","book":"0193a5a0-0000-7000-8000-0000000b0000","parent":"0193a5a0-0000-7000-8000-0000000b0000","weight":10}
```

| Key | Required | Meaning |
|---|---|---|
| `item` | yes | The item that is the page. It is the record's identity (there is no `id`): an item is in at most one outline, so importing the same `item` again moves the page. |
| `book` | yes | The item that is the book's root. The root names itself: its `book` is its own `item`. |
| `parent` | no | The parent page's item; absent or `null` for the root. |
| `weight` | no | Order among siblings, an integer; 0 when left out. Ties sort by title, as in the book's own screens. |

A page is written as the plugin's own screens write it, so the outline shows its
navigation (the trail, previous, up, next and the tree) with no further step.
A rerun reports every record unchanged; one changed `parent`, `book` or
`weight` is one update.

**What is checked.** Each refusal names its line, and as for every record
nothing is written.

- `trovato_book` must be enabled on the site the run is for (the site, with
  `--site`).
- `item`, `book` and `parent` must be items of that site, stored or on an
  earlier line. An item of another site is refused, and so is a translation.
- A root (`item` equal to `book`) has no `parent`. A page of another item with
  no `parent` is a top level page of its book, as the place screen writes it
  for a blank parent.
- Once the whole file has been read: the book has a root, each `parent` is a
  page of the same book, and no page is under itself.

A `parent` may therefore be written on a later line than its child, as long as
the items come first. A `book_page` record naming an item that is neither
stored nor in the file is refused.

**Delete.** `{"type":"delete","kind":"book_page","id":"<item>"}` takes the item
out of its outline and leaves the item, as the plugin's remove screen does: a
page's children go to its parent, and removing a root removes the whole book. A
`delete` of the item itself does the same first, so no page is left under a
page that is gone. An item in no outline is unchanged.

**Export.** `trovato export books [--site <site>] [--output <file>]` writes the
`item` record of every Live page, then the `book_page` records, each book from
its root down, siblings by weight. A page whose parent or book root is not a
Live item of the site is left out, so the file never names an item it does not
carry. Importing the file into a site that has the
pages' authors and content types, with `trovato_book` enabled, reproduces the
outlines; importing it again changes nothing.

## Upsert by id

Each record is looked up by its `id`:

- **Absent**: created, with that id and those dates.
- **Present and identical** to what the record says: nothing is written. No
  new revision, no `changed` bump. Counted *unchanged*.
- **Present and different**: updated. For an item that means a new revision,
  dated the record's `changed`, carrying its title, status and fields, with
  the item row pointing at it, as an edit through the form makes one. For the
  other types, the row is updated in place to what the record says.

A **revision** is the exception: revisions are immutable (the
`item_revision_immutable` trigger, unchanged here). A stored revision whose
record now says something different fails the import, naming the line; it is
never rewritten. An item's *current* state changes by a changed `item`
record, which adds a revision.

So a rerun of the same file writes nothing and reports 0 changes; editing one
record and rerunning reports exactly 1. Records absent from the file are left
alone unless a `delete` record names them (below).

## Delete

```json
{"type":"delete","kind":"item","id":"0193a5a0-0000-7000-8000-00000000f001"}
```

A migration reruns, and its source can drop a record between runs as easily as
it can change one. `kind` is `item`, `translation`, `comment`, `alias`, `tile`, `file`,
`user` or `book_page` (not `revision`, immutable and never deleted on its own, and not
`redirect`, out of scope here); `id` is the id the matching create used.

Each delete calls the same path the admin delete button calls, `Item::delete_in`
for an item and the equivalent for the others, inside the import's own
transaction, never a bare `DELETE` that skips the kernel's own cleanup:

- **`item`**: removed with its revisions (`ON DELETE CASCADE`), its comments
  (the same cascade), its URL aliases and menu links, and its queued embed
  jobs, exactly as `ItemService::delete` removes one. The database trigger
  that queues a removal from the static search index fires on the same
  `DELETE FROM item` either path runs.
  Its translations go with it, in every language, with their history. Naming a
  translation's id is refused.
- **`translation`**: taken off the site, as **Remove** on the translate screen
  does: the language gets a version that is not published, its words stay in its
  history, and going back brings them back. Counted *deleted*; a language that is
  off the site already is *unchanged*. No record deletes the words for good, which
  a person does on the site. On a moderated type it is the move to an unpublished
  state, refused while a draft waits.
- **`comment`**: removed with its replies (`ON DELETE CASCADE` on `parent_id`),
  exactly as the admin delete link removes one.
- **`alias`**: removed by id, exactly as the admin delete link removes one.
- **`tile`**: removed by id, exactly as the admin delete link removes one.
- **`file`**: unregisters the `file_managed` row inside the transaction, as
  every other kind does, then removes the bytes behind it once the
  transaction has committed, never before: deleting storage is not
  transactional, so doing it earlier could remove bytes a later line's
  failure then has no way to put back, and it would also make `--dry-run`
  remove real bytes, which it must never do. The bytes matter because a row
  kept with no bytes behind it still denies access as a managed file would,
  but a path with bytes and no row is unmanaged and served to anyone
  (`ItemService::file_access`'s `Unmanaged` case; `FileService::delete`
  removes storage before the row for the same reason, though in the other
  order, since it has no surrounding transaction or dry run to keep safe
  first). So a rolled back import removes no bytes, and a committed one is
  left exposed for one short window: between the commit and the storage
  removal the command runs right after it, during which the path is
  unmanaged. A crash inside that window leaves the bytes on disk with
  nothing retrying their removal; no storage write in this command is
  crash-safe beyond that either. If a later `file` record in the same file
  registers new bytes at the exact path a `delete` just freed, the
  post-commit cleanup checks for that new claim first and leaves the bytes
  alone; a check it cannot answer is treated as a claim, not as permission to
  delete. Either way, the import has already committed by the time this
  runs, so neither case is turned into a failure of the command; both are
  added to the report's `file_cleanup_warnings` instead (and printed after
  the summary), so an operator who must act on it is told, not left reading
  only the server's own log.
- **`user`**: refused while anything stored still authors or owns it (an
  item, a revision, a comment or a file), while either of the two
  administrative provenance columns `User::delete_in` otherwise clears
  silently still names it (`config_revision.author_id`,
  `stage_deletion.deleted_by`), or while it is the site's one remaining
  active superuser. Every other way of deleting an account
  (`UserService::delete`, the admin delete button) hands a referencing row to
  the anonymous author, or clears a provenance column, instead of refusing;
  import does not, because a migration should not silently reattribute a
  site's content, or erase who did an administrative act, as a side effect of
  a line in a file, and should not be able to leave a site without an
  administrator. The import fails naming the record, and nothing from the
  file is written. Once a delete is allowed, the account's sessions are ended
  and its `account.deleted` security event is written, the same two
  consequences `UserService::delete` has, queued for after the import
  commits for the same reason the `file` bytes above are: ending a session
  is not transactional, and an event naming an account as deleted must not
  be written for an import a later line then rolls back.

An id a `delete` names that is not stored counts as *unchanged*: deleting
something already gone is not an error, so a rerun of the same file (the
normal case: a migration's source dropped a record once, and the file that
said so is applied again later) changes nothing the second time. A `delete`
and a create or change of the same id in the same file are refused, in either
order: the file is contradicting itself about whether the record should exist.

`Counts` gains a `deleted` field alongside `created`, `updated` and
`unchanged`, counted against the kind the delete named (an `item` delete
counts in the `item` line of the summary, not a separate one), and included
in the total the command reports changed.

## Validation

Every record is validated before it is written, and every check is one
the kernel already makes on its own writes:

- **Items and revisions**: the content type must exist; `fields` pass
  `field_value::check_json_fields` (the JSON API's check: each declared field
  in a shape its type reads, a long text's format one the writer may use) with
  every text format the site has (with `--as`, those that user may use); the
  required fields the forms require (`compound::validate_required_fields`);
  then the checks `ItemService` runs on every create and update, in the same
  order: page builder pages against the component registry, owned category
  references, field cardinality and category references
  (`field_values::validate_field_values`), and the file references the fields
  hold (`file_refs`), which are recorded with the item as a form save records
  them. The title length is the forms' limit. A Link field's `uri` must be an
  absolute `http`/`https` URL or a local path; a List field's value must be one
  of its `settings.allowed_values` keys; a Telephone field is filled in with
  its E.164 form (when one can be derived from it) before the check runs, as
  on every other write path; a DateTime field's `value` must be a local time
  (`YYYY-MM-DDTHH:MM[:SS]`) that exists in its `zone`, an IANA name, and `utc`
  is computed from the two on the way in (one written in the file is
  replaced). An item's `comment_mode` must be `inherit`,
  `open`, `closed` or `hidden`.
- **Translations and their revisions**: each value as that of the item's field,
  by the checks above, over what the item and the stored translation hold. What
  judges the item as a whole is not asked again: required fields, which the item
  has, and the type's rules.
- **References**: every id a record names (author, item, parent comment) must
  be stored or on an earlier line.
- **The other types**: the checks their forms make, listed per type above.

A record that fails fails the whole import: the command prints
`line <n>: <what is wrong>`, exits nonzero, and nothing from the file is
written.

## One transaction

The whole file is applied in one database transaction: every record is
validated and written in turn inside it, and it commits only when the last
line has passed. A failure anywhere rolls all of it back. `--dry-run` runs
exactly the same validation and writes, then rolls back, and reports what it
would have done.

The database triggers keep everything derived current inside that
transaction, as they do for a form save: an item's `search_vector`
(`trg_item_search`, comments included through `trg_comment_search`), the
static search index queue (`item_search_index_queue_*`,
`comment_search_index_queue_*`, `url_alias_search_index_queue`), comment depth
and an item's comment count.

At commit, if anything changed, every cache kind is bumped once
(`cache::clear_everywhere`, the path `trovato cache clear` takes), so every
running server drops its copies and serves the imported content on its next
request, with no restart. One audit row (`import`) records the counts.

A large file takes minutes, longer than the content type registry's reload
interval (`CACHE_TTL_CONTENT_TYPES`, 60 seconds by default). An item's type is
read from the database when the registry has no copy of it, never taken as
absent: before B451 a 50,000 record file failed at the line it reached at 60
seconds with "content type 'page' does not exist", because the registry's
copies then expired on that clock. Since B332 they no longer expire (a reload
removes a type only once its row is gone), and the fallback stays for a type
another server wrote that this server's reload has not reached yet.

## Memory

An import reads the file one line at a time and keeps nothing of a record
once its line is written. What it keeps for the whole run is:

| What | Per record | Why |
|---|---|---|
| `touched` and `deleted`: the kind and id of every line | 40 to 75 bytes (a 32 byte key in a hash set whose buckets double as it grows) | A delete and a create of the same id in one file are refused, in either order. |
| The report's counts | nothing: one counter per record type | The summary the command prints. |
| `security_events`, `role_grants` | per `user` record that creates or changes an account, one security event of a few hundred bytes (a small JSON object of details), and 32 bytes per role it grants | Written in the run's transaction just before it commits. A file of 10,000 new accounts holds a few MiB of them; the measurements below have 25 accounts. |
| `file_bytes_to_remove`, `users_to_revoke_sessions` | one uri or id per deleted file or account | Acted on after the commit, never before. |

The ids for a 50,000 record file come to about 2 MiB. Everything else the
process holds is what any `trovato` command loads before it reads a line: the
plugins, compiled, and the templates, parsed. That is the import's floor, and
it does not move with the file.

Measured on 2026-12-04 (B451) on macOS, release build, against a fresh
database each run, with `scripts/import-memory.sh`. The files are written by
`crates/kernel/examples/import_fixture.rs` in the mix of a real migrated site:
users, then items each with a past revision, five threaded comments, an alias
and, for every other item, a redirect. Peak resident memory of the import
process alone:

| File | `--dry-run` | Import |
|---|---|---|
| Empty | 162.5 MiB | |
| 5,006 records (586 items, 2,930 comments; 5 MB) | 166.6 MiB | 160.7 MiB |
| 50,005 records (5,880 items, 29,400 comments; 52 MB) | 167.0 MiB | 163.4 MiB |

The empty and 5,006 record runs are of the binary before B451 read content
types past the registry's expiry; both finish in under a minute, before any
entry expires, so the change does not reach them. The same binary could not
finish the 50,005 record file: both modes failed at line 12,887, 60 seconds
in, having peaked at 161.7 MiB (dry run) and 160.6 MiB (import). The 50,005
record row is the binary with the fallback, the one change between the two.

Ten times the file peaks within three MiB of the smaller one, and every run
within five of an empty file: inside the noise between two runs of the same
file, which is about six. The id set is the one term that grows with the
file, and it stays under the startup peak until a file of a few million
records. A heap snapshot of the 50,000 record dry run
(`heap` with `MallocStackLogging`) held about 86,200 live allocations and 19
to 22 MB throughout, from the first minute to the tenth; the largest sites
were the parsed templates and the registries filled at startup, and the only
site that grew was the hash set above.

So within what was measured, and as far as the id set lets the arithmetic
go past it, an import needs no more memory than starting any `trovato`
command: a file of half a million records adds about 25 MiB of ids, and a
few million records approach the startup floor itself. Accounts add their
security events on top (above). These are the import process's own numbers:
a container that runs an import beside a server needs room for both floors
and for the server's own working set, which was not measured here. Since
B458 the import runs inside the server instead (below), and pays no second
floor.

The import's speed is another matter: a comment insert does more work as the
transaction grows, and the 50,000 record file took eleven minutes against
fifteen seconds for the 5,000 record one.

## Imports run inside the server

B451 showed the import needs no memory beyond any `trovato` process's startup
floor. The trouble was that a site importing while it served paid that floor
twice: once for the server, and once more for a `trovato import` process
beside it in the same container. Since B458 the import runs inside the server
that is already serving the site, and adds only its per record memory to it.

### The floor, broken down

Measured on 2026-12-04 (B458) on macOS, release build, with the site's nine
default plugins enabled, using `footprint`, `vmmap --summary` and `heap` on
the live process. An idle server after two page requests, and a
`trovato import - --dry-run` process waiting on its first line:

| | Server, idle | Import, before its first line |
|---|---|---|
| Resident set (`ps`) | 116.6 to 118.9 MiB | 111.2 MiB |
| Heap pages, dirty (`Malloc Small`) | 72 MB | 70 MB |
| of which live allocations (`heap`) | 19.5 MB in 109,265 blocks | 17.5 MB in 84,472 blocks |
| of which freed but kept by the allocator | about 50 MB | about 53 MB (77% of the heap zone) |
| Binary text, clean and file backed (`__TEXT`) | 29 MB | 23 MB |
| Thread stacks | 5.5 MB (69 threads on a 32 core machine) | 4.9 MB |
| Compiled WebAssembly code and other anonymous mappings (`Untagged`) | 1.4 MB | 1.4 MB |
| Everything else (`__DATA*`, allocator metadata, page tables) | about 7 MB | about 7 MB |
| `phys_footprint` (dirty memory) | 86 MB | 83 MB |

A process holds one `wasmtime` engine (`plugin::runtime::create_engine`; the
other `Engine::new` calls under `host/` are in tests) and one compiled module
per enabled plugin, nine here. Their code is about 1.4 MB. The pooling
allocator's reservation is address space, not memory (`Guard`, 385 GB
virtual, nothing resident). So the floor is, in order: heap the startup freed
and the allocator kept (plugin compilation and template parsing are the big
transient users), the live heap of the registries and parsed templates, the
binary's text, and thread stacks. None of it is the import's, and an import
job inside the server reuses all of it: `import()` takes the server's
`AppState`, so no plugin is compiled and no template parsed a second time.

On this machine on this day an empty `--dry-run` in process peaked at 108.8
MiB and the 5,006 record dry run at 109.1 MiB (`time -l`), lower than the
162.5 and 166.6 MiB B451 recorded above; the difference was not chased.

### The job

`trovato import <file>` asks the database whether a server is serving the
site: every server's import worker holds a shared advisory lock
(`import::job::PRESENCE_LOCK`) on its listening connection for as long as it
runs, so the answer comes from the site's own database, goes away with a
crashed server's connection, and a command pointed at another database never
sees this site's servers. With a server there, the command:

1. stores the file through the site's file storage (`FILE_STORAGE`, a
   directory or S3) under a working name, `.trovato-import-<job>.ndjson`, that
   the file routes refuse, so no route serves it;
2. queues a row in `import_job` (tenant, file, dry run flag, state, progress,
   report, error and its line, timestamps, the server that claimed it) and
   sends a Postgres `NOTIFY`;
3. waits, printing the line the job has reached every few seconds, then the
   same result lines as an import in process, and exits nonzero when the job
   failed, with the failing line as before.

The server's worker wakes on the `NOTIFY` (or every 30 seconds without one),
claims the oldest queued job, streams the upload from storage line by line
into the same `import()` (`Input::Stored`), inside the job's tenant scope, and
removes the upload when the job ends, whether it succeeded or failed. A
removal that fails is recorded on the job (`upload_removed`) and tried again
before the server next claims a job, so no import file stays in the site's
storage. The command removes its own copy only once the job is over, so a
command interrupted while a server runs its job leaves that server's file in
place. The
guarantees are the ones above, unchanged: one transaction, nothing written
when any line fails, `--dry-run` writes nothing, the delete after create
checks refuse, the file format is the same.

**One per process, one per tenant.** A server's worker runs one job at a
time, so a server process never holds two imports. A tenant has at most one
running import across every server: the claim skips a tenant whose job is
running, or has committed and not yet finished (its upload still being
removed and its result recorded), and a unique index on a running job's tenant
(`import_job_one_running_per_tenant`) refuses the second when two servers
claim at the same moment. A further job waits, queued. These are fixed rules,
not settings.

**The job commits with the import.** The job is marked succeeded inside the
import's own transaction, just before it commits, and only while it is still
running and still claimed by this server. A running job's server renews a
heartbeat every five seconds. A job whose heartbeat is a minute old belongs to
a server that stopped: its transaction ended with its connection, so nothing
was written, and whichever server or waiting command looks next marks it
failed and removes its upload; a waiting command looks every 15 seconds,
a server before every claim. It is never queued again; the operator runs the
command again. A server that only stalled for a minute and then reaches its
commit finds the job no longer its own, and rolls back.

**The fallback.** With no server running, the command imports in its own
process exactly as before and prints `No server is running for this site;
importing in this process.` first. `--in-process` forces that path (an offline
load, a fresh install). A job no server claims within 30 seconds while no
server is present is withdrawn and imported in process. Whichever path ran,
the database ends the same (`import_job_test.rs` compares the rows): the
command runs its own import in the same tenant scope the server's job would
run in, the main site's when no site is named.

**Tenants.** A job carries its tenant (`--site <machine_name>`, the main
site otherwise) and runs in that tenant's scope. Since B458 the importer
reads and writes only the run's site: an `item`, `revision`, `translation`, `comment`,
`tile` or `file` record, or a `delete` of any kind, naming an id another site
holds fails with "belongs to another site", new rows are stored with the run's
tenant, and `user` records create, update and delete
the run's own accounts only: a run for one site writes that site's accounts, a
run for the main site writes the default tenant's, and an id held by
another tenant fails naming it. Names and addresses are unique within the run's
tenant, a site account is made a member of its site, and `roles` name the site's
own roles in a site run. A file loads a whole site: its accounts, then its content
authored by them (`account_tenant_test.rs`). `trovato export users --site` writes the accounts back. `import_job` is a protected table no plugin may
name and no gather may read: a row in it is an import the server runs as the
operator, with the power to choose ids and dates.

### Before and after

The same release binary, the 50,005 record file (5,880 items, 29,400
comments; 52 MB) imported for real through a running server, sampled every
second with `ps`:

| | Resident set |
|---|---|
| Server, idle | 116.6 MiB |
| Server, peak during the job | 124.8 MiB (+8.2 MiB) |
| Server's dirty peak (`phys_footprint_peak`) | 84 MB, its startup peak, unchanged |
| The waiting `trovato import` process, peak | 71.0 MiB, while it reads and uploads the 52 MB file; for the 5,006 record file, 26.0 MiB |

Next to B451's numbers above: an import in its own process peaked at 160 to
167 MiB, all of it a second floor, on top of the server. As a job, the same
50,005 records cost the server 8.2 MiB, the id set and the allocator's
working room, and the server stays at 124.8 MiB afterward (the allocator keeps
what it used). The job took 14 minutes, with a full build running on the same
machine; the import's speed did not change and is not this section's subject.

### Why this is the multi tenant answer

A hosted network serves many sites from a few server processes. If each site's
import were a process of its own, every import would pay the whole floor, and
a container sized for its server would fail the first large import; sizing
every container for two floors wastes the second one all the time it is not
importing. Inside the server, the floor is paid once per server process, no
matter how many sites import, and the per tenant rule keeps two imports of one
site from contending while imports of different sites run on different
servers. A site the size of KernelTrap (about 3,600 items and 15,000 comments,
roughly half the measured file) adds a few MiB to a server of about 117 MiB,
well inside a 320 MiB container.

### Floor reductions found, not made here

Each is a follow up; none is part of B458.

- **Give freed heap back after startup.** About 50 MB of the floor is heap the
  startup freed and the allocator kept. Calling `malloc_zone_pressure_relief`
  (macOS) or `malloc_trim(0)` (glibc) once the plugins are compiled and the
  templates parsed should return most of it: expected saving 30 to 50 MB per
  process. Using `jemalloc` or `mimalloc` with decay would do the same and is a
  new dependency.
- **Compile plugins one at a time, or cache their compiled code.** Plugins are
  compiled in parallel (`spawn_blocking` per plugin), so the startup's heap
  peak holds several Cranelift compilations at once. Compiling sequentially
  lowers that peak (and so what the allocator keeps); caching each module's
  compiled code on disk (`Module::serialize`, then `deserialize_file`, which
  maps the code) removes the compilation from every start after the first.
  Expected saving: most of the 50 MB above, and seconds of startup.
- **Size the runtime to the container.** The Studio runs 69 threads (one
  worker per core plus blocking threads); in a container limited to one or
  two cores Tokio starts fewer, so the 5.5 MB of stacks is mostly a large
  machine's cost. Setting the worker count from the container's CPU limit is
  worth a few MB at most.
- **Stream the upload.** The waiting command reads the whole file before it
  stores it (`FileStorage::write` takes the bytes), 71 MiB for a 52 MB file,
  briefly. A streaming write would hold one buffer.

## What the import does not do, on purpose

- **No plugin taps** (`tap_item_presave`, `tap_item_insert`, `tap_item_update`,
  `tap_item_delete`, `tap_comment_insert`, `tap_user_register`, …). A presave
  tap may rewrite the fields, which would store something other than the file
  and make every rerun a change; the notification taps send mail to
  subscribers and new users, which a migration of ten years of content must
  not. A plugin that keeps its own state in step with an item (scheduled
  publishing's timers, for one) never heard `tap_item_insert` or
  `tap_item_update` for an item import wrote in the first place, so a `delete`
  record has nothing of that plugin's to clean up either; where it does (an
  item created on the live site, later removed by an import's `delete`), the
  plugin's own handling of a since-vanished item is the same whether the item
  went by an admin delete or by this. Search plugins are reached through the
  search index queue the triggers fill, not a tap.
- **No automatic aliases.** Pathauto runs on item creates through the forms;
  an import writes the aliases its file lists and no others, so a site keeps
  the addresses it had.
- **A moderated item moves by its workflow.** On a moderated type a record's
  `status` asks the type's workflow for a transition from the state the item
  row is in, and the revision records the state it reaches. A record the
  workflow has no transition for fails, as does one whose `--as` person lacks
  its permission; an import without `--as` holds them all. An item with a draft
  waiting beside its published version is not changed. A new item is placed in
  the workflow's default state or the first state with its status, and an
  `--as` person must hold the transitions of a way there. A record that changes
  an item's type is first a move in the workflow of the type it leaves.
  Past `revision` records carry no state, which reads from their status
  (`docs/design/moderation-workflows.md`, section 4).
- **No AI embeddings** are queued; the kernel's embed job runs on the next
  save of each item.
- **No implicit deletes.** Records absent from the file are left as they are;
  only a `delete` record ("Delete", above) removes one, and only by id.
- **No file uploads or copies.** A `file` record registers a file a port has
  already placed in the files directory; the importer never fetches, uploads
  or writes bytes of its own. Image style derivatives are not generated at
  import time either — the existing on-demand route makes one the first time
  it is requested, the same as for an uploaded original.

## Output

```
$ trovato import site.ndjson
Imported site.ndjson (412 lines):
  user: 2 created, 0 updated, 0 unchanged, 0 deleted
  item: 50 created, 0 updated, 0 unchanged, 1 deleted
  revision: 100 created, 0 updated, 0 unchanged, 0 deleted
  ...
Running servers have dropped their cached copies; the next request reads the database.
```

`--dry-run` prints `Would import`, and never bumps a cache.

## Inventory: how each record is created today

| Record | Entry point | Model write | Validates | Fires | Stamps |
|---|---|---|---|---|---|
| item | `ItemService::create_moderated` (`content/item_service.rs`) | `Item::create_with_file_refs` (`models/item.rs`), own tx | write gates (publish, promotion, authoring, field access), page builder, owned category references, `field_values::validate_field_values`, file references; routes add `check_json_fields` / the form builder and the title length | `tap_item_presave`, pathauto alias, `tap_item_insert`, `tap_item_update_index`, embed job, audit `create` | `Uuid::now_v7()` for item and revision, `created` (unless authored on is set by `administer content`) and `changed` now |
| item update | `ItemService::update_moderated` | `Item::update_with_file_refs`, own tx | the same, against the stored item | presave, pathauto, `tap_item_update`, index, item cache, audit `update` | new revision `now_v7()`, `changed` and revision `created` now |
| revision | only as a side effect of the two above | | immutable by trigger once written | | |
| translation | `ItemService::translate_with` (`content/item_service.rs`) | `ItemService::write_translation`, any connection: the import's too | who may translate, field access, `translation::refusal`, workflow, links | `tap_item_update` on the item, menu cache, audit | `now_v7()` for both, `created`/`changed` now |
| comment | `CommentService::create_with_mail` (`services/comment.rs`) | `Comment::create` (`models/comment.rs`, any executor) | routes: item access, comments open, parent on the same item, a subject or a body, subject ≤ 255 | `tap_comment_insert`, mail, audit | `now_v7()`, `created`/`changed` now |
| alias | `UrlAliasService::create` (`services/url_alias.rs`) | `UrlAlias::create` (`models/url_alias.rs`, pool) | `normalize_path`; unique `(alias, language, stage_id)` | menu cache bump, audit | `now_v7()`, `created`/`changed` now |
| redirect | `routes/admin_redirect.rs` | `Redirect::create` (`services/redirect.rs`, pool) | `canonicalize_source`, `validate_redirect_destination`, status code | local redirect cache clear | `now_v7()`, `created` now |
| tile | `TileService::create` (`services/tile.rs`) | `Tile::create` (`models/tile.rs`, pool) | routes: machine name, config, visibility; unique `(machine_name, stage_id)` | audit | `now_v7()`, `created`/`changed` now |
| user | `UserService::create_with_status_and_mail` (`services/user.rs`), `trovato user create` | `User::insert_hashed` (`models/user.rs`, any executor) | `new_account_problems` (`routes/admin_user.rs`): name, mail, password policy, name and mail taken | `tap_user_register`, audit | `now_v7()`, `created` the database default |
| file (upload) | `FileService::upload` (`file/service.rs`) | `FileService::store`, pool, own id | size, MIME allowlist, magic bytes, extension (`validate_file`) | none | `Uuid::now_v7()`, `created`/`changed` now, `Temporary` |
| book_page | `trovato_book` create and place screens (`plugins/trovato_book`), through `execute-raw` | `import/book.rs`, the plugin's same upsert on the import's transaction | the plugin's rules: root is its own book, parent in the same book, no cycle; items of the site | none | none; the table's trigger stores the item's site |

`trovato config import` (`config_storage/yaml.rs::import_config`) is the
pattern this follows: an operator command that checks the whole set first,
writes it in one transaction, then bumps every cache kind from the command
(`main.rs::bump_from_cli`).

## Delivered in three pull requests

1. The format, the command, items and revisions, and this document.
2. Comments, aliases and redirects.
3. Users and tiles.

Each stands alone: a record type a build does not know yet is refused by name,
so an older build fails a newer file loudly rather than skipping its lines.

A fourth pull request added the `file` record (B184): a port's files arrive on
disk ahead of the import run, and this is how they are registered without a
second upload of bytes the port already placed.
