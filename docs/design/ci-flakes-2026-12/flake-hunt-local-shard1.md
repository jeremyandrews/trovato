### Flake hunt

3 run(s) of shard(s) 1, two passes each on one database, as CI runs them; 36 minutes, 0990047f.

No test failed.

Run on the Mac Studio, 2026-12-10, against private `postgres:16` (default 100 connections) and `redis:7` containers, with `scripts/ci-flake-hunt.sh --runs 3 --shard 1 --out /tmp/b575a-hunt.md`. Each pass's seconds:

- run 1/3, shard 1, pass 1: ok in 586 s
- run 1/3, shard 1, pass 2: ok in 301 s
- run 2/3, shard 1, pass 1: ok in 312 s
- run 2/3, shard 1, pass 2: ok in 301 s
- run 3/3, shard 1, pass 1: ok in 338 s
- run 3/3, shard 1, pass 2: ok in 321 s
