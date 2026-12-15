No line crediting an AI tool reaches `main` any more, whoever writes the commit.
Three squash merges carried session trailers and vendor co-author lines into
`main` because GitHub's default squash message joins the branch's commit
messages; those commits stay, and four layers now stop the next one, each on its
own. `.claude/settings.json` turns the tool's commit text, pull request text and
session link off for every session in the repository. A `commit-msg` hook in
`.githooks/` deletes such lines as a commit is written, and sessions turn it on
at start. The Attribution check, required for merge, fails a pull request whose
title, body or commits carry one or name the tool as author or committer, runs
again when the body is edited, and audits each push to `main`. And a squash merge
now takes its message from the pull request's title and body. What counts as
attribution is one file, `.config/attribution-patterns.txt`, read by one script,
`scripts/attribution-check.sh`; it keys on trailers, the vendor's addresses and
session links and the footer phrase, never on the bare names, which this
repository's AI provider uses.
