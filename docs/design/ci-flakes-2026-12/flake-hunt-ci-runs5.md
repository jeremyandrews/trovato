# Flake hunt in CI, 2026-12-10

B575a. The *Flake hunt* job of run 48562368897 (https://github.com/jeremyandrews/trovato/actions/runs/48562368897), dispatched on this branch at ec5075a0 with `runs=5`: each shard's two passes, five times, on a fresh database and an emptied Redis. The tables are the job artifacts `flake-hunt-shard-1` to `4`, as written.

## Shard 1

5 run(s) of shard(s) 1, two passes each on one database, as CI runs them; 63 minutes, ec5075a.

No test failed.

## Shard 2

5 run(s) of shard(s) 2, two passes each on one database, as CI runs them; 62 minutes, ec5075a.

No test failed.

## Shard 3

5 run(s) of shard(s) 3, two passes each on one database, as CI runs them; 73 minutes, ec5075a.

No test failed.

## Shard 4

5 run(s) of shard(s) 4, two passes each on one database, as CI runs them; 62 minutes, ec5075a.

| Test | Failed runs | Pass 1 | Pass 2 | First line of each distinct failure |
| --- | --- | --- | --- | --- |
| contact_form_test the_form_tells_a_public_visitor_only_when_the_site_cannot_send_mail | 1 of 5 | 1 | 0 | assertion `left == right` failed |
