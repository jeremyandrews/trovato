CI compiles the test binaries once, in a *Build tests* job, and the Test
shards that run them compile nothing.

Until now every Test shard built its own share of the integration targets,
and three of the four also built the library unit tests, the binary targets'
unit tests or the doc tests: five to ten minutes of each shard's 17 to 27.
*Build tests* now builds the WASM plugins and every integration target once
(the kernel's ~400 targets as four bundles, `scripts/ci-test-shard.sh` with
`PREBUILD`) and hands them to the shards as one artifact; each shard unpacks
it and runs its share from those binaries (`PREBUILT`), with the two passes
on one database, the fixture guards and the time budgets as before. The unit
tests and the doc tests run in jobs of their own beside the build. The shard
count is one value, the Test job's matrix in `ci.yml`, which the partition,
the job names and the budgets job read. `scripts/ci-test-shard.sh` still builds and runs
a shard by itself when neither variable is set, which is what a local run
does.
