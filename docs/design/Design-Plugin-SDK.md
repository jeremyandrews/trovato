# Trovato Design: Plugin SDK Specification

The `trovato-sdk` crate is what a plugin builds against. It supplies the types the kernel exchanges with plugins, a macro that turns an ordinary Rust function into a tap export, typed wrappers over the host functions, and a builder for render trees. It is shaped so that a plugin author never touches WebAssembly memory, pointers or the wire encoding: they write functions that take and return Rust values. [Plugin and Tap System](Design-Plugin-System.md) describes the kernel side of the same boundary. [plugin-development.md](../plugin-development.md) is the how-to guide, and [plugin-quick-reference.md](../plugin-quick-reference.md) lists signatures on one page.

## What the SDK is made of

| Part | Where | Role |
|------|-------|------|
| Types | `crates/plugin-sdk/src/types.rs` | Item, field and content type definitions, access results, menu and permission definitions, and the input and output shapes of the taps and host calls. |
| Render builders | `crates/plugin-sdk/src/render.rs` | `RenderElement` and a builder that produces the JSON render tree. |
| Host wrappers | `crates/plugin-sdk/src/host.rs` | One safe function per host call, with the `extern "C"` imports behind it. |
| Error codes | `crates/plugin-sdk/src/host_errors.rs` | The numeric codes host calls return. [plugin-error-codes.md](../plugin-error-codes.md) gives their meanings. |
| Memory protocol | `crates/plugin-sdk/src/abi.rs` | The allocator export and the output encoding shared with the kernel dispatcher. |
| Macros | `crates/plugin-sdk-macros/src/lib.rs` | `#[plugin_tap]` and `#[plugin_tap_result]`, in the `trovato-sdk-macros` crate that the SDK re-exports. |

`use trovato_sdk::prelude::*;` brings in the `render` module, every type in `types`, both macros and `Uuid`.

## A plugin crate

A plugin is a Rust crate with `crate-type = ["cdylib"]` that depends on `trovato-sdk`, `serde` and `serde_json`. It builds for `wasm32-wasip1` and ships as `plugins/<name>/<name>.wasm` next to `<name>.info.toml`. The manifest keys and what each one does are in [Plugin and Tap System](Design-Plugin-System.md#the-manifest).

The in tree plugins under `plugins/` are the reference implementations. `plugins/trovato_blog` is the smallest complete one: a content type, permissions, access rules and menu routes.

## Writing a tap

### The macro

A tap is a public function whose name is the tap's name, marked with `#[plugin_tap]`.

```rust
use trovato_sdk::prelude::*;

#[plugin_tap]
pub fn tap_item_access(input: ItemAccessInput) -> AccessResult {
    if input.operation == "update" && input.user_id == input.author_id {
        return AccessResult::Grant;
    }
    AccessResult::Neutral
}
```

The macro keeps the function as an inner function named `__inner_<name>` and generates an exported `extern "C"` wrapper with the original name. The wrapper:

1. Checks that the pointer and length the host passed are not negative, and that the bytes are valid UTF-8.
2. Deserializes the JSON into the function's one parameter. A function with no parameter ignores the input.
3. Calls the function.
4. Serializes the return value to JSON.
5. Leaks the output buffer inside the plugin's own memory and returns the pointer and length packed into one 64 bit value. Output over 8 MiB is replaced by an error object.

Failures before the call, such as bad UTF-8 or a JSON shape the parameter type rejects, come back as a JSON object `{"error": "..."}`.

Because the exported name is the function name, the function must be called exactly `tap_item_info`, `tap_menu` and so on. The kernel looks up that snake case name.

`#[plugin_tap_result]` is the same for a function that returns `Result<T, E>`. The `Ok` value is serialized as usual. An `Err` is returned with a negative length, which marks failure. The queue worker uses this, and `QueueError::retry` and `QueueError::permanent` build the failure strings that choose between retrying with backoff and sending a job straight to the dead letter list. [plugin-queue.md](../plugin-queue.md) describes the queue.

A plugin built against the SDK also exports an allocator, `__trovato_alloc`, defined in `abi.rs`. The host asks it for scratch space for each input instead of writing at a fixed offset.

### One data mode

Every tap receives its whole input as JSON and returns JSON. There are no item handles. The SDK's `Item` is a plain struct that the kernel's own item type serializes into, so the wire shape and the Rust type match field for field.

The reason is cost. A tap call crosses the boundary once with one copy of the data. A handle design makes one host call per field read, and the Phase 0 benchmarks recorded in the header of `crates/wit/kernel.wit` found the single copy faster, by 1.2 to 1.6 times. Every implementing plugin receives the whole input, so the copy grows with the input size and the number of implementers. Plugins that restructure an item get all of it in hand.

### The taps and their types

The full tap list is in `crates/wit/kernel.wit`, and the table of inputs and outputs is in [plugin-development.md](../plugin-development.md#available-taps). The shapes plugin authors meet most often are these.

| Tap | Input | Output |
|-----|-------|--------|
| `tap_item_info` | none | `Vec<ContentTypeDefinition>` |
| `tap_item_view` | `Item` | HTML as a `String`, or a render tree |
| `tap_item_access` | `ItemAccessInput` | `AccessResult` |
| `tap_item_presave` | the pending `{item_type, title, fields, status}` | `{"fields": {...}}` |
| `tap_menu` | none | `Vec<MenuDefinition>` |
| `tap_perm` | none | `Vec<PermissionDefinition>` |
| `tap_cron` | `CronInput` | success or failure |
| `tap_queue_worker` | the job payload | success or failure |

## Core types

### Item

`Item` carries `id`, `item_type` (serialized as `type`), `title`, `fields`, `status`, `author_id`, `current_revision_id`, `stage_id`, `created`, `changed`, `language` and `comment_mode`. `fields` is a map from field name to a JSON value. The type's comment says its fields must match `crates/kernel/src/models/item.rs`, and extra kernel fields are ignored on deserialization.

Helpers read and write fields without leaving Rust types: `get_field::<T>`, `set_field`, `get_text` and `get_text_value`. A text field's value is a `TextValue` with `value` and `format`. A reference field holds a `RecordRef`.

### Content type definitions

`ContentTypeDefinition` has a machine name, a label, a description, an optional title label and a list of `FieldDefinition`. A `FieldDefinition` has a name, a `FieldType`, a label, `required`, `cardinality` (1 for one value, `-1` for unlimited), a free `settings` value and a `personal_data` flag that marks it for privacy exports. A builder style `new`, `label`, `required` and `cardinality` keeps definitions short.

`FieldType` is `#[non_exhaustive]`, so a match needs a `_` arm and a new kind never breaks a plugin. It has these kinds: `Text`, `TextLong`, `Integer`, `Float`, `Boolean`, `RecordReference`, `File`, `Date`, `Email`, `Compound`, `Blocks`, `PageBuilder`, `CategoryReference`, `Link`, `List`, `Telephone`, `DateTime`, `Media` and `Plugin { kind }`, a kind a plugin declares (`tap_field_kinds`). `File` is deprecated for new fields in favour of `Media`; its values work for all of 1.x.

### Access results

`AccessResult` is `Grant`, `Deny` or `Neutral`. For items the kernel combines the answers in one place, `decide_item_access`. The site administrator and the background principal bypass the plugins. A group that governs the item decides it next, so a private group's published item is not public. After that, a published item on a stage that is not internal is viewable with `access content` without asking the plugins. Past that, any plugin `Deny` denies, otherwise any `Grant` allows, and if every plugin is neutral the decision falls to the role permissions. `FieldAccessResult` does the same for single fields, with `Deny` winning.

### Menus, permissions and other tap shapes

`MenuDefinition` has a path, title, callback, permission, optional parent and a `local_task` flag. `PermissionDefinition::new` builds one permission, and `crud_for_type` builds the standard view, create, edit and delete set for a content type. The remaining shapes cover forms, cron, queues, timers, mail, HTTP, AI requests, the assistant taps, owned vocabularies and account recovery. They are all in `types.rs`.

## Render trees

A view tap may return HTML as a string or a render tree, which is a JSON object. The kernel treats an output that starts with `{` and parses as a `RenderElement` as a tree and draws it through the theme. Anything else is used as it is.

A `RenderElement` has `#type`, `#weight`, `#tag`, `#value`, `#format`, `#attributes` and named children. Children render in `#weight` order, lowest first.

```json
{
    "#type": "container",
    "#attributes": { "class": ["item", "item--blog"] },
    "title": { "#type": "markup", "#tag": "h2", "#weight": -10, "#value": "My Blog Post" },
    "body": { "#type": "markup", "#value": "<p>Hello</p>", "#format": "filtered_html" }
}
```

Three element types have templates under `templates/elements/`: `container`, `markup` and `link`. A theme can override them. Other types fall back to a semantic tag chosen by the renderer. A `#value` passes through the text format named in `#format`, or through plain text, which escapes it, when there is none. The kernel also clamps tags, attribute names and URL schemes to a safe set, so a tree cannot inject script.

The builder in `render.rs` produces the same JSON.

```rust
let element = render::container()
    .class("item--blog")
    .child("title", render::markup("h2", &title).weight(-10).build())
    .child("body", render::filtered_markup(&body.value, &body.format).build())
    .build();
```

`render::container`, `markup`, `filtered_markup` and `link` start a builder. The builder has `attr`, `class`, `weight`, `child`, the ARIA helpers and `build`. `RenderElement::set_child` adds a child to a built tree. `escape_html` escapes text for plugins that build HTML strings by hand.

## Host functions

The SDK's `host` module has one wrapper per host call. Each wrapper serializes its arguments, calls the `extern "C"` import with pointers and lengths, reads the result from a buffer and deserializes it. Result buffers hold 256 KiB, or 1 MiB for `invoke` and `query`. A result that fills the buffer is reported as an error and never silently truncated.

A plugin can call a host function only if its manifest lists the interface in `host_interfaces`. The interfaces, with the wrappers the SDK provides:

| Interface | SDK wrappers |
|-----------|--------------|
| `item-api` | `get_item`, `save_item`, `delete_item`, `query_items`, `list_translations`, `save_translation`, `delete_translation` |
| `db` | `db::select`, `db::insert`, `db::update`, `db::delete`, `db::upsert`, `db::insert_many`, and the top level `query_raw`, `execute_raw` and `search_index_enqueue` |
| `query` | `query`, which runs a gather definition for the viewer |
| `user-api` | `current_user_id`, `current_user_has_permission`, `load_users`, `find_user_by_name`, `find_users_by_name_prefix` |
| `variables` | `variables_get`, `variables_set` |
| `logging` | `log` |
| `http` | `http_request`, `http_open`, `http_read`, `http_close` |
| `queue` | `queue_push`, `queue_enqueue` |
| `timer` | `timer_set`, `timer_cancel`, `timer_get` |
| `mail` | `mail_send_to_site_contacts`, `mail_send_to_user` |
| `crypto-api` | `crypto_sha256`, `crypto_hmac_sha256`, `crypto_random_bytes`, `crypto_constant_time_eq`, `crypto_sign_jwt_es256` |
| `text-format` | `filter_text` |
| `ai-api` | `ai_request` |
| `plugin-api` | `invoke`, `plugin_exists`, `invoke_caller` |
| `vocabulary` | `create_owned_vocabulary`, `list_owned_vocabularies` |
| `request-context` | `request_language`. The kernel also implements `get` and `set`; a plugin that wants them declares the imports itself. |
| `cache-api` | None. The kernel implements it, and a plugin that wants it declares the imports itself. |

The kernel scopes several of these. Item calls act as the current user, or need `item_background` in a cron or queue context. Structured `db` calls reach the tables the plugin's migrations create and the tables its manifest lists in `db_tables`, which can include shared tables. The `query` interface sees what the viewer may see. Request context keys and cache keys are namespaced by plugin name.

### The structured select

The `db` interface takes structured JSON and builds the query in the kernel, so a plugin never supplies SQL text on this path. A select is `{"table", "columns", "where", "order", "limit"}`, where `where` is a map of column to required value and `order` is a list of `{"column", "direction"}`. `update` and `delete` also accept `where` as a list of `{"field", "op", "value"}` conditions, joined by `AND`, with `op` one of `=`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `not_in`, `is_null` and `is_not_null`. An empty `where` on an update or delete is refused, so no call can mean every row by accident. Raw SQL needs `raw_sql = true`, runs only after the kernel parses it, and is described in [plugin-capabilities.md](../plugin-capabilities.md).

### Errors

Most wrappers return `Result<T, i32>`. The error is a code from `host_errors.rs`: negative numbers grouped by area, such as table not declared, raw SQL not declared, item access denied and the SDK's own serialization failures. `invoke` is the exception and returns `Result<String, String>`, because its error carries one of the stable prefixes described in [Plugin and Tap System](Design-Plugin-System.md#plugin-to-plugin-calls).

## Failure and isolation

A tap that panics or traps ends that call. The kernel logs it with the plugin and tap names, drops the instance, and goes on to the next implementing plugin. Because the instance was built for that call alone, the plugin's own memory is gone after a failure. Work the call already did through host functions, such as a database write or an enqueued job, is not undone. A failing notification tap does not stop the write. Only that plugin's own contribution is lost.

## Testing a plugin

On a native target the host wrappers are inert stubs, so a plugin crate compiles and its tests run with `cargo test -p <plugin>`. A test calls the generated inner function directly, which is `__inner_tap_item_access` for the access tap above, and builds its input with the SDK types. `plugins/trovato_blog/src/lib.rs` does this.

Tests that need the kernel use `TestApp` from `crates/kernel-test-common`, which a test file under `crates/kernel/tests/` reaches as `mod common;`. It starts the application against a real database. [plugin-development.md](../plugin-development.md#testing) shows both styles.

## Versioning

The plugin contract, which covers the WIT surface, the SDK crate, the manifest semantics and the error vocabularies, changes only by addition before 1.0. A new host function, tap, field type or error code is an addition, and `#[non_exhaustive]` on `FieldType` makes new kinds safe for plugins that match on it. The project has one version, and a plugin declares the API it targets as `api_version = "0.MINOR"`. [Versioning.md](Versioning.md) gives the rules.
