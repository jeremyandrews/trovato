A probe that reached `serve` while it handed its socket from the schema wait
server to the full server (`MIGRATE_ON_START=false`) could get no answer at
all. The hand over stopped the probe server with axum's graceful shutdown, and
that closes a connection the server has accepted but not yet read a request
from instead of answering it. Only connections still in the socket's backlog
waited for the full server, as the code said; one accepted a moment earlier was
dropped, which is what made
`serve_waits_for_pending_migrations_without_changing_the_schema` fail now and
then in CI.

The waiting server now runs its own accept loop. When the hand over starts it
accepts nothing more, so new connections wait in the backlog for the full
server, and every connection it has already accepted is answered once, with
`Connection: close`, whenever its request arrives. A kept alive connection
sitting idle between requests is closed at once. The 2 second bound stays: a
client that holds a half sent request, or never sends one, is closed when it
runs out, so the hand over still never hangs.
