An audit of every user facing doc for an instruction to write SQL or run
`psql` by hand, at `docs/design/no-sql-in-docs.md`, with the easy rewrites
already done: the front page setting in `building-your-first-site.md` now
names the settings form and a config YAML file instead of an `INSERT`; the
dead letter queue section of `plugin-queue.md` drops a SQL block that only
duplicated the JSON API two paragraphs above it; `phase-6d-features.md`
stops showing the `search_field_config` table as a thing to edit directly,
since the admin form and `config import` already cover it; `plugin-development.md`
says plainly that its `gather_query` migration example is a plugin author's
install code, not something a site builder runs by hand, and names the
non-plugin alternative; `UPGRADING.md` swaps a raw `psql` rebuild request for
`trovato search rebuild`, which already does the same write; and every
tutorial step that checked its work with `psql`, reading or writing, now
points at the admin screen or page that shows the same thing.

Two settings the docs still ask an operator to set with SQL, `queue_runner`
and the per type sync embedding policy, have no admin UI or CLI path yet;
they are named as gaps for a later change rather than rewritten to point at
something that does not exist.
