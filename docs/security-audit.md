# Security Dependency Audit Policy

## Automated Scanning

`cargo audit` runs in two places, against the same lockfile and the same
suppression list. What differs is which copy of the
[RustSec Advisory Database](https://rustsec.org/) each one reads.

| Job | Runs on | Advisory database | What a failure means |
|---|---|---|---|
| `Security Audit`, in `.github/workflows/ci.yml` | every pull request and push to `main` | the commit pinned in `.cargo/advisory-db-pin`, fetching disabled | this branch has a vulnerable dependency |
| `Live Security Audit`, in `.github/workflows/security-audit.yml` | `main`, daily at 06:40 UTC, and on demand | fetched live | `main` has a vulnerable dependency, possibly published this morning |

Both are `scripts/security-audit.sh`, which is also how either one is reproduced
locally:

```sh
./scripts/security-audit.sh          # what a pull request runs
./scripts/security-audit.sh --live   # what the daily job runs
```

A third workflow, `Advisory Pin Bump` in `.github/workflows/advisory-pin-bump.yml`,
moves the pin the pull request audit reads; see below.

A red scheduled run reaches nobody, so a failure of the daily live audit, or of
the pin bump, opens the issue **Security audit: live advisories on main** naming
the advisory and the crate, or comments on the one already open rather than
filing a duplicate. A clean live audit, or a pin bump whose audit passes, closes
it, so no open issue means the last run was clean rather than that nobody
looked. Both workflows file it through `scripts/security-audit-issue.sh`, and
find it by its label, `security-audit`; when two runs race and both file one, the
run that finds two keeps the oldest and closes the rest as duplicates.

## The pinned advisory database

`cargo audit` fetches the advisory database before it scans, so a bare run
answers a question that changes under it: not "does this branch have a vulnerable
dependency" but "does it have one as of whenever the job happened to start". Every
open branch went red the morning an advisory landed against a crate none of them
had touched, and the only cure was to rebase and burn another full CI cycle. A red
audit had stopped saying anything about the branch it was attached to.

So a pull request audits against one commit of the database, recorded in
`.cargo/advisory-db-pin`, with fetching disabled. A branch then fails only for an
advisory that already existed when the pin was set, which is a real finding about
its own dependencies, and the same commit audited twice gives the same answer.

**The pin is a floor, and it moves every day.** Every advisory published after
the pin is invisible to every pull request. The pin used to be moved by hand, in a
reviewed pull request, and nobody moved it: it went nine days stale and eight
advisories reached `main` while every pull request stayed green. Now it moves
without a human.

### The daily pin bump

`.github/workflows/advisory-pin-bump.yml` runs daily at 06:10 UTC, and on demand:

1. It reads the advisory database head with
   `git ls-remote https://github.com/rustsec/advisory-db.git HEAD`. When the pin is
   already there, it stops.
2. It writes the head and the date into `.cargo/advisory-db-pin`
   (`scripts/advisory-pin-set.sh`) and runs `./scripts/security-audit.sh`
   against it: exactly the audit every pull request will run at the new pin.
3. It pushes the change to the branch `automation/advisory-db-pin` and opens a
   pull request, or updates the one already open from an earlier day; there is
   never a second one.
4. **The audit passes:** auto merge (squash) is enabled on the pull request, at
   the commit the run audited only, so it merges itself once its required checks
   are green, and the advisory issue, if open, is closed.
5. **The audit fails:** auto merge is turned off and confirmed off before the
   failing pin is pushed, the pull request stays open and red with the audit
   output in its body, the advisory issue is opened or updated (even when
   publishing the pull request failed), and the run fails. An audit that failed
   without naming a vulnerability, such as a database it could not fetch, is
   reported as a broken audit, not as a vulnerable dependency. When it is the
   installed `cargo-audit` that cannot read the database, the run says to move
   the pinned action that installs it
   ([RELEASING.md](RELEASING.md#moving-an-actions-pin)).

The pull request is `scripts/advisory-pin-pr.sh`, which touches only a pull
request from this repository's own branch, never a fork's of the same name.

The pull request, its pushes, the merge and the issue all use a token minted for
the `trovato-pin-bump` GitHub App, from the repository secrets `PIN_BUMP_APP_ID`
and `PIN_BUMP_APP_PRIVATE_KEY`. A pull request opened with the workflow's own
`GITHUB_TOKEN` would not trigger the required checks, and could never merge.

**The backstop.** If the bump itself breaks, `scripts/security-audit.sh` fails, in
CI and locally, on a pin more than 7 days old, with instructions, unless that pin
is still the advisory database head (a week in which RustSec published nothing
hides nothing). A bump that stops running turns every pull request red within a
week rather than leaving them quietly blind.

To see what the head reports locally, or to move the pin by hand:

```sh
./scripts/advisory-pin-set.sh   # the advisory database head, today
./scripts/security-audit.sh     # what the newer floor reports
```

**Never move the pin past a finding.** The bump merges only when the audit at the
new head passes. An advisory is answered by upgrading the dependency, or, when it
genuinely does not apply to how Trovato uses the crate, by suppressing it in
`.cargo/audit.toml` with a justification and a review date (see below). Once
either lands on `main`, the next day's bump passes and merges. Merging the bump
past a finding does neither: the finding stays live on `main`, and since every
pull request audits against the pin, every open branch turns red for an advisory
none of them caused, which is the very thing the pin exists to prevent. Until the
fix lands the bump stays open and red, the advisory issue stays open, and pull
requests stay green on the older floor.

## Response SLA

| Severity | Response Time | Action |
|----------|--------------|--------|
| Critical/High | 1 week | Update dependency or apply mitigation |
| Medium | 2 weeks | Update dependency or suppress with justification |
| Low | Next release cycle | Update or suppress |
| Unmaintained warning | Quarterly review | Evaluate alternatives |

## Advisory Suppression

When an advisory cannot be immediately resolved (no fix available, or the
vulnerability does not affect our usage), suppress it in `.cargo/audit.toml`
with:

1. The advisory ID (e.g., `RUSTSEC-YYYY-NNNN`)
2. A comment explaining why suppression is acceptable
3. A review date for re-evaluation

Example:

```toml
[advisories]
ignore = [
    # <crate> <issue> — why it does not affect Trovato, and what fixes it.
    # Review date: YYYY-MM-DD
    "RUSTSEC-YYYY-NNNN",
]
```

## Current Suppressions

None. The ignore list in `.cargo/audit.toml` is empty: the last entries
(RUSTSEC-2023-0071, -2026-0141, -2026-0194 and -2026-0195) were removed with
the sqlx 0.9.1 upgrade, once none of them matched a crate in `Cargo.lock`. Its
comments record why each advisory that used to be suppressed no longer is.

## Quarterly Review Process

Every quarter, review `.cargo/audit.toml` suppressions:

1. Check if fixes are now available for suppressed advisories
2. Update dependencies where possible
3. Remove suppressions for resolved advisories
4. Update review dates for advisories that remain suppressed

The advisory pin is not part of this review. It used to come due with it, on the
reasoning that the two were the same visit to the same question, and a 90 day
window let the pin go stale for weeks between visits. It now moves daily, by the
pin bump above, and the review only checks that it does: the date in
`.cargo/advisory-db-pin` is within the last few days, and no issue titled
"Security audit: live advisories on main" has been left open.
