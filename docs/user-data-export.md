# The account data export

A signed in member can ask for a copy of their data. This page describes what
that copy holds, so a member, a developer or another system can read it
without the source.

## The archive

The archive is a ZIP file, split into numbered volumes when it is large. The
volumes join back into one ZIP. It holds:

- `export.json`: the account's data, described below.
- `manifest.json`: one entry per uploaded file the account owns, with
  `id`, `original_name`, `mime_type`, `size`, `path` (the file's place in the
  archive, or null), `part` (the volume that holds it, or null), `sha256` and,
  when the stored file could not be read, `"missing": true`.
- `files/<file id>/<name>`: each uploaded file, byte for byte.

A small account without uploads can also be downloaded as `export.json` alone.

## `export.json`

The document is one JSON object. Its shape is fixed by
[`schemas/trovato-data-export-2.json`](schemas/trovato-data-export-2.json).

| Key | Type | Meaning |
|-----|------|---------|
| `@context` | array | `["https://www.w3.org/ns/activitystreams", {"trovato": "https://trovato.rs/ns#"}]`, stated once for every object below |
| `export_format` | string | `trovato-data-export-2` |
| `site` | object | `name` (string) and `exported_at` (Unix seconds) |
| `account` | object | `id`, `username`, `email`, `url` (the profile address), `created`, `last_login` (Unix seconds or null), `status`, `is_admin` (true when the account holds a role with the every permission setting) |
| `consent` | object | `given` (boolean or null), `date` (RFC 3339 or null), `policy_version` (string or null), `data_retention_days` (integer or null). A null is written as null, never left out, so an account that never consented shows it |
| `roles` | array of strings | The account's role names |
| `sessions` | array | Device name, user agent, created and last seen, for each live session. Never the token |
| `plugins` | object | Data contributed by plugins, keyed by plugin name (see below) |
| `plugin_errors` | array | `{"plugin", "error"}` for each plugin that could not contribute |
| `items` | array | Authored items, as ActivityStreams objects |
| `profile_fields` | array | The account's profile, and each translation of it: `id`, `changed` (Unix seconds), `language` and `fields`, the raw field values (not ActivityStreams, a Trovato record) |
| `comments` | array | Authored comments, as ActivityStreams objects |
| `votes` | array | The account's own votes: `kind`, `target_type`, `target_id`, `value`, `reaction`, `created`, `changed` (not ActivityStreams, a Trovato record) |
| `not_included` | array of strings | What the export leaves out, in words. It has "Some fields of your comments." when what the person may see of them could not be decided |

## ActivityStreams mapping

Items and comments are valid [ActivityStreams 2.0](https://www.w3.org/TR/activitystreams-core/)
objects. Anything Trovato specific sits under a `trovato:` key.

| Property | Item | Comment |
|----------|------|---------|
| `type` | `Article`, or `Note` for an item of a content type that has no title field | `Note` |
| `id` | the item's absolute address on the site | the item's address plus `#comment-<id>` |
| `inReplyTo` | not set | the item's id, or the parent comment's id |
| `attributedTo` | the account's profile address | the same |
| `published`, `updated` | RFC 3339 | RFC 3339 |
| `name` | the title | the subject, when there is one |
| `content`, `mediaType` | the body field, filtered to HTML; `text/html` | the body, filtered to HTML; `text/html` |
| `attachment` | `Image` or `Document` entries whose `url` is the file's path in the archive, for each uploaded file the item references that the archive holds | not set |
| `trovato:id`, `trovato:status`, `trovato:type`, `trovato:revision_id`, `trovato:language`, `trovato:fields` | item id, status, content type, current revision id, language, the raw field values | |
| `trovato:id`, `trovato:item_id`, `trovato:parent_id`, `trovato:status`, `trovato:fields` | | comment id, the item, the parent comment, the moderation state, the raw values of the fields the comment type adds that the person may see, when it has any |

For an item, `trovato:fields` holds every value stored with it. For a comment it
holds the fields its type adds that the person may see, as on the comment's page:
a field limited to roles they do not hold is not in it, whoever filled it in, and
neither is a value whose field was deleted from the type. A link to an item the person
may not open is left out with its text, and one they may open is there as stored. A
field that points at an item or a tag has its id, as in the data of the page, whether
the person may open it or not. All of this is decided when the document is written,
after the files are copied.

An attachment path is the one `manifest.json` gives. When a stored file could
not be read, the manifest marks it missing and the item carries no attachment
for it, so every attachment path resolves in the archive. Text that merely
mentions a file's id is not a reference.

## Plugin data

An enabled plugin that implements `tap_user_export` is asked for the account's
data. The answer is stored under the plugin's own name: `plugins` maps a name
to an array of `{"data_type": string, "records": array of objects}`. A plugin
can only fill its own key.

A plugin that fails, runs out of time or answers with something that is not a
list of data sets does not stop the export. It appears in `plugin_errors` with
a short reason.

The in tree plugins that hold per account rows contribute them: the audit log
(`trovato_audit_log`, every entry made by the account; on a hosted site's own host
those of that site, and there none a network administrator made, whom the site is
not told of; the kernel adds those to the export asked for on the main site), content locking
(`trovato_content_locking`), the record reference plugin (`trovato_record_ref`,
its event records) and external login (`trovato_oidc_login`, which provider,
issuer and subject are linked, never the stored token).

### Contributing as a plugin

List `tap_user_export` under `[taps] implements` in the manifest and export a
function that receives `{"user_id": "<uuid>"}` and returns a list of
`UserExportData`. Return only rows that belong to that account, and keep the
answer within the tap output limit of 8 MiB (`PLUGIN_IO_MAX_BYTES`); a larger
answer is reported as an error. A host call that reads rows has its own,
smaller limit, so read large sets a page at a time. Return an error rather
than an empty list when a read fails, so the archive names the plugin under
`plugin_errors`. Leave out a field that needs a permission the archive does
not hold. See `docs/plugin-development.md`.

## Not included

- Content the account only viewed: the site keeps no reading history.
- Session tokens and credential material: they would let whoever holds the
  file act as the member.
- Fields that need a permission the archive does not hold, such as the
  `secret_notes` field of a record reference event.
- Other members' data, even where it sits next to the member's own (a reply to
  the member's comment, for instance).

## Version

`export_format` names the version. A change that only adds keys keeps the
version. Removing a key, renaming one or changing its type raises the number,
the schema file is renamed to match, and this page says what changed. Readers
should ignore keys they do not know.

Version 2 added `@context`, `consent`, `plugins`, `plugin_errors` and
`account.url`, and replaced the plain `items` and `comments` rows with
ActivityStreams objects. The old top level fields of an item now sit under
`trovato:` keys.
