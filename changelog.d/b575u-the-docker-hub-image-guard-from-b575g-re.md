The Docker Hub image guard is a Rust tool now, and CI refuses new Python
files. The guard B575g added, `scripts/ci-check-image-registries.py`, is
replaced by `ci-check-image-registries` in a new, unshipped crate,
`crates/ci-tools`, which finds exactly what the script found: the same rules,
the same allowlist with its reasons and the same messages, checked against
the script line for line over the whole repository before it was deleted. The
Format job and `scripts/pre-commit-check.sh` run it with `cargo run`, and its
cases run both as the crate's unit tests and through the binary in
`scripts/ci-scripts-test.sh`. A second binary in the crate,
`ci-check-no-new-python`, runs next to it and fails when a tracked `*.py` file
is not on its allowlist of the Python files that predate the rule, so new
code is written in a compiled, typed language whose compiler checks it
before it runs.
Both escape the text of their error annotations the way the runner reads
workflow commands, so a file name holding a newline cannot start a command
of its own.
