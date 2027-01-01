A pull request no longer runs two CI jobs that could seldom tell it anything. The
Pagefind Harness, which proves the search index against Pagefind's own, runs only
when search code or what the job runs on changes, or when the flake gate selects
one of its tests. The separate release build of the kernel runs on `main` alone; a
pull request that changes a Rust file naming `debug_assertions` now builds the
release image instead, so code that differs by profile is still compiled for
release before it merges. Together they took about 30 runner minutes on every pull
request, and neither had failed in the 600 newest runs. `main` runs both in full,
so a kernel change that breaks the harness, or an error only a release build brings
out, can show there first. `docs/testing-ci.md` has the list.
