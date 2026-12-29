A pull request checks two themes and runs the integration tests once. Any kernel
change ran the Theme accessibility checks on all eight themes and every
integration test twice, about 190 job minutes of each run on runners that every
open pull request shares. Now a pull request that could change a theme checks
`trovato_rs` and `pietra`, chosen because they catch what recent runs caught,
and every theme it changes; one that changes the checks themselves still checks
every theme. The second pass, which finds a test that cannot run again on a used
database, runs on a pull request only when the shared test fixture or the CI
changes. `main` still checks every theme and runs the tests twice, so a break in
a theme the pull request did not check, or in a test's second run, can show
there first.

The time budgets keep their limits. A shard that ran once is measured with its one
pass counted twice, and a target over a budget runs again so that one slow run
fails nobody. `AGENTS.md` and `CONTRIBUTING.md` now ask for one push of gathered
fixes, since each push cancels the running CI and starts another. See
`docs/testing-ci.md`.
