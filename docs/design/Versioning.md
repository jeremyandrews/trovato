# Versioning

Trovato has **one version number**. The kernel, the SDK crates, every plugin,
every plugin manifest, the plugin API tuple and the Docker tags all carry it,
and they all move together.

<!-- version:begin -->
At 0.106.0 the plugin API is `(0, 106)` and every manifest declares
`api_version = "0.106"`. At 1.0.0 the API becomes `(1, 0)` and every manifest
declares `"1.0"`. There is no case where one of these numbers moves and the
others do not.
<!-- version:end -->

This is a deliberate simplification. Earlier in development there were four
independent tracks (a kernel version, a plugin API version, an SDK crate version
and a plugin version) and keeping them straight cost more than the flexibility
was worth. A reader who knows which Trovato a site runs now knows exactly which
plugin API it serves and which SDK its plugins were built against.

## Where the number lives

The single source is `[workspace.package]` in the root `Cargo.toml`:

<!-- version:begin -->
```toml
[workspace.package]
version = "0.106.0"
```
<!-- version:end -->

Every in-tree crate inherits it with `version.workspace = true`. No crate in the
workspace declares its own version. Everything else derives from it, and the
full list of places that move together is in [version-map.md](version-map.md).

## Semantics

The project version follows [Semantic Versioning 2.0.0](https://semver.org/):

- **MAJOR**: breaking changes to the plugin contract, user-facing behaviour, the
  database schema, or the configuration format
- **MINOR**: new features, admin pages, config entities, new host functions and
  taps (backward compatible)
- **PATCH**: bug fixes, security fixes, performance improvements

The version in `Cargo.toml` is the next release, not a count of changes. A pull
request raises it only when it still equals the newest `v*` tag, which makes
that pull request the first change after a release; once raised it is never
raised again before it is tagged. The classes above decide how far the first
raise goes; a new host function or manifest key added after it belongs to the
version `main` already heads for. A change that would need a MAJOR while `main`
heads for a MINOR is a stop for the maintainer, not a second bump.
`scripts/version-check.sh` enforces this in CI.

The plugin API tuple is the same version with the patch component dropped,
declared as `KERNEL_API_VERSION` in `crates/kernel/src/plugin/mod.rs`, where it
is derived from the crate version rather than written out:

<!-- version:begin -->
`0.106.0` gives `(0, 106)`.
<!-- version:end -->
`crates/kernel/src/plugin/mod.rs`.

## Compatibility rule

At plugin install and enable time the kernel enforces:

```
Plugin API MAJOR == Kernel API MAJOR
Plugin API MINOR <= Kernel API MINOR
```

<!-- version:begin -->
With a kernel at API 0.106:

| Plugin API | Compatible? | Reason |
|------------|-------------|--------|
| 0.106 | Yes | Exact match |
| 0.42 | Yes | Same major, older minor: the kernel provides everything it asks for |
| 0.107 | No | Needs host functions this kernel may not export |
<!-- version:end -->
| 1.0 | No | Major version mismatch |

The check runs before any expensive work (WASM compilation, migrations) and
produces an error naming both versions.

This is a compatibility gate, not a provenance check. It answers "does this
kernel provide everything the plugin declared it needs", and nothing more.

## The contract is frozen; the number is pre-1.0

The plugin boundary (the WIT surface, the `trovato-sdk` crate, the manifest
semantics, the error vocabularies) was frozen before the first public release
and does not change before 1.0.

Read that alongside how SemVer treats 0.x versions, because the two do not line
up. Under the 0.x rules a breaking change is permitted by a MINOR bump, so
`cargo-semver-checks` in the `SDK Semver Gate` CI job **cannot** fail a break
that moves one MINOR to the next. Before 1.0 the freeze is therefore policy, held by
review, not by the tool. At 1.0.0 the tooling and the policy agree again, and a
break requires a MAJOR bump plus a written justification.

The short version: do not break the plugin contract. That the version number
starts with a zero does not make it negotiable.

What the freeze permits is addition: a new optional field on a
`#[non_exhaustive]` type that deserializes with a default, a new function in the
SDK, a new tap a plugin may choose to implement. A plugin built before the
addition keeps working unchanged. Additions since the last release tag:

| Since | Addition | Where |
|---|---|---|
| v0.105.0 | Queue workers can opt into permanent failure through the existing WIT error string. Plain returns still consume the job. | `trovato_sdk::QueueError`, [worker outcomes](../plugin-queue.md#telling-the-queue-why) |
| v0.105.0 | `ApiResponse::form` and `ApiResponse::with_form`: a `tap_api` page hands the kernel a form to build, draw and check (B83b) | `trovato-sdk` `types.rs`; [plugin-development.md](../plugin-development.md#serving-a-form) |
| v0.105.0 | `ApiRequest::form_values` and `ApiRequest::form_value`: the checked values of a submitted plugin form (B83b) | `trovato-sdk` `types.rs` |
| v0.105.0 | `render::escape_html`, re-exported as `trovato_sdk::escape_html` (B83b) | `trovato-sdk` `render.rs` |
| v0.105.0 | `ApiResponse::messages`, `ApiResponse::with_message`, `StatusMessage` and `MessageLevel`: status messages a `tap_api` answer leaves for the visitor's next page (B85b) | `trovato-sdk` `types.rs`; [plugin-development.md](../plugin-development.md#showing-a-status-message) |

These ship in the version `[workspace.package]` already names (0.106.0), which
is ahead of the newest tag, so no version was raised for them.

## Plugin manifests

Plugins declare both numbers in `.info.toml`:

<!-- version:begin -->
```toml
name = "my_plugin"
description = "Example plugin"
version = "0.106.0"
api_version = "0.106"
```
<!-- version:end -->

- `version` is the plugin's own version. In-tree plugins carry the project
  version, because they are released as part of Trovato. An out-of-tree plugin
  is free to version itself however it likes.
- `api_version` is the kernel API it targets. Every plugin, in-tree or not,
  declares the API it was built against.

If `api_version` is omitted it defaults to the current kernel API.

## Host function lifecycle

Host functions and taps follow four states:

1. **experimental** — available but may change without notice
2. **stable** — committed contract; changes only via deprecation
3. **deprecated** — still works, logs a warning naming the replacement and the
   removal version
4. **removed** — gone in the next MAJOR

Deprecation lasts at least one MINOR before removal.

## Docker images

Every image is built for amd64 and arm64.

- **Release tags** (`vX.Y.Z`): tagged with the full version, with major.minor,
  and with `latest`
- **Nightly builds** (every push to `main`): tagged `nightly`, `nightly-<sha>`,
  and a version derived from the newest release tag

While no `vMAJOR.MINOR.*` tag exists, which is the case whenever `main` heads
for a new minor or major, a nightly is a SemVer prerelease of `MAJOR.MINOR.0`,
so it sorts below that release whichever is published first:

```
version = MAJOR.MINOR.0-nightly.<commits since the previous v* tag>
```

Once a `vMAJOR.MINOR.*` tag exists, a nightly is numbered from it:

```
version = MAJOR.MINOR.(PATCH + commits since that tag)
```

That second form carries no such guarantee. After `v0.105.0`, the first commit
on `main` publishes `0.105.1` and the second `0.105.2`, so while `main` heads
for a patch release a nightly can take that release's number, or pass it,
before the tag is pushed. Heading for a new minor avoids it.

`MAJOR.MINOR` is read from `[workspace.package] version` in `Cargo.toml` by
`.github/workflows/docker-publish.yml`; the workflow carries no copy of it. See
[version-map.md](version-map.md).

## Support policy

At most two active MAJOR versions:

- **Current major**: bug fixes, security fixes, new features
- **Previous major**: security fixes (12 months), critical bug fixes (6 months)

Before 1.0 there is one active line and no back-porting.
