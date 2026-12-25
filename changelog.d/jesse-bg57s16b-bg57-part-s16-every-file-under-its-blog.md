On a hosted network every file a blog writes now lives under the blog's own
prefix in the file store, and a file placed for one blog no longer answers on
another blog's host. Before, an import's `file` record was stored at whatever
path the record named, image derivatives went to one `styles/` tree shared by
every site, a config export dropped each file's storage URI so a reimport made
new paths, and with `SERVE_UNMANAGED_FILES` on any stored path with no row
answered on every host.

A blog's `file` record is now read from and stored at `{blog}/{path}` and keeps
`/files/{path}` as its address in a new column, `file_managed.public_path`, so
the content that names it still works and two blogs may each serve
`/files/kt/logo.png` from their own bytes. Serving finds a file by storage key
or by public path within the request's site in the one statement it ran before.
Derivatives of a blog's files are written under `{blog}/styles/`. `trovato
config export --site` writes each file's URI and public path, and `config
import --site` keeps them for a file it creates, under the importing blog's
prefix. A path with no `file_managed` row is served on `NETWORK_HOST` only; a
blog's host serves only its own registered files. A single site install is
unchanged.

Upgrading: the migration adds a nullable column and a unique index built
concurrently. Existing files outside a blog's prefix (the `kt/...` files a
hosted import placed) stay where they are and keep serving until S17's
`trovato files relocate --site` moves them. Existing derivatives are not moved;
each is made again at its new key the next time it is asked for, and the old
copy is removed with its original.
