**Breaking change:** one SQL statement of a plugin may return at most 10,000 rows and 16 MB (`PLUGIN_LIMIT_QUERY_ROWS`, `PLUGIN_LIMIT_QUERY_BYTES`). Past either, the call is refused with the new error -89 (`ERR_DB_RESULT_TOO_LARGE`), a write is rolled back, and the rest is not read. See `UPGRADING.md`.

**Breaking change:** a plugin's SQL statement waits at most 2 seconds for a lock (`PLUGIN_LOCK_TIMEOUT_MS`), and one statement of a plugin's migration runs for at most 30 minutes (`PLUGIN_MIGRATION_STATEMENT_TIMEOUT_SECS`).

**Breaking change:** the instructions a plugin runs are counted by default (`PLUGIN_ENABLE_FUEL`). A call has 10,000,000,000 and a background tap 150,000,000,000 (`PLUGIN_BACKGROUND_FUEL_LIMIT`, which follows `PLUGIN_BACKGROUND_TAP_DEADLINE_SECS` when it is not set).

A setting that one plugin's migration changes with `SET` no longer stays for the plugins migrated after it.

A plugin's write whose commit fails, on a deferred constraint for example, is an error now. It was reported as stored.

The series navigation and the book outline read long series and books a page at a time, so one of any length is shown whole.

The database role of a new Compose volume and of CI has a `temp_file_limit` of 4 GB, and the AWS parameter group sets the same.
