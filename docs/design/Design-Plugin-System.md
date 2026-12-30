# Trovato Design: Plugin and Tap System

The kernel runs every plugin as a WebAssembly module and reaches it through taps, named entry points that a plugin exports and the kernel calls. This part of the design explains how modules are loaded, isolated and called, and why each call gets a fresh instance. The plugin author's side (crate, macros, types) is in [Plugin SDK Specification](Design-Plugin-SDK.md).

## Why WebAssembly

The requirement is that an operator can enable or disable a plugin without recompiling the kernel. Rust offers three routes.

1. **Dynamic libraries.** Rust has no stable ABI, so a plugin built with one compiler version may not load into a kernel built with another.
2. **A scripting language.** This works, but plugins would no longer be Rust and would lose its type system.
3. **WebAssembly.** A plugin compiles to a `.wasm` file, loads at runtime, and runs in a sandbox. Any language that targets WebAssembly can write one.

WebAssembly is the one route that gives runtime loading, a security boundary and near native speed together. The kernel uses Wasmtime as the runtime.

## Core modules, not components

Plugins are core modules built for `wasm32-wasip1`. The kernel does not use the component model or generated bindings.

- **The contract.** `crates/wit/kernel.wit` lists every host interface and every tap. It is the written contract. The kernel does not generate code from it.
- **Host functions.** The kernel registers each host function by hand on a Wasmtime `Linker` under an import module named `trovato:kernel/<interface>`, for example `trovato:kernel/logging`. The SDK declares the matching `extern "C"` imports. Arguments are pointers and lengths into the plugin's linear memory, and most functions pass JSON strings.
- **Tap exports.** The kernel looks up an export whose name is the tap name in snake case, such as `tap_item_view`. The WIT file writes the same name in kebab case, `tap-item-view`. A test checks that the WIT export list and the kernel's `KNOWN_TAPS` list agree under that substitution, so the two cannot drift apart.
- **Async host calls.** Host functions are async on the Wasmtime side. A guest sees a blocking call while the host suspends the guest's stack and awaits the database or network future. No thread is blocked and nothing waits on a separate pool.

## Loading plugins

Plugins live in `plugins/<name>/`, or in any directory on the configured search path. Each holds a manifest and a compiled module.

```text
plugins/
  trovato_blog/
    trovato_blog.info.toml    manifest
    trovato_blog.wasm         compiled module
```

At startup the kernel does the following.

1. It scans each directory on the search path for one `*.info.toml` per plugin and parses it. It then checks each name ([plugin names](../plugin-development.md#plugin-names)): a plugin with a name that is not its own, or that two directories hold, is refused with the reason and the rest still load. `PLUGIN_OVERRIDES` lets an operator name plugins that a later directory may replace.
2. It reads the set of enabled plugins from the `plugin_status` table.
3. It compiles each enabled plugin's `.wasm` file to a Wasmtime `Module`, once, on blocking threads so compilation runs in parallel. A plugin that fails to parse or compile is recorded in the runtime's load errors and skipped. The rest still load.
4. For each plugin it builds a `Linker` that exposes only the host interfaces the manifest declares, then keeps the `Linker` for every later call.
5. It builds the tap registry from the loaded plugins.

### The manifest

The manifest is `<name>.info.toml`. The parser is `PluginInfo` in `crates/kernel/src/plugin/info_parser.rs`.

| Key | Meaning |
|-----|---------|
| `name`, `description`, `version` | Required. The name must match the directory and file names. |
| `api_version` | `MAJOR.MINOR` of the plugin API the plugin was built for. It defaults to the kernel's own. |
| `default_enabled` | Whether the plugin is enabled on first install. Defaults to true. |
| `dependencies` | Plugins that must be installed first. |
| `[taps]` | `implements` lists the taps the plugin exports. `weight` orders it among other implementers. `options` is reserved and has no fields. |
| `[migrations]` | `files` lists SQL files, and `depends_on` orders them against other plugins. |
| `[capabilities]` | What the plugin may reach. See below. |
| `item_tap_kinds` | Item kinds besides content the plugin's item taps hear of, such as `["media"]`. A name that is not a registered kind refuses the plugin when it loads. |
| `record_types`, `config`, `vocabulary_owners` | Declarations the kernel reads for lightweight record types, configuration export and import, and owned vocabularies. |

The parser rejects an unknown tap name, an unknown host interface name and a malformed `api_version`. At install and enable time the kernel requires the plugin's API major version to equal the kernel's and the minor version to be no greater than the kernel's.

### Capabilities

A plugin has no host access unless its manifest asks for it. The `[capabilities]` table has these keys: `host_interfaces`, `db_tables`, `raw_sql`, `ai_background`, `item_background`, `mail_users`, `user_directory`, `http_max_transfer` and `public_functions`. [plugin-capabilities.md](../plugin-capabilities.md) describes each one.

- **`host_interfaces`** is the deny list inverted. The plugin's `Linker` offers only the named interfaces. A manifest with no `[capabilities]` table gets none of them. At load time the kernel reads the module's import section and refuses a plugin that imports an interface it did not declare. The failure names the plugin and the interface instead of surfacing as a trap in the middle of a request.
- **`db_tables` and `raw_sql`** scope the `db` interface. Structured calls reach only the tables the plugin's own migrations create plus the tables listed in `db_tables`, and never one of the kernel's own tables, apart from the single exceptions listed in `plugin/db_policy.rs`. Raw SQL needs `raw_sql = true`, and the kernel parses each statement before running it.
- **The remaining keys** gate single host functions: a background call to the AI or item interfaces, mail to a named user, the user directory, the streaming HTTP transfer ceiling, and the functions another plugin may `invoke`.

The host interfaces a manifest may name are `ai-api`, `cache-api`, `crypto-api`, `db`, `http`, `item-api`, `logging`, `mail`, `plugin-api`, `query`, `queue`, `request-context`, `text-format`, `timer`, `user-api`, `variables` and `vocabulary`.

### Status, dependencies and install

Whether a plugin is installed and enabled is a row in `plugin_status`. `trovato plugin install` checks API compatibility, requires every dependency to be installed already, copies the compiled module into place, runs the plugin's migrations, and marks it enabled. `trovato plugin enable`, `disable`, `list` and `migrate` manage it afterwards.

`dependencies` is checked at install and orders migrations. It does not order tap dispatch, which uses weight.

`tap_install` runs once per plugin. The first server to start after the install claims it in `plugin_status` and dispatches it in a background task, with services attached so the plugin can use `item-api` and `query`. If several servers start together, only the one whose claim lands runs the tap. `tap_enable`, `tap_disable` and `tap_uninstall` are declared in the contract and are not dispatched.

## The tap registry

The tap registry maps each tap name to the plugins that implement it. It is built once at startup from the loaded plugins' `[taps] implements` lists. Each list is sorted by the plugin's `weight`, lowest first. Plugins with equal weight have no defined order, so a tap's result must not depend on how two same-weight plugins are arranged.

## Calling a tap

### A fresh instance for every call

Wasmtime's `Store` is neither `Send` nor `Sync`, so one store per plugin cannot serve concurrent requests. Sharing it behind a lock would let only one request run taps at a time.

The kernel instead compiles each plugin once, which is shareable, and builds a new `Store` and a new instance for every tap call. The engine uses the pooling allocator, so instantiation is cheap, and the store is dropped when the call returns.

This has consequences plugin authors need to know.

- A plugin's linear memory and globals reset on every call. Nothing carries over from one tap call to the next, even inside one request and even between two taps of the same plugin.
- Instances of different plugins never share memory. Plugins communicate through the database or through `invoke`. Request context keys are namespaced by plugin name, so one plugin cannot read another's entries.
- State that must outlive a call goes to the database, the cache or a host function.

### The call protocol

The dispatcher, in `crates/kernel/src/tap/dispatcher.rs`, runs one function, `instantiate_and_call_export`, for every tap and every plugin to plugin call.

1. It creates a `PluginState` holding the request state, the plugin's name, its database policy, its capability flags and a resource limiter. It builds a `Store` around it.
2. It sets the epoch deadline and, unless fuel metering is turned off, the fuel budget.
3. It instantiates the module with the plugin's own `Linker`.
4. It resolves the export. A missing export is reported as its own kind of failure, and the dispatcher logs it and moves on.
5. It writes the input JSON into the plugin's memory. A plugin built against the current SDK exports an allocator, `__trovato_alloc`, and the host asks it for scratch space. A plugin built before that change gets the older protocol, which writes at offset zero and caps input at 64 KiB.
6. It calls the export with a pointer and a length. The export returns one 64 bit value holding the output pointer in the high half and the length in the low half. A negative length marks an error, which only the queue worker reads.
7. It reads the output, up to 8 MiB in either direction, and returns it as a string.

Every call is a tracing span named `plugin.tap` and feeds the tap duration metric.

### Input and output are JSON

Every tap takes its whole input as one JSON string and returns one JSON string. The kernel serializes an item once, hands the same text to each implementing plugin, and parses what comes back. `tap_item_view` receives the full item. `tap_item_access` receives the item's identity, the operation and the user's permissions.

The WIT file records the benchmark behind this choice. The Phase 0 benchmarks, kept in `benchmarks/phase0`, compared passing a full item as JSON with passing a handle and reading fields through host calls. The WIT header reports full serialization as 1.2 to 1.6 times faster, because one copy across the boundary beats many small host calls. The design therefore has one data mode, and no handle API exists.

### Several plugins on one tap

`TapDispatcher::dispatch` calls the implementing plugins one after another in weight order. Each plugin gets the same input and its own fresh instance. Plugin B does not see changes made by plugin A. The kernel collects the outputs, and how it combines them depends on the tap.

| Tap | How outputs combine |
|-----|---------------------|
| `tap_item_view` | Each output is HTML or a render tree, and the kernel appends them in weight order. |
| `tap_item_access` | A `Deny` from any plugin denies. Otherwise a `Grant` allows, except that a `Grant` of anything but `view` to a user who is not signed in is ignored. All `Neutral` falls through to the role permissions. |
| `tap_item_presave` | Returned `fields` merge into the write, and the last plugin wins for each field. |
| `tap_item_insert`, `tap_item_update`, `tap_item_delete` | Notifications. The kernel does not read the output, and a failure cannot stop the write. |
| `tap_menu`, `tap_perm`, `tap_admin_nav` | The kernel reads each plugin's list once at startup and merges them. |

A plugin that traps or runs out of budget is logged and skipped. The other plugins still run.

A plugin that handles a write tap may itself save an item. The nested write fires its taps for every plugin except those already handling a write around it, and a write nested four deep is refused. The `item-api` interface documents the error codes.

### The request state

`RequestState` in `crates/kernel/src/tap/request_state.rs` describes the request a call serves. It holds no `Store` and no instance.

| Field | Purpose |
|-------|---------|
| `user` | The user's id, whether they are signed in, their permissions, and a marker for the kernel's background principal used by cron and the queue. |
| `context` | A per-request key and value map behind the `request-context` interface. |
| services | Shared services such as the database pool, the cache, and the item and gather services. A call made with no services attached, such as the startup `tap_menu` call, gets none. |
| `invocation_depth` | How deep a chain of `invoke` calls has gone. Only the kernel sets it. |
| `read_stages` | The stages a read draws on. A plugin cannot set it. Live is the default. |
| `language` | The language the page is rendered in, where known. |

The dispatcher gives each call its own copy. A plugin to plugin call receives a clone of its caller's state with the depth raised by one.

Plugins are stage transparent. The kernel decides which stages a read uses, and `get-item`, `query-items` and `query` apply them without the plugin naming one.

The `request-context` keys are namespaced by plugin name, so a plugin reads back only what it set itself during the same request. The `cache-api` keys are namespaced the same way and stored in the shared Redis cache with a five minute default lifetime. Tags are prefixed with the plugin name too.

## Limits on a call

The kernel bounds what one call can use. The limits live in `crates/kernel/src/plugin/limits.rs`, and the environment variables that tune them are read in `crates/kernel/src/config.rs`.

| Bound | Default |
|-------|---------|
| Linear memory per store | 64 MiB, enforced by a resource limiter that fails the call with a trap naming the plugin. The pooling allocator's slab is the same size and acts as a backstop. |
| Table elements per store | 10,000 |
| Instances per store | 1 |
| Guest CPU time, request taps | 10 seconds, measured with Wasmtime epochs that a background thread advances once a second |
| Guest CPU time, background taps | 150 seconds. `tap_install`, `tap_cron`, `tap_queue_worker`, `tap_queue_info` and `tap_timer` count as background. |
| Wall clock ceiling | 120 seconds for a request tap and 900 seconds for a background tap |
| Fuel | On by default: 10,000,000,000 for a call, 150,000,000,000 for a background tap. |
| Rows and bytes one SQL statement returns | 10,000 rows and 16 MB. Past either the call is refused. |
| Wait of an SQL statement for a lock | 2 seconds |
| Input and output size | 8 MiB for a plugin built against the current SDK |

Time spent waiting inside host functions is credited back to the epoch budget, so a slow provider is not billed as a runaway loop. The wall clock ceiling bounds that credit, so a plugin looping over slow host calls is still cut off. The log records whether CPU or wall time ended a call.

## Plugin to plugin calls

Most communication between plugins goes through taps and shared database state. For the cases where a synchronous call is needed, the `plugin-api` interface has two functions.

```wit
invoke: func(plugin-name: string, function-name: string, payload: string)
    -> result<string, string>;
plugin-exists: func(plugin-name: string) -> bool;
```

`invoke` runs an exported function of another plugin and returns its result as a string. `plugin-exists` says whether a plugin is installed and enabled.

- **Consent.** The callee lists the functions it exposes in `public_functions` under `[capabilities]`. A function not on the list cannot be reached, and a plugin with no list exposes nothing.
- **Isolation.** The target runs in its own fresh instance and its own store, with a clone of the caller's request state. It sees the same user, so it makes its own permission checks.
- **Bounds.** A chain may go eight frames deep, and a payload or result may be at most 1 MiB. The call uses the request tap deadline.
- **Errors.** The error string begins with a stable prefix: `target-not-found`, `permission-denied`, `function-not-exported`, `target-errored`, `payload-too-large` or `recursion-limit-exceeded`. A plugin branches on the prefix and treats the rest as detail.

## Spreads, looks and lenses

A plugin adds spreads, looks, lens presets and lens layouts as data, in
directories beside its manifest, read once at startup into the registries the
kernel's own definitions are in ([display.md](display.md), section 8, "Plugins",
and its "Where it is (B478i)"). This adds directories to the contract, not
host calls or taps: nothing a plugin declares here runs at render time, so a
listing of N rows makes no plugin call whatever it draws.

```
plugins/<name>/
  spreads/<spread>.spread.toml         templates/spreads/<spread>.html
  looks/<look>.look.toml               templates/looks/<look>.html
  lenses/<item_type>.<lens>.toml       (a lens configuration)
  lens_layouts/<layout>.toml           templates/lens/layouts/<layout>.html
  static/                              stylesheets, and one ES module per spread
```

Each file is read with `deny_unknown_fields` by the reader the kernel's own
definitions use, through the shared settings schema, and each template under
the plugin rules of the template lint. The walls, and why:

- **No unescaped plugin text.** Autoescape stays on; `safe` only on the plan's
  own `row.html`, `field.html` and `group.html`; a template pulls in only its
  plugin's display templates and is named for one of its definitions; no
  plugin ships a lens template. The lint is the first wall; the second is that
  a spread's, look's or layout's output passes the display sanitiser
  (`Policy::Spread`, `Policy::Display`), the kernel's drawn rows put back
  after it in slots that only text could occupy.
- **No script but one module.** No inline `<script>` or `on*` attribute; a
  spread may ship one same origin ES module, which imports nothing (no
  static or dynamic `import`, no `export ... from`). Looks and layouts ship none. The Content Security Policy is
  unchanged.
- **No free CSS.** No `style` attribute or element; settings are of the
  kinds that choose (tokens, numbers, flags, options) and reach a class list
  only as a class the definition declares.
- **No breakage.** A refused definition disables only itself, logged with
  its file and reason; a page naming it draws with the kernel default. A
  plugin may not take a kernel name; two plugins naming one both lose it.
- **No overwrite.** A lens preset applies only to the declaring plugin's own
  item types and only until a site builder saves a configuration; it is never
  written to the table.

`plugins/trovato_display_example/README.md` is the worked example.

## Declared and not dispatched

The contract names some taps the kernel never calls. A manifest may list them and loads without complaint.

| Tap | State |
|-----|-------|
| `tap_theme`, `tap_preprocess_item` | Not dispatched, for reasons recorded in [KNOWN-ISSUES.md](../../KNOWN-ISSUES.md). [ROADMAP.md](../../ROADMAP.md) mentions them in the section on the contact form and the plugin surfaces it needed. A plugin page reaches the theme through the `theme` field of its `tap_page` response instead. |
| `tap_item_view_alter`, `tap_categories_term_insert`, `tap_categories_term_update`, `tap_categories_term_delete`, `tap_user_export` | Declared in the WIT and not dispatched. ROADMAP.md has no entry for them. |
| `tap_enable`, `tap_disable`, `tap_uninstall` | Declared and not dispatched. ROADMAP.md has no entry for them. |
| `tap_ai_request`, `tap_chat_actions` | Declared and not dispatched. The three `tap_assistant_*` taps replace `tap_chat_actions`. |
