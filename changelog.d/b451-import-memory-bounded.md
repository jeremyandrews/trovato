`trovato import` no longer fails a large file a minute in with "content type
'page' does not exist". The root cause was the content type registry: its copy
of each type expires after `CACHE_TTL_CONTENT_TYPES` (60 seconds by default),
and the import asked the cache alone, so from the moment a type's entry expired
until the background reload put it back, every item of that type was refused
and the whole import rolled back. The import now reads the type from the
database when the cache has none.

The import's memory was measured at two file sizes and stays flat as the file
grows: 5,000 and 50,000 records peak within three MiB of each other, and within
five MiB of an empty file, at about 165 MiB of resident memory, which is what
loading the plugins and templates costs any `trovato` command. What grows with the file
is the id set that refuses a delete and a create of the same id, 40 to 75
bytes a record (about 2 MiB for 50,000 records), and for each account a
`user` record creates or changes, the security event written at commit, a few
hundred bytes. `docs/design/import.md` gains a "Memory"
section with the numbers, and `scripts/import-memory.sh` with the synthetic
file generator in `crates/kernel/examples/import_fixture.rs` repeats the
measurement.
