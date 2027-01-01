# Releasing

How a Trovato release is cut. Reconstructed from `v0.101.0` and the `Trovato
0.102.0` sweep commit, and written down so the next one is not reverse
engineered again.

Three artifacts have to agree, because three different consumers read them
independently:

| Artifact | Who reads it |
|---|---|
| the git tag | a docs importer fetching `raw.githubusercontent.com` content at the tag |
| the container image with the same version | compose files that pull it by tag, and ledgers that record its digest |
| the commit the tag points at | sites pinning `trovato-sdk` to it in `Cargo.toml` |

A release where any two of those disagree is worse than no release: each
consumer is separately convinced it has the right thing.

## 1. The version sweep

Trovato has one version number and everything carries it. Move every place
[design/version-map.md](design/version-map.md) lists, in **one commit**, titled
`Trovato X.Y.Z`. That file is the checklist; do not work from memory, and note
that item 10 fails the suite rather than merely reading wrong.

Minor or patch is decided by what shipped, not by how large the diff is. New
public context variables that a theme can come to depend on are a minor bump,
because a theme written against them will not work on the previous release.

The sweep commit lands before the changes it versions, or after them. Either
works. What matters is that the tag goes on a commit where the declared version,
the changelog section and the code all say the same thing.

**Fold the upgrade notes first.** Each pull request writes its note for operators
to a file of its own in `upgrading.d/`, so two open branches never conflict over
the top of `UPGRADING.md`. Before `scripts/sync-version.sh` runs:

```sh
scripts/upgrading-fold.sh --dry-run    # read what would be written
scripts/upgrading-fold.sh              # write it, and empty upgrading.d/
```

The fold puts the notes above the newest entry, the newest first, and deletes
their files. Commit both together. It does not group entries under the release's
heading: that is still written by hand, once they are in the file. With no notes
it exits 0 having changed nothing.

`scripts/sync-version.sh` also writes the releases before this one, from the
tags, into the binary and the image's labels, so run `git fetch --tags` first. A
site upgrades only from the newest of them while its servers run
([UPGRADING.md](../UPGRADING.md#skipping-releases)). So never tag a patch of an
older line once a later release is out: that release would refuse its sites.

**A release that fixes a security hole is a rollback floor.** Put the line
`Rollback floor: yes`, alone, in its upgrade note and run
`scripts/sync-version.sh` again: servers older than it then refuse to serve once
it has migrated the schema.

**Upgrade notes are short.** A note says only what an operator
must do by hand, as commands, in a few lines, or "Nothing to do". Work a
migration can do belongs in the migration, never in the notes. No migration
released in a major version is deleted or edited within it, so a stopped site can
take every release of the major at once.

## 2. The changelog section

Every entry names a root cause, not a symptom. The section heading is
`## vX.Y.Z — YYYY-MM-DD`, and the date is the day it is tagged.

Entries no longer accumulate under `## Unreleased` as work merges. Each pull
request writes its own entry to `changelog.d/<branch-name>.md`, so two open
branches never conflict over the same lines of this file. The release is what
collects them:

```sh
scripts/changelog-fold.sh --dry-run          # read what would be written
scripts/changelog-fold.sh --version X.Y.Z    # write it, and empty changelog.d/
```

The fold appends the fragments to that version's section, in a deterministic
order, deletes the fragments it folded, and leaves `changelog.d/` holding nothing
but its README. Commit the folded entries and the deleted fragments together;
that is the sweep commit unless the sweep has already landed. On an empty
`changelog.d/` it exits 0 having changed nothing, so a release script can call it
without checking first.

The release branch therefore adds no fragment of its own, and
`scripts/changelog-check.sh` recognises it as a release fold rather than failing
it: fragments deleted, `changelog.d/` left holding only its README, and a new
`## vX.Y.Z` heading for the version `Cargo.toml` declares.

Entries written under `## Unreleased` before fragments existed are still sitting
there, and they release the way they always did: move them into the version's
section by hand. If the sweep commit already opened that section, fold
`Unreleased` into it rather than opening a second one, and restamp the date to
the day of the tag.

## 3. The gates

Run these on the exact commit that will be tagged. Nothing else is worth
gating: a green run on a commit that will not be tagged proves nothing about the
one that will.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --all -- --test-threads=1     # needs Postgres and Redis
scripts/security-audit.sh --live        # live fetch: a release gates on today
git fetch --tags && scripts/sync-version.sh && git diff --exit-code   # knows every earlier tag
scripts/semver-check.sh                 # the SDK against the newest v* tag, as CI runs it
```

CI must also have finished green on that exact commit, not on a later one. A
commit on `main` may have no run of its own: when a newer commit is pushed while
its run waits, GitHub drops the run and shows it as cancelled
([testing-ci.md](testing-ci.md#what-a-new-push-cancels)). Look first, and
dispatch CI on the commit if no line reads `completed success`. The command
leaves out the nightly run, which runs none of the tests a release needs:

```sh
sha=$(git rev-parse HEAD)
gh run list --workflow=ci.yml --commit "$sha" \
  --json databaseId,event,status,conclusion \
  --jq '.[] | select(.event == "push" or .event == "workflow_dispatch") | "\(.databaseId) \(.event) \(.status) \(.conclusion)"'
# Only if it has no green run:
git push origin "$sha:refs/heads/ci-$sha"
gh workflow run ci.yml --ref "ci-$sha" -f runs=0
git push origin --delete "ci-$sha"        # once that run has ended
```

CI runs the suite in six shards against a database each, so **CI green does
not imply `cargo test --all` green**: two tests that contend for one fixture can
land in different shards and never meet. Run the whole suite locally before
tagging.

`scripts/semver-check.sh` is the one that matters most. The plugin contract is
frozen: a kernel change must not move the SDK's public surface, and within a
minor this check is the proof rather than the claim. It is the command CI's `SDK Semver Gate` job
runs, with the same baseline (the newest `v*` tag reachable from the commit),
the same two packages (`trovato-sdk` and `trovato-sdk-macros`) and the same
pinned nightly toolchain; it needs `cargo install cargo-semver-checks --locked`,
and `scripts/semver-check.sh --baseline-rev v0.105.0` compares against an older
release. Across a 0.x minor bump (0.106.0 to 0.107.0) the tool treats the bump
as major and skips its checks, so it passes whatever changed and proves
nothing; for such a release the frozen contract is held by `#[non_exhaustive]`
on the SDK's types and by review, so read the SDK's diff since the last tag
(`git diff v<last>.. -- crates/plugin-sdk crates/plugin-sdk-macros crates/wit`)
before tagging.

## 4. The tag

Annotated, named `vX.Y.Z`, message `Trovato X.Y.Z`:

<!-- version:begin -->
```sh
git tag -a v0.108.0 -m "Trovato 0.108.0"
git push origin v0.108.0
```
<!-- version:end -->

**Only an administrator of the repository can push it.** The tag ruleset
`Release tags` (Settings, Rules, Rulesets) lets nobody else create, move or
delete a `v*` tag, a workflow's own token included, because a pushed tag
publishes a release with no further approval. Anyone else is refused with
`Cannot create ref due to creations being restricted`. To read the rule, and
whether your login can pass it:

```sh
id=$(gh api repos/jeremyandrews/trovato/rulesets --jq '.[] | select(.name == "Release tags") | .id')
gh api "repos/jeremyandrews/trovato/rulesets/$id" --jq '{enforcement, conditions, rules, bypass_actors, current_user_can_bypass}'
```

`.github/workflows/docker-publish.yml` runs on `refs/tags/v*` and publishes
`ghcr.io/jeremyandrews/trovato` at `X.Y.Z`, `X.Y` and `latest`, built for amd64
and arm64. Both platforms build on every run, nightly and release alike, each on
a native runner.

Until a `vX.Y.*` tag exists, a push to `main` publishes `X.Y.0-nightly.N`,
`nightly` and `nightly-<sha>`, where `N` counts commits since the previous
release tag. A SemVer prerelease sorts below its release, so for a minor or a
major release no nightly outranks the tag, whichever order the merge and the
tag push happen in. A patch release has no such guarantee: once `vX.Y.0` exists,
nightlies are numbered `X.Y.<patch + commits since that tag>`, and one can take
or pass `X.Y.1` before its tag is pushed (see
[design/Versioning.md](design/Versioning.md#docker-images)).

That workflow carries `paths-ignore: ['**/*.md']`, which does **not** apply to a
tag push: GitHub evaluates path filters for branch pushes only. Measured at
v0.102.0, whose release commit changed `CHANGELOG.md` and nothing else: the push
to `main` was correctly filtered out, and the push of the tag pointing at that
same commit built and published. A markdown-only release commit is therefore
fine, and does not need an empty commit padded onto it.

Confirm the run started anyway, and dispatch it against the tag if it somehow
did not:

```sh
gh run list --workflow=docker-publish.yml --limit 3
gh workflow run docker-publish.yml --ref vX.Y.Z   # only if it did not fire
```

Budget roughly half an hour. The two legs build in parallel on native runners;
`main` runs in November 2026 took about twenty minutes from start to manifest.

## 5. The GitHub Release

**Every tag gets a Release.** It is not decoration: the kernel's update check
reads `releases/latest`, so a tag without a Release is a release no site learns
about. Paste that version's changelog section into the notes.

A security release's title leads with `[security]`, per
[CONTRIBUTING.md](../CONTRIBUTING.md). The prefix has to lead: a title that
merely mentions security is not a security release, or every note that says the
word becomes an emergency. `is_security_title` in
`crates/kernel/src/update_status.rs` is what reads it, and the admin dashboard
styles that banner as an alarm rather than a notice.

## 6. Verify from the consumer's side

The publishing side almost always looks fine. Check the side that breaks:

```sh
curl -fsSL https://raw.githubusercontent.com/jeremyandrews/trovato/vX.Y.Z/README.md | head -3
docker pull ghcr.io/jeremyandrews/trovato:X.Y.Z
docker buildx imagetools inspect ghcr.io/jeremyandrews/trovato:X.Y.Z   # note the digest
docker pull ghcr.io/jeremyandrews/trovato@sha256:<digest>
```

Then compile something against the tagged commit, which is what a site pinning
`trovato-sdk` actually does:

```sh
cargo new /tmp/sdk-pin-check && cd /tmp/sdk-pin-check
cargo add trovato-sdk --git https://github.com/jeremyandrews/trovato --rev <tagged-commit>
cargo check
```

Release notes end with the three values a consuming site needs verbatim: the
tag, the image's `sha256` digest, and the tagged commit hash.

## Moving an action's pin

A workflow that can publish or write runs every outside action at a full commit
SHA, with the version in a comment, so a tag moved upstream cannot change what
publishes a release. Today those are `docker-publish.yml`, `ci-image-mirror.yml`,
`advisory-pin-bump.yml` and `refresh-weights.yml`, and
`scripts/ci-check-pinned-actions.sh` fails CI on one that is not pinned. Every
other workflow keeps its movable references.

Nothing moves the pins by itself. Move one pin at a time, to a newer release of
the major version its comment names: two workflows may pin different majors of one
action on purpose, and a new major is a change of its own. Ask for the commit
that release names, here `actions/checkout` at `v4.4.0`:

```sh
git ls-remote https://github.com/actions/checkout 'refs/tags/v4.4.0' 'refs/tags/v4.4.0^{}'
```

One line is the commit. With two, the tag is annotated: take the line that ends
in `^{}`, since the other is the tag itself. For `dtolnay/rust-toolchain`, which
is followed by branch, ask for `refs/heads/master` and write `master` and the
commit's date in the comment. Read what changed between the two commits
(`https://github.com/<owner>/<repo>/compare/<old>...<new>`), then replace the old
SHA and its comment wherever that SHA stands, and nowhere else. Searching for the
old SHA, not for the action's name, leaves the other majors and the workflows with
movable references alone:

```sh
grep -n '<old SHA>' .github/workflows/*.yml    # the lines to change
./scripts/ci-check-pinned-actions.sh
```

The `taiki-e/install-action` pin in `advisory-pin-bump.yml` also fixes the version
of `cargo-audit` that run installs. When the advisory database moves to a format
that version cannot read, the run fails, says so on the run, in its pull request
and in the advisory issue, and nothing merges: move that pin to the newest
release (`gh release view --repo taiki-e/install-action --json tagName`).
