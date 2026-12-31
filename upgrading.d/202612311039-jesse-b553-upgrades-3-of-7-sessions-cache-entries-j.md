## Shared state across releases: a rule for kernel and plugin authors

**Who this affects:** nobody running a site; nothing to do before upgrading.
Sessions, cache entries and queued jobs written by the release before this one
are read as they are, so no visitor is signed out and no cache is cleared.

**The rule,** for anyone changing what the kernel keeps in Redis or in a
Postgres payload, because during a rolling upgrade two releases read and write
the same entries
([docs/design/upgrades-and-probes.md](docs/design/upgrades-and-probes.md#shared-state-across-releases-b553)):

- A cache value carries its format (`cache::VALUE_FORMAT`, written as `v1:`).
  Raise it when a cached encoding changes; each release then treats the
  other's entries as misses and never overwrites a later one's.
- Sessions, CSRF tokens, WebAuthn challenges, recovery flows, OAuth codes and
  the device registry change by addition only: a new field is optional with a
  default, an unknown field is ignored, nothing is renamed and no type changes.
- A kernel job payload or mail secret reference carries `"v"`. A worker gives
  back a job in a later format without counting an attempt; a later release
  reads every earlier one.
- Each format has a committed sample under
  `crates/kernel/tests/fixtures/state-formats/` that a unit test reads. A change
  that breaks one fails; add a sample for the new version instead.

A plugin's own cache values, tables and job payloads are the plugin's to
version: the kernel stores them as given.
