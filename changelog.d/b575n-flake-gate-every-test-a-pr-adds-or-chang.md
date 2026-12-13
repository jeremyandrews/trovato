A new required CI check, the flake gate, runs every test a pull request adds
or changes 20 times before it can merge: two processes at once on one
database, Redis and temporary directory, each beside the rest of its test file
(when that file is light enough to repeat), at the runner's full parallelism
and in a shuffled order with a printed seed. A selection of more than 40 tests
runs a printed sample of 40 twenty times and the rest five; an `#[ignore]`
test, which CI never runs, is named and not run. A
changed helper or fixture brings in every test of the file that uses it. One
failure fails the job and prints the test, the run, the seed and the command
that repeats it. A pull request that changes no test passes it in seconds.
Locally it is `./scripts/flake-gate.sh`, and the last step of
`./scripts/pre-commit-check.sh --full`.

Thirteen flaky tests were fixed in the four days before it (B575a to B575m),
and every one had passed once on its author's machine and merged. Their four
causes (shared rows, a fixed temporary path, wall clock assertions, a skip
where CI lacked pgvector) are now rules in docs/testing-ci.md, "Tests that
never flake", with a pointer in AGENTS.md. A new lint, `./scripts/flake-lint.sh`,
run in the same job and in the local gate, fails a test that skips when a
service is missing without a switch that makes CI fail instead, and a fixed
path under the system temporary directory. The test fixture gains
`common::owned_name`, a key no other test will use, for rows a test owns, and
`common::hold_across_processes`, a database lock for a test that must change
site wide state, which a file level mutex cannot hold against a second
process.
