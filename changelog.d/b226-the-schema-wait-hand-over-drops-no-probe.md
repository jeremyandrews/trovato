A probe that reached `serve` while it handed its socket from the schema wait
server to the full server (`MIGRATE_ON_START=false`) could get no answer at
all. The hand over stopped the probe server with axum's graceful shutdown, and
that closes a connection the server has accepted but not yet read a request
from instead of answering it. Only connections still in the socket's backlog
waited for the full server, as the code said; one accepted a moment earlier was
dropped. This is the likely cause of the occasional `liveness during the
hand-over` failure of
`serve_waits_for_pending_migrations_without_changing_the_schema` in CI.

The waiting server now runs its own accept loop. When the hand over starts it
accepts nothing more, so new connections wait in the backlog, and the socket
goes to the full server as soon as the loop has stopped, without waiting for
the connections the waiting server already has. Each of those is answered
once, with `Connection: close`, whenever its request arrives, alongside the
full server. A kept alive connection sitting idle between requests is closed at
once. Two seconds after the hand over starts, a client that holds a half sent
request, or never sends one, is closed, so nothing waits on it. A waiting
server dropped without a hand over now closes its connections and releases
the port, as it did before.
