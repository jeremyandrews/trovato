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
crate to the workspace members. The name is lowercase letters, digits and
underscores, starting with a letter.

## The manifest

- The manifest is the whole of what a plugin may do, and the kernel enforces
  it. With no `[capabilities]` table the plugin gets no host interface at all,
  and a call to an interface it did not declare cannot link
  (`docs/plugin-capabilities.md`). Declare what the code calls and no more;
  read the cost of a key before adding it.
- `api_version` names the plugin API the plugin was built against; omitted, it
  is the current kernel API. An in tree plugin carries the project version as
  its `version` (`docs/design/Versioning.md`, "Plugin manifests").
- Content tables do not belong in `db_tables`: read content with `query` and
  write it with `item-api` (`docs/plugin-capabilities.md`).
- A table of the plugin's own whose rows each belong to one blog goes in
  `blog_tables` as well as `db_tables`: on a blog's host the structured `db`
  calls then read and store that blog only, and raw SQL naming it is refused
  there, except over the four tables stamped with their item's blog
  (`docs/plugin-capabilities.md#blog_tables`).
- The migrations the manifest lists follow the kernel's rule: each leaves the
  previous release working (`docs/design/upgrades-and-probes.md`, section 3).

## Taps

- `#[plugin_tap]` for a tap that cannot fail, `#[plugin_tap_result]` for one
  that can (`docs/coding-standards.md`, "Tap Functions").
- The WIT writes taps in kebab case; the symbol a plugin exports is the snake
  case name, as `tap_item_view` for `tap-item-view` (`crates/wit/kernel.wit`).
- Some taps are declared in the contract but not yet dispatched; the WIT marks
  them "dispatch pending". Check before building on one.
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
  a declared trust grant, not a convenience (`docs/plugin-capabilities.md`).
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
