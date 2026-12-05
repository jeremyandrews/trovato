`trovato import` runs inside the running server now. When a server is serving
the site, the command stores the file in the site's file storage as a private
upload, queues an import job (the new `import_job` table), and waits; the
server streams the upload line by line and runs the same import, in one
transaction, in the job's tenant scope, with the plugins, templates and pools
it already holds, then removes the upload. The command prints the same result
lines as before and exits nonzero when a line fails. With no server running it
imports in its own process, as before, and says so; `--in-process` forces that
path, and `--blog <machine_name>` imports into one blog of a hosted network.

The root cause was a second process paying the startup floor again. Every
`trovato` process that loads the application (the server, and an import in
process) holds about 110 to 120 MiB resident before it reads a line, and
almost none of it is the import's: on the release binary the floor is
mostly allocator pages the startup's plugin compilation and template parsing
freed but kept (about 50 MB), the live heap of the loaded registries and
templates (17 to 20 MB), the binary's text (23 to 29 MB) and thread stacks; the
compiled WebAssembly code of the nine enabled plugins is about 1.4 MB. An import
run beside a server paid all of that a second time in the same container. As a
job the import adds only its per record memory, the id set of about 40 to 75
bytes a record, to a server that already paid the floor once.

A server runs one import at a time, and a site has one running import across
every server; further jobs wait, queued, until the job before them has
finished, its work after the commit included. A command interrupted while the
server runs its job leaves the job and its upload to the server, and an upload
whose removal failed is removed by the server's next pass. The job is marked succeeded inside the
import's own transaction, so the two commit together. A job whose server stops
while it runs is rolled back with that server's connection, marked failed when
next seen, and never run again by itself. Servers announce themselves with a
shared advisory lock in the site's database, so a command never hands its file
to a server of another database.

The importer now reads and writes only the rows of the site it runs for: an
item, revision, comment, tile or file record, or a delete of any kind, naming
an id another blog holds fails with "belongs to another site" instead of
changing or deleting that blog's row (an alias delete used to remove another
blog's alias), and an import in process runs in the network site's scope as a
job does. A `file` path or `tile` machine name another blog holds is refused
before its bytes are read and without naming that blog's id. New rows are
stored with the run's tenant, and `user` records are refused in a run
for one blog, since accounts are the network's. On a single site nothing
changes. `import_job` is a protected table no plugin may name, and no gather
may read it, and the file routes refuse an upload's working name.
