---
name: writing-trovato-plugins
description: Use when writing or changing a Trovato plugin, in plugins/ or in a repository of its own built against trovato-sdk. Covers the manifest, taps, host calls, access, the queue and testing a plugin, and says which docs hold each API detail.
---

# Writing Trovato plugins

This skill holds the conventions. Every API detail is in a doc it names; read
the doc rather than writing a signature from memory.

## First, find the docs that match the SDK

From the plugin's directory, run the script beside this file:

```sh
sh .agents/skills/writing-trovato-plugins/scripts/docs-path.sh
```

(with the path adjusted to where you run it from). It asks `cargo metadata`
where the plugin's `trovato-sdk` comes from and prints the `docs/` directory
of that checkout. In this repository that is its own `docs/`. A plugin in a
repository of its own depends on `trovato-sdk` by git at a pinned revision,
so cargo checks out the whole Trovato repository at that revision, and the
docs printed are the ones written for the API the plugin builds against.
Read every doc below from that directory.

## Where each detail lives

- `docs/plugin-development.md`: the step by step guide, every tap and host
  function with an example.
- `docs/plugin-quick-reference.md`: the same, condensed.
- `docs/plugin-capabilities.md`: what each `[capabilities]` key grants and
  what granting it costs.
- `docs/plugin-error-codes.md`: what each negative host result means and what
  to do about it.
- `docs/plugin-queue.md` and `docs/plugin-timers.md`: deferred work.
- `crates/wit/kernel.wit`: the contract itself. The generated facts in
  `AGENTS.md` list its interfaces, functions and taps.

## Starting one

`trovato plugin new <name>` from the repository root scaffolds `plugins/<name>/`
(manifest, crate, taps, migrations directory and an `AGENTS.md`) and adds the
crate to the workspace members. The name is 2 to 40 lowercase letters, digits
and underscores, starting with a letter, and the directory, the manifest file and
the `name` in it all have it. A plugin kept outside this repository does not start
its name with `trovato_` or `test_` (`docs/plugin-development.md`, "Plugin names").

## The manifest

- The manifest is the whole of what a plugin may do, and the kernel enforces
  it. With no `[capabilities]` table the plugin gets no host interface at all,
  and a call to an interface it did not declare cannot link
  (`docs/plugin-capabilities.md`). Declare what the code calls and no more;
  read the cost of a key before adding it.
- `api_version` names the plugin API the plugin was built against; omitted, it
  is the current kernel API. An in tree plugin carries the project version as
  its `version` (`docs/design/Versioning.md`, "Plugin manifests").
- A kernel table in `db_tables` keeps the plugin from loading, and raw SQL that
  names one is refused: read content with `query` and write it with `item-api`
  (`docs/plugin-capabilities.md#kernel-tables`).
- A table of the plugin's own whose rows each belong to one site goes in
  `site_tables` as well as `db_tables`: on a site's host the structured `db`
  calls then read and store that site only, and raw SQL naming it is refused
  there, except over the four tables stamped with their item's site
  (`docs/plugin-capabilities.md#site_tables`).
- The migrations the manifest lists follow the kernel's rule: each leaves the
  previous release working (`docs/design/upgrades-and-probes.md`, section 3).

## Taps

- `#[plugin_tap]` for a tap that cannot fail, `#[plugin_tap_result]` for one
  that can (`docs/coding-standards.md`, "Tap Functions").
- The WIT writes taps in kebab case; the symbol a plugin exports is the snake
  case name, as `tap_item_view` for `tap-item-view` (`crates/wit/kernel.wit`).
- Some taps are declared in the contract but not yet dispatched; the WIT marks
  them "dispatch pending". Check before building on one.
- The item taps are about content. A plugin that wants the items of another
  kind, such as media, names it in the manifest's `item_tap_kinds`, and reads
  the payload's `kind` (`docs/plugin-development.md`, "Items of other kinds").
- Do not panic: a panic aborts the tap, so return an error. Keep no global
  mutable state, since each request gets a fresh instance, and do not assume
  an order between plugins; tap weights set it (`docs/plugin-development.md`,
  "Best Practices").

## Host calls

- Host functions are in `trovato_sdk::host`, which the prelude does not
  include (`docs/plugin-development.md`, "Best Practices").
- A failed call returns a negative code; handle the codes the call can return
  (`docs/plugin-error-codes.md`).
- Use the structured `db` calls; never build SQL by concatenation. `raw_sql` is
  a declared trust grant, not a convenience, and calls only listed functions
  (`docs/plugin-capabilities.md#functions-raw-sql-may-call`).
- A plugin has no filesystem (`README.md`).

## Access

- Return `Neutral` from `tap_item_access` unless the plugin needs logic beyond
  the kernel's permission fallback; deny wins over grant
  (`docs/plugin-development.md`, "Access Control").
- Cron and the queue worker run with no user: item calls there are refused
  unless the manifest declares `item_background`
  (`docs/plugin-capabilities.md`).
- Check permissions before a sensitive operation, validate input and sanitize
  output (`docs/plugin-development.md`, "Security").

## Spreads, looks and lenses

A plugin adds to how pages look as data, never code: no tap is called at
render time ([docs/design/display.md](../../../docs/design/display.md), section
8; the worked example is `plugins/trovato_display_example/README.md`).

- **Layout.** `spreads/<name>.spread.toml` with `templates/spreads/<name>.html`,
  stylesheets and at most one ES module under `static/`; `looks/<name>.look.toml`
  with `templates/looks/<name>.html`; `lenses/<item_type>.<lens>.toml`, a
  lens preset for an item type the plugin itself declares; and
  `lens_layouts/<name>.toml` with `templates/lens/layouts/<name>.html`.
- **Keys.** The kernel's own readers, `deny_unknown_fields`: a spread's
  `label`, `description`, `rows`, `row_mode`, `template`, `stylesheets`,
  `module`, `classes`, `cell_width`, `settings`, `constraints`; a look's
  `label`, `accepts`, `values`, `behaviour`, `classes`, `template`,
  `stylesheets`, `settings`, `constraints`; a layout's `label`, `regions`,
  `stylesheets`; a preset is a lens configuration (`layout`, `fields`,
  `groups`).
- **Settings** use the closed kinds that choose rather than say: `boolean`,
  `integer`, `number`, `duration`, `select`, `heading_level`, `spacing`,
  `aspect_ratio`, `color`, `field`, `lens`, `look`, `image_set`, and
  `responsive` of those. Free text kinds are refused, and no plugin adds a
  kind before 1.0. A setting reaches a class list only as a class the
  definition declares in `classes`.
- **The lint**, at startup, on every plugin display template: `safe` only on
  the `html` of a row, a field or a group of the display tree;
  `include`, `import` and `extends` only of the plugin's own display
  templates; no inline `<script>`, `<style>`, `style` attribute, `on*`
  attribute, `javascript:` address, or `base`, `meta`, `link`, `iframe`,
  `object`, `embed`, `form`, `template`, `svg` or `math` element. Autoescape
  stays on. What a spread's, look's or layout's template writes passes the
  display sanitiser too.
- **Names.** A display template is named for one of the plugin's own
  definitions (`spreads/<spread>.html`, `spreads/<spread>--<gather>.html`,
  partials under `spreads/<spread>/`); a plugin ships no lens template.
- **Refusals** disable only the definition, with an error in the startup log
  naming the file and the reason: a kernel name (`grid`, `card`, `title`,
  `stack`), the same name in two plugins (both lose it), an unknown key, a bad
  setting, a missing template or asset, a lint breach, a module that imports
  anything (a spread ships one module, which imports nothing). A gather or lens naming a disabled one draws with the
  kernel default and logs once.
- **Assets** are served from `/static/plugins/<name>/` and linked once per
  page, only when the definition draws on it; the module as
  `<script type="module" src>`. The Content Security Policy is unchanged.

## The queue

Enqueue work, typically from `tap_cron`, declare the queues in
`tap_queue_info`, and do the work in `tap_queue_worker`, which tells the queue
whether a failure should be retried (`docs/plugin-queue.md`).

## Testing a plugin

- Unit tests live in `plugins/<name>/src/lib.rs` and call the `__inner_` function
  `#[plugin_tap]` generates for each tap (`docs/coding-standards.md`, "Testing
  with `__inner_*`"). Run them with `cargo test -p <name>`.
- A test that needs the kernel uses `TestApp` and lives in
  `crates/kernel/tests/` (`docs/plugin-development.md`, "Integration Testing").
  It follows the kernel's test conventions: see the
  `contributing-to-the-kernel` skill.
- Build the module with `cargo build --target wasm32-wasip1 -p <name> --release`.
