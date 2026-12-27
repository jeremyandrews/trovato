**Breaking change:** the kernel's tables and views are closed to plugins, to read and to write, in structured `db` calls and in raw SQL. The single exceptions, for shipped plugins no host interface serves, are listed with their reasons in `plugin/db_policy.rs`. See `UPGRADING.md` for how to check your own plugins first.

**Breaking change:** a plugin whose manifest names a kernel table in `db_tables` or under `[config] tables` does not load, and the error names the plugin, the table and what to use instead.

The plugin listing at `/admin/plugins` shows the tables each plugin declares beside its raw SQL mark.

Raw SQL that says `ONLY` before a table's name is refused. The parser took the word for the table and never saw the real one, so `FROM ONLY users` passed the check that refuses `FROM users`.
