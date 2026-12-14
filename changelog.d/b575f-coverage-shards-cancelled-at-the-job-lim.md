The Coverage job's step now runs under a watchdog (`scripts/ci-watchdog.sh`)
that logs when each test target starts and ends, a heartbeat each minute with
the runner's memory, swap, load and disk, and a dump of what still runs as
the job nears its limit.
