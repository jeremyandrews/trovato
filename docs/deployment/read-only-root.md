# Running with a read only root filesystem

The server writes to two places: the uploads directory (when files are stored
locally) and the Pagefind search index, which it builds in a directory beside
its output directory. By default both sit under the working directory.

`DATA_DIR` moves both under one directory. When it is set, `UPLOADS_DIR`
defaults to `$DATA_DIR/uploads` and `PAGEFIND_OUTPUT_DIR` to
`$DATA_DIR/pagefind`; an explicit `UPLOADS_DIR` or `PAGEFIND_OUTPUT_DIR` still
wins. When `DATA_DIR` is unset every default is what it has always been.

To run a container with a read only root, mount a volume for the data and a
tmpfs for `/tmp`. The server runs as user 10001, and a new volume on `/data` is
that user's:

```sh
docker run --read-only --tmpfs /tmp \
  -v trovato-data:/data -e DATA_DIR=/data \
  -e DATABASE_URL=... -e REDIS_URL=... trovato
```

At startup the server checks that each directory it writes exists or can be
created and is writable, and logs one warning per failure naming the setting
to change (`UPLOADS_DIR` or `PAGEFIND_OUTPUT_DIR`). It refuses to start when it cannot
write the uploads, or when a search index already there, or the directory above it, belongs to another
user. A
volume that an image running as root wrote is
[handed over once](container-user.md#handing-over-a-volume).
