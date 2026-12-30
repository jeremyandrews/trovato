### Flake hunt

5 run(s) of shard(s) 2, two passes each on one database, as CI runs them; 111 minutes, 21fb63a.

| Test | Failed runs | Pass 1 | Pass 2 | First line of each distinct failure |
| --- | --- | --- | --- | --- |
| migrated_db_test parent_panic_cleans_up_leftovers | 1 of 5 | 1 | 0 | parent assertion failed<br>called `Result::unwrap()` on an `Err` value: Database(PgDatabaseError { severity: Error, code: "42501", message: "permission denied to terminate process", detail: Some("Only roles with privileges of t...<br>assertion `left == right` failed |
