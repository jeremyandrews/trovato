Two releases running side by side against the same Redis and Postgres, as
they do during a rolling upgrade, now read each other's shared state safely.
Until now only the schema had a compatibility rule; a cache entry, a queued
job or a mail reference written by one release was read by the other as if it
were its own.

Every value the kernel stores in the shared cache and the page cache now starts
with its format (`v1:`). A server meets an entry in another format as a miss,
logged at DEBUG, and never overwrites one in a later format, so a newer
release's entries stand while an older server runs beside it. Values written
before this change have no prefix and are read as format 1, so the upgrade
clears nothing. A plugin's own cache values and the group grant epochs, which
are signals rather than encodings, are stored as given.

The kernel's batch, gather export, comment delete and search vector jobs and
the mail outbox's secret references carry `"v"`. A worker that meets a later
version gives the job back unrun, its attempt not counted, and offers it again
a minute later, where it used to drop the job as malformed or fail the mail
for good. Mail left this way counts against no site limit. A kernel timer this server has no handler for is left the same way
instead of failing after three attempts.

Sessions, CSRF tokens, WebAuthn challenges, recovery flows, OAuth codes and the
device registry were already read tolerantly (unknown fields ignored), and stay
additive only. A CSRF token in a shape this release does not mint is now kept
when a form is submitted, where it used to be pruned. Every shared format is
listed in `docs/design/upgrades-and-probes.md`. Each one with an encoding of
its own has a committed sample under
`crates/kernel/tests/fixtures/state-formats/`, read on every build: by a unit
test, and for the session record, taken from a server of the previous release,
by an integration test against Redis.
