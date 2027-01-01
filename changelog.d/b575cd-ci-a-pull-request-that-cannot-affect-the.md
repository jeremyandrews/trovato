A pull request that cannot affect the administration skips its accessibility
checks. They opened every admin page on two runners, about 25 minutes of job
time, for a change to a test, a changelog fragment, a deployment file or the
advisory pin alike. Now they are skipped when every changed file is on a list of
paths proven unable to reach them; any other path, and a list of files nobody can
read, runs them as before. The job `Admin accessibility` still reports, and
passes on a skip only when the rule said so and the kernel was built. `main` and
the nightly run check everything. `docs/testing-ci.md` has the list and the
evidence for each entry.
