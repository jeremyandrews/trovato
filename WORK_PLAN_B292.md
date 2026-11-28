# B292 working design notes (delete before final commit if not useful to reviewers)

Kept here only as a scratch pad across sessions; see progress.md for status.

## Data model

- `account_field_settings` (singleton row, id=1): `fields JSONB` -> `Vec<FieldDefinition>`.
  Account field values are stored in `users.data.fields` (a sub-object of the
  existing free-form `data` column), written with a `jsonb_set`-style merge so
  `pending_email`/`pending_approval` siblings are untouched.
- `profile_type` table: `type_name PK, label, description, settings JSONB`.
  `settings` holds `{fields: [...], shown_at_registration, required, roles: [...]}`.
- `user_profile` table: one row per (user_id, profile_type), `fields JSONB`.
  `UNIQUE(user_id, profile_type)`, `ON DELETE CASCADE` from users and from
  profile_type.

Both config tables follow the `item_type`/`ContentTypeRegistry` merge-SQL
pattern (merge into `settings` by key, `fields` key owned by field CRUD only).
Cache: new `CacheKind::ProfileFields`, process-wide `RwLock<Arc<...>>`
registries in `content::account_field` and `content::profile_type`, mirroring
`content::text_format`'s simpler (non-moka) pattern since writes are rare
admin actions.

## Reuse (no second field system)

- `trovato_sdk::types::{FieldDefinition, FieldType}` unchanged, reused as-is.
- Rendering: `content::form::FormBuilder`, refactored to expose
  `field_set_elements` (the per-field loop extracted out of `build`), used by
  both item forms (unchanged behavior) and the new account/profile forms via a
  synthetic `ContentTypeDefinition { machine_name: "account" | "profile:<type>", .. }`.
- Parsing/validation: `content::submission::{PostedForm, build_item_fields}`,
  `content::field_values::validate_field_values`, `content::field_value::{form_text,...}`
  — all already generic over `&[FieldDefinition]` + a JSON map, reused verbatim.
- Field view/edit decisions: `ItemService::field_access_decisions` is keyed by
  a plain `item_type: &str` string with no DB-side validation that it names a
  real content type, so it is reused unmodified with `item_type = "account"` or
  `"profile:<type_name>"`. A new kernel-side visibility baseline
  (`content::profile_access::visibility_allows`, from `settings.visibility`:
  public/members/private) is ANDed with the tap decision (deny wins), giving
  plugins the power to further restrict but not widen.

## Avatar / File fields

No generic `file_reference`-style table for account/profile file values (would
require extending the item-centric `file_access`/`servable_files` machinery).
Instead a dedicated, self-contained route serves account/profile file field
values after an explicit visibility check:
`GET /user/{id}/field/{field}/file` (account fields) and
`GET /user/{id}/profile/{type}/field/{field}/file` (profile-type fields),
optionally `?style=<name>` through `ImageStyleService`. Documented as a
deliberate scope limit in the PR report.

## Gather / people directory

`GATHER_DENIED_TABLES` intentionally blocks arbitrary admin-authored Gather
queries against `users` (secrets). Rather than loosening that, a dedicated,
purpose-built `people_directory` module + `/people` route reuses the same
JSONB-path reading helpers Gather's `field_sql.rs` uses, over an explicit,
safe column set (never `pass`/tokens), filtered/sorted only by configured
account/profile fields. Kept separate from the general Gather query builder.

## Routes added

- `/admin/config/people/fields` (+ add/edit/delete) — account fields admin.
- `/admin/config/people/profile-types` (+ add/edit/delete) — profile type admin.
- `/admin/config/people/profile-types/{type}/fields` (+ add/edit/delete).
- `/user/profile/fields` GET/POST — edit own account fields.
- `/user/profile/type/{type}` GET/POST — edit/create own profile-type tab.
- `/user/profile/type/{type}/delete` POST — remove an optional profile.
- `/user/{id}/field/{field}/file`, `/user/{id}/profile/{type}/field/{field}/file`.
- `/people` — directory listing.

## Status

See progress.md.
