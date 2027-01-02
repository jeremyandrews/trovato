# Trovato Plugin Quick Reference

A condensed reference for Trovato plugin development. The step-by-step guide is
[plugin-development.md](plugin-development.md).

---

## Project Setup

```bash
# Install WASM target
rustup target add wasm32-wasip1

# Build plugin (first add "plugins/my_plugin" to `members` in the root
# Cargo.toml: the workspace lists its members one by one)
cargo build -p my_plugin --target wasm32-wasip1 --release
cp target/wasm32-wasip1/release/my_plugin.wasm plugins/my_plugin/
```

**Cargo.toml:**
```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
trovato-sdk = { path = "../../crates/plugin-sdk" }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

**my_plugin.info.toml:**
```toml
name = "my_plugin"
description = "Plugin description"
version = "1.0.0"
dependencies = []

[taps]
implements = ["tap_item_info", "tap_item_view"]
weight = 0

# Required for any host call: with no [capabilities] table the plugin gets no
# host interface at all. See plugin-capabilities.md.
[capabilities]
host_interfaces = ["logging"]

# Optional (API 0.105): tables of your own holding site configuration,
# carried by `trovato config export` / `config import`.
[config]
tables = ["my_plugin_setting"]
# Optional (API 0.105): columns holding a secret, password, token, key or a
# hash of one. Exported as env:TROVATO_SECRET_<TABLE>_<PK>_<COLUMN>, never as
# the value; import reads that variable.
secret_columns = { my_plugin_setting = ["api_key"] }
```

---

## Tap Functions

```rust
use trovato_sdk::prelude::*;
use trovato_sdk::host; // the prelude does not bring `host` into scope

// Basic tap (no input)
#[plugin_tap]
fn tap_item_info() -> Vec<ContentTypeDefinition> { vec![] }

// Tap with input: the item, and HTML to add to its page
#[plugin_tap]
fn tap_item_view(item: Item) -> String {
    String::new()
}

// Tap that can fail (an Err is logged by the kernel)
#[plugin_tap_result]
fn tap_cron(_input: serde_json::Value) -> Result<(), String> {
    Ok(())
}
```

**Size limit:** a tap or `tap_page` route may send and receive up to **8 MiB**
each way (`trovato_sdk::abi::PLUGIN_IO_MAX_BYTES`). Over that, the kernel
refuses the call with a documented error rather than truncating it.

---

## Available Taps

| Category | Tap | Input | Output |
|----------|-----|-------|--------|
| **Content Types** | `tap_item_info` | - | `Vec<ContentTypeDefinition>` |
| **View** | `tap_item_view` | `Item` | `String` of HTML (a serialized `RenderElement` is drawn too) |
| **View** | `tap_item_view_alter` | declared in the WIT, not called by the kernel yet | |
| **CRUD** | `tap_item_presave` | `{item_type, title, fields, status}` | `{"fields": {...}}`, merged into the write |
| **CRUD** | `tap_item_insert` | the created item | ignored (notification) |
| **CRUD** | `tap_item_update` | the updated item | ignored (notification) |
| **CRUD** | `tap_item_update_index` | the saved item | ignored (notification) |
| **Field kinds** | `tap_field_kinds` | - | `Vec<FieldKind>`: the kinds this plugin declares, read once at load |
| **Field kinds** | `tap_field_validate` | `FieldKindRequest {values: [{field, delta, kind, settings, value}]}`: every value of this plugin's kinds the write changes, once per write | `{"values": [...]}` (normalised, same order) or `{"errors": [{field, delta, part, message}]}` (optional) |
| **Field kinds** | `tap_field_render` | the same request, once per item render | `{"html": [...]}`, one fragment per value, sanitised by the kernel, at most 64 KiB each (optional) |
| **Page builder** | `tap_component` | `LiveBlockRequest {path, language, item_id?, user_id, authenticated, blocks: [{key, component, fields, variant_classes}]}`: every live block of this plugin on the page, one call per page view ([Live blocks](plugin-development.md#live-blocks)) | `LiveBlockAnswer {blocks: {<key>: {body, form?}}}`; `body` is sanitised, `form` is built and checked by the kernel |
| **CRUD** | `tap_item_delete` | the item being deleted | ignored (notification; cannot abort) |
| **Groups** | `tap_group_relationship` | `{event, kind, group_id, group_type, target_type, target_id, state?, roles?}`: an item or user joined, left, or changed state or individual roles in a group ([groups.md](groups.md)) | ignored (notification) |
| **Access** | `tap_item_access` | `ItemAccessInput` | `AccessResult` |
| **Access** | `tap_vocabulary_owner_access` | `VocabularyOwnerAccessRequest` | `VocabularyOwnerAccess` (grant, deny, neutral, not_found) |
| **Forms** | `tap_form_alter` | the form as JSON (`form_id`, `elements`, `libraries`) | the form, altered; plugins chain in weight order |
| **Forms** | `tap_form_validate` | `{form_id, values}` (rendered inputs only, no passwords) | `{}` or `{"errors": ["msg" or {"field", "message"}]}` |
| **Forms** | `tap_form_submit` | `{form_id, values, item_id}` | ignored; fires once after a successful save |
| **Forms** | `tap_form_ajax` | `{trigger, form_id, item_id, values}` (CSRF, form access checked; `item_id` is the edited item or `null`; full host API) | `{"commands": [...]}` or `{}` |
| **System** | `tap_menu` | - | `Vec<MenuDefinition>` |
| **System** | `tap_perm` | - | `Vec<PermissionDefinition>` |
| **System** | `tap_admin_nav` | - | `Vec<AdminNavDefinition>` |
| **System** | `tap_cron` | `CronInput {timestamp}` | `Result<(), String>` |
| **System** | `tap_cache_purge` | `{tags: [string], all: bool}` | `Result<_, String>`, enqueue only, see [cdn.md](deployment/cdn.md) |
| **System** | `tap_timer` | `TimerInput {name, payload, run_at, fired_at, repeat_secs, attempt}` | `{}` or `{"error": "..."}` |
| **Slots** | `tap_slot_mail_transport` | `MailTransportRequest {v, message_id, from_name, from_address, reply_to, to, subject, text, html, attachments[{filename, content_type, data (base64)}], unsubscribe_url}` | `MailTransportResponse`: `accepted`, `temporary` (not accepted) or `permanent`. Called only on a plugin the operator chose (`SLOT_MAIL_TRANSPORT`); the manifest needs `[slots] provides = ["mail.transport"]`. See [design/slots.md](design/slots.md), [deployment/mail-slot.md](deployment/mail-slot.md) |
| **Slots** | `tap_slot_message_send` | `MessageSendRequest {v, message_id, to (E.164), body (at most 1600 characters), sender?}` | `MessageSendResponse`: `accepted {reference?}`, `temporary` (not accepted) or `permanent`. Called only on a plugin the operator chose (`SLOT_MESSAGE_SEND`); the manifest needs `[slots] provides = ["message.send"]` and no `db`, `mail` or `message` interface. See [deployment/message-slot.md](deployment/message-slot.md) |
| **Slots** | `tap_slot_geo_geocode` | `GeocodeRequest {v, address (at most 512 chars), country?, language?}` | `GeocodeResponse`: `found {latitude, longitude, label, accuracy}`, `not_found`, `temporary` (falls over), `permanent`. Called only on a plugin the operator chose (`SLOT_GEO_GEOCODE`); manifest `[slots] provides = ["geo.geocode"]`, optional `[slots.min_interval_ms] "geo.geocode" = 1000`. See [design/slots.md](design/slots.md), [deployment/geocoding.md](deployment/geocoding.md) |
| **Slots** | `tap_slot_file_scan` | `FileScanRequest {v, sha256, size, content_type, filename, bytes? (base64)}` | `FileScanResponse`: `clean`, `infected {signature}`, `error {message}`. Called only on a plugin the operator chose (`SLOT_FILE_SCAN`); manifest `[slots] provides = ["file.scan"]` and `[slots.input] "file.scan" = "bytes"` or `"hash"` (default `hash`: no bytes). Must not declare `db` or `mail`. See [design/slots.md](design/slots.md) |
| **Lifecycle** | `tap_install` | - | `Result<(), String>` |
| **Lifecycle** | `tap_enable` | - | `Result<(), String>`: after the status becomes enabled, per site it runs on; `Err` leaves it disabled |
| **Lifecycle** | `tap_disable` | - | `Result<(), String>`: before the status becomes disabled; `Err` is shown, the disable completes |
| **Lifecycle** | `tap_uninstall` | - | `Result<(), String>`: once, before the kernel drops the plugin's tables; `Err` is shown, the uninstall completes |
| **Categories** | `tap_categories_term_insert`, `_update` | `TermEventData {id, category, label, description, slug, parent_ids, weight, tenant}` | `Result<(), String>`, after the write committed |
| **Categories** | `tap_categories_term_delete` | the tag's id (a JSON string) | `Result<(), String>`, after the delete committed |

---

## Field Types

```rust
FieldType::Text { max_length: Some(255) }  // Single-line text
FieldType::TextLong                         // Multi-line with format
FieldType::Integer                          // Whole numbers
FieldType::Float                            // Decimal numbers
FieldType::Boolean                          // True/false
FieldType::Date                             // Date
FieldType::Email                            // Email address
FieldType::Media                            // media item ids; media_types, image_style in settings
FieldType::File                             // File upload (deprecated: use Media)
FieldType::RecordReference("speaker".into())       // Reference to an item type
FieldType::CategoryReference("topics".into())      // Tags of one category
FieldType::Link                             // {"uri" or "target_item", "title"?, "new_tab"?}
FieldType::List                              // chosen key; allowed_values in settings
FieldType::Telephone                         // {"value", "e164"?}
FieldType::DateTime                          // {"value", "zone", "utc"} (utc computed by the kernel)
FieldType::Plugin { kind: "myplugin:point".into() }  // a kind a plugin declares (tap_field_kinds)
```

---

## Field Definition

```rust
FieldDefinition::new("field_name", FieldType::TextLong)
    .label("Display Label")
    .required()              // Mark as required
    .cardinality(1)          // 1 = single, -1 = unlimited
    .visible_when("field_online", "1")  // shown only while field_online is checked
```

---

## Content Type Definition

```rust
ContentTypeDefinition {
    machine_name: "article".to_string(),
    label: "Article".to_string(),
    description: "Description".to_string(),
    title_label: None, // or Some("Headline".to_string())
    fields: vec![
        FieldDefinition::new("body", FieldType::TextLong)
            .label("Body")
            .required(),
    ],
}
```

---

## Field kinds

A plugin declares kinds of field as data; the kernel builds the form, stores,
checks and shows them. Full text: "Field kinds a plugin declares" in
[plugin-development.md](plugin-development.md#field-kinds-a-plugin-declares).

```rust
#[plugin_tap]
pub fn tap_field_kinds() -> Vec<FieldKind> {
    vec![FieldKind::new("myplugin:point", "Geographic point")   // "<plugin>:<name>"
        .part(FieldKindPart::new("lat", "Latitude", PartInput::number()).required())
        .part(FieldKindPart::new("label", "Place name", PartInput::text()))]
}
```

- Parts: 1 to 16, names `[a-z][a-z0-9_]{0,31}`. Inputs: `text`, `textarea`
  (`max_length`, default 4096), `number` (`min`, `max`, `step`), `date`,
  `checkbox`, `email`, `tel`, `select` (1 to 256 options).
- Stored: one JSON object, part name to value (strings, but `number` is a JSON
  number and `checkbox` a boolean; empty optional parts omitted); an array of them
  for a multi value field. At most 16 KiB.
- Optional `tap_field_validate` (normalise or refuse, once per plugin per write)
  and `tap_field_render` (own markup, sanitised, once per plugin per render).
  A failure refuses the write, or falls back to the default display.
- Plugin disabled: items still render (stored parts as escaped text), an
  untouched save passes, a changed value is refused naming the kind and plugin.
- Search: contribute text through `tap_item_update_index`. Gather: `fields.<name>.<part>`
  works on a single value field.
- Example: `plugins/trovato_field_kind_ref`.


---

## Render Elements

```rust
use trovato_sdk::render;

// Container
render::container()
    .class("my-class")
    .attr("data-id", "123")
    .child("name", element)
    .build()

// Markup
render::markup("h1", "Title")
    .class("title")
    .weight(-10)
    .build()

// Filtered HTML (sanitized)
render::filtered_markup(&content, "filtered_html")
    .build()

// Link
render::link("/path", "Link Text")
    .class("button")
    .build()
```

---

## Item Access

```rust
// Get field values from item
let text: Option<String> = item.get_text("field_name");
let text_value: Option<TextValue> = item.get_text_value("field_name");
let typed: Option<MyType> = item.get_field("field_name");

// Item properties (serde: item_type serializes as "type")
item.id                   // Uuid
item.item_type            // String — #[serde(rename = "type")]
item.title                // String
item.fields               // HashMap<String, Value> — #[serde(default)]
item.status               // i32 (0=unpublished, 1=published)
item.author_id            // Uuid
item.current_revision_id  // Option<Uuid>
item.stage_id             // Uuid (defaults to live stage)
item.created              // i64 (unix timestamp)
item.changed              // i64 (unix timestamp)
```

---

## Item Taps and Kinds

The item taps are about content. To hear of another kind too, name it above
the first table of the manifest:

```toml
item_tap_kinds = ["media"]   # any of: comment, tag, form, profile, media
```

Every item payload the plugin gets then has `"kind": "media"` or
`"kind": "content"`. An unknown name refuses the plugin when it loads.
`tap_item_access` is asked about content only, whatever the key says.

---

## Access Results

```rust
AccessResult::Grant             // Allow a published item (Neutral on a draft)
AccessResult::GrantUnpublished  // Allow whatever the status, drafts included
AccessResult::Deny              // Deny (wins over both grants)
AccessResult::Neutral           // No opinion
```

The input carries `status` (`1` published; `input.is_published()`) and
`fields`, only the fields the plugin declared for the item's type:

```toml
[access]
fields = { trip = ["field_audience"] }
```

A failed call to a plugin that declared fields for the item's type counts as
its `Deny`.

The plugins are not asked for the site administrator or background work,
for an item a group type governs, or about a published item on a stage that
is not Internal for a viewer holding `access content`, which is allowed
before plugins are asked, so a `Deny` does not hide it from them.

**Rule:** `Deny > grant > Neutral`. When every plugin is Neutral, the kernel
falls back to role permissions: `{op} any content`, `{op} any {type}`,
`{op} {type} content`, the `own` variants for the author, and
`view own unpublished content`.

---

## Host Functions

### Logging
```rust
host::log("info", "plugin", "message");   // trace, debug, info, warn, error
host::log("error", "plugin", "error");
```
The line carries the plugin's real name, whatever the second argument says. A
message is one line, cut at 8 KB.

### Variables (Persistent)
```rust
let val = host::variables_get("key", "default")?;   // Result<String, i32>
host::variables_set("key", "value")?;
```

### Request Context
Needs `request-context` in `host_interfaces`.
```rust
let page = host::request_language();   // RequestLanguage
// page.language "it", page.prefix "/it", page.default "en", page.languages
```
The WIT also declares `get` and `set`, but the SDK has no binding for them yet,
so a plugin cannot call them through `trovato_sdk::host`.

### User
```rust
let user_id = host::current_user_id();                          // String
let has_perm = host::current_user_has_permission("permission name");
// Other users' public facts, by id (≤ 100 a call). Needs `user-api` and
// `user_directory = true` under [capabilities]; never an address.
let users = host::load_users(&[id_a, id_b])?;   // Vec<UserSummary>
// By exact name (case-insensitive, like login) or by a name prefix (≤ 10
// results, sorted). Same capability, same never-an-address rule.
let user = host::find_user_by_name("jsmith")?;           // Option<UserSummary>
let matches = host::find_users_by_name_prefix("js")?;    // Vec<UserSummary>
```

### Shared queues
Needs `queue` in `host_interfaces`. The owner lists who may push in its
`tap_queue_info`; anyone else gets `Err(-42)`. The worker receives
`{sender, queue, payload}` for such a job and the bare payload for its own.
```rust
// owner: [{ "name": "notify", "concurrency": 2, "shared_with": ["ritrovo_cfp"] }]
host::queue_push_to("owner_plugin", "notify", &payload)?;   // Err(-42) when refused
```

### Mail
Needs `mail` in `host_interfaces`. Mailing a member also needs `mail_users = true`
under [capabilities]; the kernel resolves the address and adds an unsubscribe link.
Mailing an address the plugin supplies needs `mail_addresses = true` too and the
operator naming the plugin in `PLUGIN_MAIL_ADDRESS_ALLOW`.
Many recipients: `queue_push` one job per recipient, send from `tap_queue_worker`.
```rust
host::mail_send_to_site_contacts("Subject", "Body", &[])?;  // site contact only
host::mail_send_to_user(&user_id, "Subject", "Body")?;      // one member, by id
host::mail_send_to_address(&guest, "Subject", "Body")?;    // one address, two grants
```

### Text messages
Needs `message` in `host_interfaces`. Queued, not delivered; refused past the site's caps (see [plugin-development.md](plugin-development.md#providing-a-backend-provider-slots)).
```rust
let id = host::message_send("+14155550100", "Text")?;  // E.164 recipient; returns the message id
```

### Items
Needs `item-api` in `host_interfaces`; acts as the requesting user (from cron or
a queue worker, needs `item_background = true`). Writes fire the item write taps
on the other plugins, as a person's edit does.
```rust
let item = host::get_item(&id)?;                                   // None: missing or not viewable
let saved = host::save_item(&json!({ "id": id, "title": "New" }))?;  // no id + "type": create
let moved = host::save_item(&json!({ "id": id, "stage": "curated" }))?; // by the workflow; create: default stage
host::save_item(&json!({ "id": id, "status": 1, "expected_revision_id": rev }))?; // Err(-69): saved by somebody since
host::delete_item(&id)?;                                          // Err(-62): no such item
let list = host::query_items(&json!({ "type": "page", "limit": 20 }))?; // full items, request's stage
let tr = host::list_translations(&[&id])?;                        // ≤ 100 ids, viewable only
host::save_translation(&json!({"item_id": id, "language": "it", "title": "Ciao"}))?; // an edit
```

### Queries
Needs `query` in `host_interfaces`. A Gather definition, run for the requesting
user on the request's stage and language; item rows carry `url`.
```rust
let page = host::query(&json!({
    "base_table": "item",
    "filters": [{"field": "type", "operator": "in", "value": ["blog", "news"]}],
    "sorts": [{"field": "created", "direction": "desc"}]
}), &json!({"per_page": 10}))?;                    // page.items, page.has_next
// by address: {"field": "url", "operator": "equals", "value": "/about"}
// or: "filter_groups": [{"conjunction": "or", "filters": [...]}]   (3 deep)
// own table only: "group_by", "aggregates": [{"function": "count", "label": "n"}], "having"
// Err(-16): table not declared  Err(-80): refused  Err(-81): over a bound
```

### Text formats
Needs `text-format` in `host_interfaces`. **Rendering HTML a user wrote? Filter
it through this first**: the kernel does not filter a plugin's output.
```rust
let safe = host::filter_text(&body, "filtered_html")?;  // Err(-70): user may not use it
                                                         // Err(-71): no such format
```

### Owned vocabularies
Needs `vocabulary` in `host_interfaces` and a `[[vocabulary_owners]]` entry in
the manifest (`owner_type`, `label`, `path = "/group/{owner}/categories"`,
optional `permission`). See "Owned vocabularies" in the plugin guide.
```rust
let v = host::create_owned_vocabulary(
    &OwnedVocabularyRequest::new("group", &group_id, "group_7_topics", "Topics"))?;
let all = host::list_owned_vocabularies("group", &group_id)?;
// Err(-90): owner type not declared  Err(-91): bad id or label  Err(-92): id taken
```

### Geocoding
Needs `geo` in `host_interfaces`. A failure is an answer, never an error; the address goes to the operator's vendor. See plugin-development.md "Geocoding".
```rust
match host::geocode(&GeocodeRequest::new("10 Downing St, London"))? {
    GeocodeResponse::Found { latitude, longitude, label, accuracy } => { /* fill the point */ }
    _ => { /* NotFound, Temporary, Permanent, Unavailable: leave it empty */ }
}
```

### Timers
Needs `timer` in `host_interfaces` and `tap_timer` in `taps`. See plugin-timers.md.
```rust
host::timer_set(&TimerRequest { name: "close:7".into(), run_at: at, repeat_secs: None, payload: json!({}) })?;
let t = host::timer_get("close:7")?;      // Option<TimerInfo>
let gone = host::timer_cancel("close:7")?; // bool
// Err(-95): bad name or time  Err(-96): payload too large  Err(-97): repeat too short  Err(-98): too many
```

### Groups
Needs `group-api` in `host_interfaces`. Every call is decided as the acting user. See groups.md.
```rust
let member = host::group_is_member(&group_id)?;          // bool
let roles = host::group_member_roles(&group_id)?;        // JSON array of individual roles
let may = host::group_has_permission(&group_id, "administer members")?;
let mine = host::group_my_groups(0, 25)?;                // {"total", "groups": [...]}
let page = host::group_members(&group_id, 0, 25)?;       // {"total", "members": [...]}
host::group_add_relationship(&group_id, r#"{"kind":"member","target_id":"<me>"}"#)?; // join, request or accept
host::group_remove_relationship(&group_id, r#"{"kind":"member","target_id":"<me>"}"#)?; // leave
// Err(-110): invalid  Err(-111): not found  Err(-112): denied  Err(-113): policy or state  Err(-114): full
```

### Cache
The WIT declares `cache-api`, but the SDK has no binding for it yet, so a
plugin cannot call the cache through `trovato_sdk::host`.

### Database
Your own tables only (migration-created or `db_tables`); a kernel table is refused
(-16), in raw SQL too, and in `db_tables` keeps the plugin from loading. Content goes through
`host::query`, `save_item` and `save_translation`.
```rust
use trovato_sdk::host::db;
let rows = db::select(&json!({"table": "my_votes", "where": {"voter": v}, "limit": 10}))?;
let row = db::insert("my_votes", &json!({"voter": v, "score": 1}))?;
let n = db::update("my_votes", &json!({"score": 0}),
    &json!([{"field": "score", "op": ">", "value": 5}]))?;       // map or array where
let n = db::delete("my_votes", &json!([{"field": "voter", "op": "in", "value": ["a", "b"]}]))?;
let row = db::upsert("my_votes", &json!({"k": k, "score": 3}), &json!({"target": ["k"]}))?;
let n = db::insert_many("my_votes", &rows)?;                      // ≤ 500, all or none; Err(-82)
let out = db::batch(&ops)?;                                       // ≤ 50 ops, one transaction; "guard": true, Err(-87) / Err(-88)
```
A statement returns at most 10,000 rows and 16 MB, a write's returned rows
included, or the call is `Err(-89)` and nothing is written; it waits at most 2
seconds for a lock (`Err(-12)`). Read a page at a time.

A table whose rows each belong to one site goes in `site_tables` (and
`db_tables`): on a site's host the structured calls read and store that site
only, and raw SQL naming it is refused (-16), except over the four tables
stamped with their item's site ([plugin-capabilities.md](plugin-capabilities.md#site_tables)).
`raw_sql = true` opens `host::query_raw`/`execute_raw` with no viewer, stage or
language; the admin listing and the boot log name every holder. Before asking
for it, read [plugin-capabilities.md](plugin-capabilities.md#raw_sql). A raw statement calls only
[listed functions](plugin-capabilities.md#functions-raw-sql-may-call); any other is refused (-11).

Writes to items, comments and URL aliases, raw SQL included, are queued for the
static search index by the database. After changing anything else that decides
what an item's search page holds (data your `tap_field_access` reads), queue
the items yourself, or search never sees the change
([the rule](plugin-development.md#the-static-search-index-queue-what-you-change)):
```rust
host::search_index_enqueue(&[id.as_str()])?;                      // ≤ 10,000 ids; Err(-14), Err(-82)
```

### Inter-Plugin
```rust
if host::plugin_exists("other_plugin") {
    // payload and answer are JSON strings; Err(String) on failure
    let result = host::invoke("other_plugin", "func", &json!({}).to_string())?;
}
```

---

## `db` where operators

| Op | Example |
|----|---------|
| `=`, `!=`, `>`, `<`, `>=`, `<=` | `{"field": "x", "op": "=", "value": 1}` |
| `in`, `not_in` | `{"field": "x", "op": "in", "value": [1, 2, 3]}` (not empty) |
| `is_null`, `is_not_null` | `{"field": "x", "op": "is_null"}` |

---

## Menu Definition

```rust
MenuDefinition::new("/path", "Title")
    .callback("function_name")
    .permission("access content")
    .parent("/admin")
```

A path with a parameter (`:slug`, `*path` or `{slug}`) is a route only and never shows in navigation; only `{uid}`, filled with the signed in viewer's id, becomes a link.

---

## Permission Definition

```rust
PermissionDefinition::new(
    "permission name",
    "Human description"
)
```

---

## Common Patterns

### Check Item Type
```rust
fn tap_item_view(item: Item) -> String {
    if item.item_type != "my_type" {
        return String::new();  // Nothing for other types
    }
    // Handle my_type...
}
```

### Check Permissions
```rust
if !host::current_user_has_permission("edit content") {
    return Err("Permission denied".into());
}
```

---

## Don't

- Panic (return errors instead)
- Use global mutable state
- Access filesystem
- Make HTTP calls directly
- Concatenate SQL strings
- Expose secrets in errors
- Return HTML a user wrote without `host::filter_text`
- Change what `tap_field_access` lets an anonymous visitor see and forget
  `host::search_index_enqueue`

## Do

- Use `trovato_sdk::prelude::*` and `trovato_sdk::host`
- Return descriptive errors
- Use structured queries
- Check permissions
- Handle missing data with `Option`
