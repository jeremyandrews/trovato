CI runs less on pull requests and keeps no backlog on `main`. Coverage and the
Theme accessibility checks, about half of a full run's 552 job minutes, ran on
every pull request whatever it changed. A small job now reads the changed files
and decides once: Coverage runs when something that can break the Coverage job
itself changes, and the theme checks are skipped only when every changed file is
on a short list of paths proven unable to change a theme. Both still run in
full on `main`, and every test still runs on every pull request.

Pushes to `main` now share one queue place: the CI run that is going finishes,
the newest commit waits, and a run that was waiting in between is dropped. Each
merge used to add a full run. A commit whose run was dropped can still be given
one by dispatching CI on it, which a release needs before its tag. See
`docs/testing-ci.md`.
