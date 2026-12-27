**Breaking change:** the kernel's tables and views are closed to plugins, to read and to write, in structured `db` calls and in raw SQL. The single exceptions, for shipped plugins no host interface serves, are listed with their reasons in `plugin/db_policy.rs`. See `UPGRADING.md` for how to check your own plugins first.

**Breaking change:** a plugin whose manifest names a kernel table in `db_tables` or under `[config] tables` does not load, and the error names the plugin, the table and what to use instead.

The plugin listing at `/admin/plugins` shows the tables each plugin declares beside its raw SQL mark.

**Security:** raw SQL could read the tables it is refused, `users` and its password hashes included, by naming them where the kernel's parser and PostgreSQL read a statement differently (`FROM ONLY users`, `SELECT 1 END, name FROM users`, `SELECT pass OR FROM users` and others). Only a plugin holding `raw_sql` could do it. Those shapes are now refused, and so is a denied function called in `FROM`.
