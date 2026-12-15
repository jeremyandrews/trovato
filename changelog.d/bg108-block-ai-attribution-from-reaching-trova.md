Attribution lines from an AI tool are kept out of commits and pull requests.
Three squash merges carried session trailers and vendor co-author lines into
`main`, because GitHub's default squash message joined the branch's commit
messages; those commits stay. `.claude/settings.json` turns the tool's own
attribution off, a `commit-msg` hook in `.githooks/` strips such lines, the
required Attribution check refuses a pull request whose title, body or commits
carry them (and audits each push to `main`), and squash merges take the pull
request's title and body. What counts is `.config/attribution-patterns.txt`,
read by `scripts/attribution-check.sh`.
