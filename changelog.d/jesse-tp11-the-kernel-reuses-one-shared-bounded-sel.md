The kernel now keeps one shared Redis connection per server and reuses it for every
cache read, rate limit check, session index update, cache generation bump and the
rest, where each of those used to open a new connection and drop it after one or two
commands.

On a busy server that meant thousands of connections a second: a load test against a
site of ten thousand items logged tens of thousands of Redis connection failures and
once died of ephemeral port exhaustion. Among the failures were the cache generation
bumps sent after a save. A bump that failed to connect was owed and retried, but until
it was retried other servers kept serving the old cached value until its TTL. With one
connection that is reused, a save's bump goes out over a connection that already
exists. A connection that breaks is replaced by the next command that finds it broken,
so a Redis that goes away and returns is picked up without a restart. Every command
keeps the five second connect and response timeouts it had.
