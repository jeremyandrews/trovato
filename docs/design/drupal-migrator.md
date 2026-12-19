# The Drupal migrator

> **Target model.** This part reports fields on comments, tags and users as
> unmapped because those records have no fields today. The
> [everything-is-an-item](everything-is-an-item.md) design moves them into the
> item model with fields; once its parts land, those fields become mappable.

Status: part (a) of six. This part reads a site's structure; the rest is
listed under "What comes later".

`trovato drupal extract` reads the database of a Drupal 10 or 11 site, read
only, and writes the two file formats Trovato already loads. It never writes
content itself: `trovato config import` and `trovato import`
([import.md](import.md)) do the writing. This part writes the first of them,
the config files, from the site's content types, fields, vocabularies, roles
and text formats.

```
trovato drupal extract --source <postgres url> --out <dir> [--site-key <key>]
trovato config import <dir>/config
```

The shapes below were read from Drupal 10.3.14 (`2c5ca7aca6286a0cb14d26c046490f6db19c591a`),
paths relative to `core/`. Drupal 11 keeps them.

## Where Drupal keeps config

Each line below is the thing, what Drupal stores, and the file and lines cited.

- The table: `config(collection, name, data)`, primary key `(collection, name)`, `data` a blob. Cite: `lib/Drupal/Core/Config/DatabaseStorage.php:198-226`
- The encoding: `serialize($data)`, PHP's own format. Cite: `lib/Drupal/Core/Config/DatabaseStorage.php:264-266`
- Content type: `node.type.<type>`: `name`, `type`, `description`, `help`, `new_revision`, `preview_mode`, `display_submitted`. Cite: `modules/node/config/schema/node.schema.yml:13-57`
- Field storage: `field.storage.<entity>.<field>`: `field_name`, `entity_type`, `type`, `settings`, `cardinality`. Cite: `modules/field/config/schema/field.schema.yml:17-66`
- Field instance: `field.field.<entity>.<bundle>.<field>`: `bundle`, `label`, `description`, `required`, `settings`, `field_type`. Cite: `modules/field/config/schema/field.schema.yml:67`, `config/schema/core.data_types.schema.yml:535-575`
- Vocabulary: `taxonomy.vocabulary.<vid>`: `name`, `vid`, `description`, `weight`. Cite: `modules/taxonomy/config/schema/taxonomy.schema.yml:22-47`
- Role: `user.role.<id>`: `id`, `label`, `weight`, `is_admin`, `permissions` (a list of names). Cite: `modules/user/config/schema/user.schema.yml:106-128`
- Text format: `filter.format.<id>`: `name`, `format`, `weight`, `filters` (by filter id, each with `status`, `weight`, `settings`). Cite: `modules/filter/config/schema/filter.schema.yml:22-51`
- Comment type: `comment.type.<id>`. Cite: `modules/comment/config/schema/comment.schema.yml:27`
- Media type: `media.type.<id>`. Cite: `modules/media/config/schema/media.schema.yml:19`
- Paragraph type: `paragraphs.paragraphs_type.<id>`, from the paragraphs module (project `paragraphs`, branch `8.x-1.x`, commit `67e43f8`); the extractor reads only the names. Cite: `config/schema/paragraphs_type.schema.yml:1-24`

Per field type settings: `string` `max_length`
(`config/schema/core.data_types.schema.yml:655-660`), `decimal` `precision` and
`scale` (`:866-873`), a reference's `target_type` (`:752-757`) and its
instance's `handler_settings.target_bundles` (`:760-775`), a text field's
`allowed_formats` (`modules/text/config/schema/text.schema.yml:25-32`), a list's
`allowed_values` (`modules/options/config/schema/options.schema.yml:67-80`).

## Reading the blobs

`php.rs` reads the subset of `serialize()` that config uses: arrays, strings
(with a byte length, so multibyte text is read by bytes), integers, floats,
booleans and null. An object, or any other tag, is refused with an error that
names the config key; nothing is guessed. Nesting past 64 levels is refused.

## Ids

Config files for item types, categories and text formats are named by the
machine name Drupal already has. Roles need a UUID, and so will every
entity of the later parts: `uuid_v5(namespace, "<entity type>:<drupal id>")`,
where `namespace` is `uuid_v5(URL namespace, "trovato:site-migrator:<site key>")`.
The site key defaults to the source database name (`--site-key` overrides it),
so a rerun gives the same ids and a second import changes nothing. The built in
`anonymous` and `authenticated` roles keep Trovato's own two fixed role ids.

## What is read, what is written

| Source | Trovato file |
| --- | --- |
| `node.type.*` with its `field.field.node.*` instances | `item_type.<type>.yml`, fields sorted by name in `settings.fields` |
| `taxonomy.vocabulary.*` | `category.<vid>.yml` (hierarchy 2, since the source derives it from the terms) |
| `user.role.*` | `role.<uuid>.yml`, with the source role id as `machine_name`, the label as `label`, and the permissions Trovato defines |
| `filter.format.*` | `text_format.<id>.yml` |

Permissions: a name in the kernel's permission list is kept. `use text format
<x>` becomes `use <x>` when the format exists in the output or is built in
(`use text format plain_text` is dropped, since everyone may use plain text).
An `is_admin` role carries across as a role with the same property (`is_admin` in the role file), and a note says so. Every
other permission is reported once, with the roles that held it.

Text formats: an enabled `filter_html` becomes "limit to allowed tags", its
`allowed_html` parsed into tags and per tag attributes; else an enabled
`filter_html_escape` becomes "escape"; else the format is trusted HTML. An
enabled `filter_autop` sets `convert_newlines` and `filter_url` sets
`convert_urls`. Any other enabled filter is reported. A format whose name is
one of Trovato's built in ones keeps that format's filter kind, so one that
differs is reported and skipped, not written.

## The field type table

| Source field type | Trovato `FieldType` |
| --- | --- |
| `string` | `Text { max_length }` (255 when unset) |
| `string_long`, `text`, `text_long`, `text_with_summary` | `TextLong`, `settings.allowed_formats` keeps the format names; the summary of `text_with_summary` is noted as not kept |
| `integer` | `Integer` |
| `float` | `Float` |
| `decimal` | `Float`, noted as "stored as float" |
| `boolean` | `Boolean` |
| `email` | `Email` |
| `datetime`, `timestamp` | `Date`, `settings.datetime_type` kept |
| `entity_reference` to `taxonomy_term`, one vocabulary | `CategoryReference(<vocabulary>)` |
| `entity_reference` to `node`, one content type | `RecordReference(<item type>)`, the way every other record reference is named |
| `entity_reference` to `user` | `RecordReference("user")`, noted: users are not an item type, the value resolves once users are imported |
| `image`, `file` | `File` |
| `entity_reference_revisions` to `paragraph` with named types | `Compound { allowed_types }` |
| `link` | `Link` |
| `list_string`, `list_integer`, `list_float` | `List`, `settings.allowed_values` as `{key, label}`; numbers become text keys, noted |
| `telephone` | `Telephone` |

Cardinality and `required` come from the storage and the instance; `-1`
stays `-1`. Everything else is reported, never dropped silently:

- `field_type_unmapped`: `daterange`, comment fields, any other type.
- `reference_unmapped`: a reference to terms of several vocabularies or to
  several content types (a Trovato reference names exactly one), to media, or
  to any other entity type.
- `field_other_entity`: a field on users, terms, comments, paragraphs or media.
- `field_orphan`, `field_storage_missing`: a field instance without its
  content type or its storage.
- `config_unmapped`: comment types, media types and paragraph types.
- `permission_unmapped`, `filter_unmapped`, `text_format_unmapped`,
  `text_format_markup_unmapped`.

`report.json` and `report.md` carry each group with its count and the exact
things in it. They hold no times, and all lists are sorted, so a rerun writes
the same bytes.

## Read only

Every connection sets `default_transaction_read_only = on` and the extractor
refuses to go on if the server did not take it. The code issues one `SELECT` for all config prefixes, so every object comes from one snapshot, plus a `SHOW` and a `SELECT current_database()` at connect time.
`DATABASE_URL` is never read.

## Where the code lives

`crates/kernel/src/drupal/`, a module and not a crate: it is one command over
types the kernel owns (`ItemType`, `Category`, `TextFormat`, the permission
list), and a crate of its own would depend on the whole kernel for them. The
`Source` trait is the seam for the MySQL reader of part (f).

## What comes later

(b) content, (c) files, media, menus and revisions, (d) password hashes,
(e) incremental reruns and the verification report, (f) a MySQL source, a
site mapping file and the user guide.
