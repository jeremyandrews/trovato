**Behavior change:** on a blog's own host, a plugin's structured database
calls over the tables that hold blog rows now answer for that blog instead of
being refused. A `select` reads only the blog's rows (and the network's, where
a `NULL` `tenant_id` is the network's, as for group types and gathers); an
insert stores the blog whatever `tenant_id` the plugin sent; an update or
delete reaches the blog's rows only and may not set `tenant_id`; an upsert's
conflict is the blog's row of the key. `batch` and `insert-many` follow the
same rule, since every call is built by the same statement builders. Off a
blog's host nothing changes. `item_unique` and `item_reference` stay the
kernel's alone, and raw SQL is not rewritten: it is still refused on a blog's
host over the kernel's per blog tables until raw SQL is scoped (BG54b). A
structured write to a table whose rows take their item's blog (`book_page`,
`item_translation`, `editing_lock`, `doc_ingest_status`) that names an item
the blog does not hold is refused (`-60`).

A new optional manifest key, `[capabilities] blog_tables`, lists a plugin's
own tables whose rows each belong to one blog. After the plugin's migrations
the kernel gives each a `tenant_id` (the network's by default, so a single
site is unchanged), an index on it, and every unique key led by it, so two
blogs may hold a row of one key; structured calls over it are then scoped as
above, a gather or a plugin's `query.run` over it lists the blog's rows on
its host, and raw SQL naming it is refused on a blog's host (except over the
four tables above, as before). A table is declared in lowercase. `trovato_book`,
`trovato_content_translation`, `trovato_content_locking` and
`trovato_doc_ingest` declare their item tables. An operator moves the
network's rows of a plugin assigned to one blog onto that blog with
`trovato plugin blog-tables <plugin> --assign <blog>` (`--dry-run` counts),
allowed when the operator's own rows enable the plugin on that blog alone;
it counts only the rows that land on the blog.

A text value compared with or stored into a column that is not text, a
`uuid` id say, is now cast to the column's type in a structured call; before,
the statement failed, which is why `trovato_spam`'s verdict never reached a
comment. `trovato_book` reads its outline with structured calls where its raw
joins are refused, so it works on a blog's host. See "Plugin storage per
blog" in `docs/design/hosted-tenancy.md`.
