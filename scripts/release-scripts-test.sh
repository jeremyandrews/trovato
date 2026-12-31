#!/usr/bin/env bash
#
# Tests for the release gates: scripts/version-check.sh (the version is raised
# once per release), scripts/changelog-check.sh (a change carries a fragment,
# and a release fold is recognised as one), scripts/provenance-check.sh (a
# provenance comment names a release that has shipped or is next) and
# scripts/image-version.sh (the version Docker Publish tags an image with), and
# scripts/new-migration.sh and scripts/migration-version-check.sh (a kernel
# migration version is unique and sorts after the base's), and
# scripts/upgrading-fold.sh with what else reads upgrading.d/. Each
# case builds a throwaway git repository holding a copy of the scripts, a
# Cargo.toml, a CHANGELOG.md and a changelog.d/, so it needs no network, no
# database and no build; it runs in a second or two.
#
#   ./scripts/release-scripts-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

# expect <name> <0|1> <command...>: the command must exit 0 (0) or not (1).
expect() {
    local name=$1 want=$2 got
    shift 2
    if "$@" > "$WORK/out" 2>&1; then got=0; else got=1; fi
    if [ "$got" = "$want" ]; then pass "$name"; else
        fail "$name"
        sed 's/^/     /' "$WORK/out"
    fi
}

git_q() { git -c user.name=test -c user.email=test@example.invalid "$@" > /dev/null; }

set_version() {
    cat > Cargo.toml << EOF
[workspace]
members = []

[workspace.package]
# the one version
version = "$1"
edition = "2024"
EOF
}

# A repository with one release, v2.4.0, on `main`, and two queued fragments.
# Leaves the shell in it.
fixture() {
    local dir="$WORK/$1"
    rm -rf "$dir"
    mkdir -p "$dir/scripts" "$dir/changelog.d" "$dir/crates/k"
    cd "$dir"
    cp "$ROOT/scripts/version-check.sh" "$ROOT/scripts/changelog-check.sh" \
        "$ROOT/scripts/provenance-check.sh" "$ROOT/scripts/image-version.sh" scripts/
    git_q init -q -b main
    set_version 2.4.0
    printf '# Changelog\n\n## Unreleased\n\n## v2.4.0 — 2026-09-24\n\nOld.\n' > CHANGELOG.md
    echo "The queue." > changelog.d/README.md
    echo "fn a() {}" > crates/k/lib.rs
    git_q add -A
    git_q commit -q -m "Trovato 2.4.0"
    git_q tag -a v2.4.0 -m "Trovato 2.4.0"
    echo "An entry." > changelog.d/one.md
    echo "Another entry." > changelog.d/two.md
    echo "fn b() {}" >> crates/k/lib.rs
    git_q add -A
    git_q commit -q -m "two changes with their fragments"
}

# Commit whatever is in the tree on a new branch off the current HEAD.
on_branch() { git_q checkout -q -b "$1"; }
commit_all() { git_q add -A && git_q commit -q -m "$1"; }

# ── version-check.sh against the tag ─────────────────────────────────────────

fixture vtag
on_branch next
for case in "2.4.0 0" "2.4.1 0" "2.5.0 0" "3.0.0 0" "2.6.0 1" "2.5.1 1" \
    "2.3.0 1" "2.4.0-rc.1 1" "2.5.0-nightly.3 1" "2.5 1"; do
    read -r v want <<< "$case"
    set_version "$v"
    expect "version: $v over v2.4.0" "$want" ./scripts/version-check.sh
done
git_q checkout -q -- Cargo.toml

# ── version-check.sh against the base it merges into ─────────────────────────

fixture vbase
# main has already raised the version once, to 2.5.0.
set_version 2.5.0
commit_all "raise to 2.5.0"
on_branch second-raise
set_version 3.0.0
commit_all "a second raise"
expect "version: 3.0.0 over a base already at 2.5.0 fails" 1 ./scripts/version-check.sh main
expect "version: 3.0.0 is one step above the tag, so without a base it passes" 0 ./scripts/version-check.sh
git_q checkout -q main
on_branch keeps-it
echo "fn c() {}" >> crates/k/lib.rs
commit_all "a change that leaves the version alone"
expect "version: 2.5.0 over a base at 2.5.0 passes" 0 ./scripts/version-check.sh main
git_q checkout -q main
set_version 2.6.0
commit_all "main raised twice, as before the rule"
on_branch back-down
set_version 2.5.0
commit_all "set it back"
expect "version: lowering 2.6.0 to 2.5.0 passes" 0 ./scripts/version-check.sh main

fixture vfirst
on_branch first-raise
set_version 2.5.0
commit_all "the first change after the release"
expect "version: the first raise over a base at the tag passes" 0 ./scripts/version-check.sh main

# ── sync-version.sh: the releases before this one, and the rollback floors ───

fixture releases
(cd "$ROOT" && tar cf - scripts/sync-version.sh Dockerfile crates/kernel/src/release.rs plugins/trovato_blog/trovato_blog.info.toml \
    README.md CONTRIBUTING.md ROADMAP.md KNOWN-ISSUES.md SECURITY.md .github/ISSUE_TEMPLATE/config.yml docs/RELEASING.md docs/design/Versioning.md docs/design/version-map.md) | tar xf -
git_q tag v2.10.0
git_q tag v2.9.0
git_q tag v2.12.0       # a later release, tagged before this one is built
git_q tag v2.10.1-rc.1  # not a release
set_version 2.11.0
printf 'About `Rollback floor: yes`.\n\n## A fix\n\nRollback floor: yes\n\n## v2.10.0 — 2026-01-02\n\n## v2.9.0 — 2026-01-01\n\nRollback floor: yes\n' > UPGRADING.md
expect "sync: runs" 0 ./scripts/sync-version.sh
expect "sync: the releases before this one, in order" 0 grep -qF 'EARLIER_RELEASES: &[&str] = &["2.4.0", "2.9.0", "2.10.0"];' crates/kernel/src/release.rs
expect "sync: the floors, this release's own included" 0 grep -qF 'ROLLBACK_FLOORS: &[&str] = &["2.9.0", "2.11.0"];' crates/kernel/src/release.rs
expect "sync: the image's version" 0 grep -qxF 'LABEL io.trovato.version="2.11.0"' Dockerfile
expect "sync: the image's previous release" 0 grep -qxF 'LABEL io.trovato.previous-release="2.10.0"' Dockerfile
expect "sync: the image of a floor release says so" 0 grep -qxF 'LABEL io.trovato.rollback-floor="yes"' Dockerfile
printf '# Upgrading\n' > UPGRADING.md
expect "sync: runs again with no floor" 0 ./scripts/sync-version.sh
expect "sync: and lists none" 0 grep -qF 'ROLLBACK_FLOORS: &[&str] = &[];' crates/kernel/src/release.rs
expect "sync: nor does the image" 0 grep -qxF 'LABEL io.trovato.rollback-floor="no"' Dockerfile
# A floor named only in a note belongs to the release being built.
mkdir -p upgrading.d
printf 'A line like this makes one:\n\nRollback floor: yes\n' > upgrading.d/README.md
expect "sync: runs with a README that shows the line" 0 ./scripts/sync-version.sh
expect "sync: which is not a floor" 0 grep -qF 'ROLLBACK_FLOORS: &[&str] = &[];' crates/kernel/src/release.rs
printf '## A fix\n\nRollback floor: yes\n' > upgrading.d/202701020304-fix.md
printf '# Upgrading\n\n## v2.10.0 — 2026-01-02\n\n## v2.9.0 — 2026-01-01\n\nRollback floor: yes\n' > UPGRADING.md
expect "sync: runs with a floor in a note" 0 ./scripts/sync-version.sh
EXAMPLE='```md\n## v2.10.0 — 2026-01-02\n\nRollback floor: yes\n```\n'
# shellcheck disable=SC2059  # the text is a format, for its line breaks
printf "## Version checks\n\nAn example:\n\n$EXAMPLE" > upgrading.d/202701020303-example.md
expect "sync: runs with a release heading and a floor in a code block" 0 ./scripts/sync-version.sh
expect "sync: a floor named only in a note is this release's, an example is nobody's" 0 grep -qF 'ROLLBACK_FLOORS: &[&str] = &["2.9.0", "2.11.0"];' crates/kernel/src/release.rs
git tag -l | xargs git tag -d > /dev/null
expect "sync: without the tags it stops" 1 ./scripts/sync-version.sh

# ── changelog-check.sh ───────────────────────────────────────────────────────

fixture cfrag
on_branch with-fragment
echo "fn d() {}" >> crates/k/lib.rs
echo "Says what changed." > changelog.d/with-fragment.md
commit_all "change with its fragment"
expect "changelog: a code change with a fragment passes" 0 ./scripts/changelog-check.sh main

fixture cnone
on_branch forgot
echo "fn d() {}" >> crates/k/lib.rs
commit_all "change without a fragment"
expect "changelog: a code change without a fragment fails" 1 ./scripts/changelog-check.sh main

# The fold as scripts/changelog-fold.sh leaves it: fragments gone, README kept,
# a new section for the declared version.
fold() {
    set_version 2.5.0
    printf '# Changelog\n\n## v2.5.0 — 2026-11-25\n\nAn entry.\n\nAnother entry.\n\n## v2.4.0 — 2026-09-24\n\nOld.\n' > CHANGELOG.md
    rm changelog.d/one.md changelog.d/two.md
    echo "fn e() {}" >> crates/k/lib.rs
}

fixture cfold
on_branch release
fold
commit_all "Trovato 2.5.0"
expect "changelog: a release fold passes" 0 ./scripts/changelog-check.sh main
if grep -q 'release fold for v2.5.0' "$WORK/out"; then
    pass "changelog: a release fold names its rule"
else
    fail "changelog: a release fold names its rule"
fi

fixture cnoreadme
on_branch release
fold
rm -r changelog.d
commit_all "Trovato 2.5.0 without changelog.d"
expect "changelog: a fold that deletes changelog.d/ fails" 1 ./scripts/changelog-check.sh main

fixture cleft
on_branch release
fold
echo "Left behind." > changelog.d/three.md
git_q add -A
git_q commit -q -m "fold that leaves a fragment"
git_q rm -q changelog.d/three.md
echo "Not folded." > changelog.d/zzz.txt
commit_all "fold that leaves a file"
expect "changelog: a fold that leaves anything but the README fails" 1 ./scripts/changelog-check.sh main

fixture cnoheading
on_branch release
fold
printf '# Changelog\n\n## Unreleased\n\n## v2.4.0 — 2026-09-24\n\nOld.\n' > CHANGELOG.md
commit_all "fragments deleted, no section opened"
expect "changelog: fragments deleted with no new section fails" 1 ./scripts/changelog-check.sh main

fixture coldheading
on_branch release
fold
set_version 2.4.0
commit_all "a heading for a version Cargo.toml does not declare"
expect "changelog: a section for a version Cargo.toml does not declare fails" 1 ./scripts/changelog-check.sh main

# ── upgrading-fold.sh, and what reads upgrading.d/ (B575cj) ──────────────────

# A repository with an UPGRADING.md of one unreleased entry and one release, an
# empty upgrading.d/, and the scripts that read either. Leaves the shell in it.
OPENING='# Upgrading\n\nWhat to know.\n\n'
OLD_ENTRIES='## An old entry\n\nOld words.\n\n## v2.4.0 — 2026-09-24\n\n## A shipped entry\n\nShipped.\n'
notes_fixture() {
    fixture "$1"
    for s in upgrading-fold.sh docs-no-sql-check.sh; do
        if [ -f "$ROOT/scripts/$s" ]; then cp "$ROOT/scripts/$s" scripts/; fi
    done
    mkdir -p upgrading.d
    if [ -f "$ROOT/upgrading.d/README.md" ]; then cp "$ROOT/upgrading.d/README.md" upgrading.d/; fi
    # shellcheck disable=SC2059  # the text is a format, for its line breaks
    printf "$OPENING$OLD_ENTRIES" > UPGRADING.md
    git_q add -A
    git_q commit -q -m "upgrade notes"
}
# same <name> <file> <format>: the file holds exactly this text.
same() {
    # shellcheck disable=SC2059  # as above
    printf "$3" > "$WORK/want"
    if diff "$WORK/want" "$2" > "$WORK/out" 2>&1; then pass "$1"; else
        fail "$1"
        sed 's/^/     /' "$WORK/out"
    fi
}
# said <name> <text>: the last `expect` printed the text.
said() { if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1"; sed 's/^/     /' "$WORK/out"; fi; }
# untouched <name>: nothing in the tree differs from the last commit.
untouched() {
    git status --porcelain > "$WORK/out"
    if [ -s "$WORK/out" ]; then fail "$1"; sed 's/^/     /' "$WORK/out"; else pass "$1"; fi
}

notes_fixture notes-none
expect "notes: a fold with none exits 0" 0 ./scripts/upgrading-fold.sh
said "notes: and says there is nothing to fold" "nothing to fold"
untouched "notes: and changes nothing"

notes_fixture notes-one
printf '## One\n\nWords.\n' > upgrading.d/202701020304-one.md
commit_all "a note"
expect "notes: a dry run exits 0" 0 ./scripts/upgrading-fold.sh --dry-run
said "notes: a dry run names the note" "upgrading.d/202701020304-one.md"
untouched "notes: a dry run changes nothing"
expect "notes: a fold with one exits 0" 0 ./scripts/upgrading-fold.sh
same "notes: it goes above the first entry" UPGRADING.md "$OPENING## One\n\nWords.\n\n$OLD_ENTRIES"
expect "notes: its file is gone" 1 test -e upgrading.d/202701020304-one.md
expect "notes: the README stays" 0 test -e upgrading.d/README.md
expect "notes: a second fold has nothing to do" 0 ./scripts/upgrading-fold.sh
same "notes: and adds nothing" UPGRADING.md "$OPENING## One\n\nWords.\n\n$OLD_ENTRIES"

# A code block with what a careless copy changes: a comment that looks like a
# title, runs of blank lines, a line of blanks, trailing blanks, a backslash, a
# percent sign and an ampersand. The last note ends without a line break.
notes_fixture notes-several
BLOCK='```sh\n## not a title\n\n\n   \nprintf '"'"'a\\\\n%%%%s & \\\\1'"'"'  \n\techo "$HOME"\n```'
# shellcheck disable=SC2059
{
    printf "## Middle\n\n$BLOCK\n\nAfter.\n\n\n" > upgrading.d/202701020304-b.md
    printf '\n## Oldest\n\nOldest words.\n' > upgrading.d/202612310000-z.md
    printf '## Newest\n\nNewest words.' > upgrading.d/202701020305-a.md
}
commit_all "three notes"
expect "notes: a fold with several exits 0" 0 ./scripts/upgrading-fold.sh
same "notes: newest first, each copied verbatim" UPGRADING.md \
    "$OPENING## Newest\n\nNewest words.\n\n## Middle\n\n$BLOCK\n\nAfter.\n\n## Oldest\n\nOldest words.\n\n$OLD_ENTRIES"

# refused <case> <file name> <text> <what it says>: beside a good note, this
# file stops the fold before it changes anything.
refused() {
    notes_fixture "notes-refused"
    printf '## Good\n\nWords.\n' > upgrading.d/202701020304-good.md
    # shellcheck disable=SC2059
    printf "$3" > "upgrading.d/$2"
    commit_all "a note that is wrong"
    expect "notes: $1 is refused" 1 ./scripts/upgrading-fold.sh
    said "notes: $1: the refusal names it" "$2 $4"
    untouched "notes: $1: nothing changed"
    expect "notes: $1 is refused by a dry run too" 1 ./scripts/upgrading-fold.sh --dry-run
}
refused "an empty note" 202701020305-bad.md '' "is empty"
refused "a note of blank lines" 202701020305-bad.md '\n  \n' "is empty"
refused "a note with no title" 202701020305-bad.md 'Words.\n\n## Late\n' "does not start with a '## ' title"
refused "a note under a release heading" 202701020305-bad.md '## Fix\n\n## v2.5.0 — 2027-01-01\n' "has a release heading"
refused "a note whose name has no time" bad.md '## Fix\n\nWords.\n' "is not named"

refused "a note with a code block left open" 202701020305-bad.md '## Fix\n\n```sh\nls\n' "has a code block that is not closed"

# A link is refused before what it points to is read.
notes_fixture notes-link
printf '## Elsewhere\n\nNot a note.\n' > "$WORK/elsewhere.md"
ln -s "$WORK/elsewhere.md" upgrading.d/202701020305-link.md
commit_all "a link"
for how in --dry-run ""; do
    # shellcheck disable=SC2086  # no argument at all when empty
    expect "notes: a symbolic link is refused (${how:-a fold})" 1 ./scripts/upgrading-fold.sh $how
    said "notes: the refusal names it" "202701020305-link.md is not a plain file"
    if grep -qF "Not a note." "$WORK/out"; then fail "notes: and nothing of its target is printed"; else
        pass "notes: and nothing of its target is printed"; fi
    untouched "notes: a symbolic link: nothing changed"
done

# A release heading and a floor in a code block are an example, not the guide's.
notes_fixture notes-example
EXAMPLE='```md\n## v2.5.0 — 2027-01-01\n\nRollback floor: yes\n```'
# shellcheck disable=SC2059
printf "## Version checks\n\n$EXAMPLE\n" > upgrading.d/202701020304-example.md
expect "notes: a release heading in a code block is folded" 0 ./scripts/upgrading-fold.sh
same "notes: and copied verbatim" UPGRADING.md "$OPENING## Version checks\n\n$EXAMPLE\n\n$OLD_ENTRIES"

notes_fixture notes-merge
# The command upgrading.d/README.md gives prints the file name.
name_command=$(grep -m 1 '^echo "upgrading\.d/' upgrading.d/README.md 2> /dev/null || echo 'echo no-command')
for b in jane/first second; do
    git_q checkout -q main
    on_branch "$b"
    name=$(eval "$name_command")
    printf '## From %s\n\nWords.\n' "$b" > "$name"
    commit_all "a note from $b"
    if [[ "$name" =~ ^upgrading\.d/[0-9]{12}-(jane-first|second)\.md$ ]]; then
        pass "notes: the README's command names a file for $b"
    else
        fail "notes: the README's command names a file for $b"; echo "     got $name"
    fi
done
expect "notes: two branches that each add one merge" 0 git_q merge --no-edit jane/first
expect "notes: and both fold" 0 ./scripts/upgrading-fold.sh
expect "notes: the first branch's is there" 0 grep -qxF "## From jane/first" UPGRADING.md
expect "notes: and the second's" 0 grep -qxF "## From second" UPGRADING.md

# Every note waiting in this checkout, so a pull request with one the release
# could not fold fails here.
expect "notes: those of this checkout can be folded" 0 "$ROOT/scripts/upgrading-fold.sh" --dry-run

# docs-no-sql-check.sh reads the notes, by the allow list of UPGRADING.md.
notes_fixture notes-sql
printf 'UPGRADING.md | DELETE FROM old_rows | An example\n' > scripts/docs-no-sql-allowlist.txt
printf '\nDELETE FROM old_rows;\n' >> UPGRADING.md
expect "no sql: an allowed line of UPGRADING.md passes" 0 ./scripts/docs-no-sql-check.sh
git_q checkout -q -- UPGRADING.md
printf '## Rows\n\nDELETE FROM old_rows;\n' > upgrading.d/202701020304-rows.md
expect "no sql: the same line in a note passes" 0 ./scripts/docs-no-sql-check.sh
expect "no sql: the note folds" 0 ./scripts/upgrading-fold.sh
expect "no sql: its line is in UPGRADING.md" 0 grep -qxF "DELETE FROM old_rows;" UPGRADING.md
expect "no sql: and its file is gone" 1 test -e upgrading.d/202701020304-rows.md
expect "no sql: the check passes once it is folded" 0 ./scripts/docs-no-sql-check.sh
printf '## More\n\nDELETE FROM new_rows;\n' > upgrading.d/202701020305-more.md
expect "no sql: any other in a note fails" 1 ./scripts/docs-no-sql-check.sh
said "no sql: and the failure names the note" "upgrading.d/202701020305-more.md:3:DELETE FROM new_rows;"
printf 'upgrading.d/202701020305-more.md | DELETE FROM new_rows | An example\n' >> scripts/docs-no-sql-allowlist.txt
expect "no sql: an entry that names a note is refused, the fold would break it" 1 ./scripts/docs-no-sql-check.sh
said "no sql: and says what to name" "name UPGRADING.md instead"

# The warning about an entry added to UPGRADING.md by hand: never a failure.
WARNS="adds an entry to UPGRADING.md by hand"
warns() { # warns <name> <yes|no>: the check of this branch passes, and warns or not
    expect "by hand: $1 passes" 0 ./scripts/changelog-check.sh main
    if grep -qF "$WARNS" "$WORK/out"; then got=yes; else got=no; fi
    if [ "$got" = "$2" ]; then pass "by hand: $1: a warning, $2"; else
        fail "by hand: $1: a warning, $2"
        sed 's/^/     /' "$WORK/out"
    fi
}
# shellcheck disable=SC2059
{
    notes_fixture hand
    on_branch jane/hand
    printf "$OPENING## Mine\n\nWords.\n\n$OLD_ENTRIES" > UPGRADING.md
    commit_all "an entry by hand"
    warns "an entry" yes
    if grep -qE 'upgrading\.d/[0-9]{12}-jane-hand\.md' "$WORK/out"; then
        pass "by hand: it names the file to write instead"
    else
        fail "by hand: it names the file to write instead"
    fi
    notes_fixture hand-edit
    on_branch edit
    printf "$OPENING## An old entry, renamed\n\nOther words.\n\n\`\`\`sh\n## a comment\n\`\`\`\n\n${OLD_ENTRIES#*Old words.\\n\\n}" > UPGRADING.md
    commit_all "an edit"
    warns "an edit to an entry" no
    notes_fixture hand-release
    on_branch release
    printf "$OPENING## v2.5.0 — 2027-01-01\n\n$OLD_ENTRIES" > UPGRADING.md
    commit_all "a release heading"
    warns "a release heading" no
    notes_fixture hand-fold
    printf '## A note\n\nWords.\n' > upgrading.d/202701020304-a.md
    commit_all "a note"
    on_branch fold
    ./scripts/upgrading-fold.sh > /dev/null 2>&1 || true
    git_q add -A
    git_q commit -q --allow-empty -m "the fold"
    expect "by hand: the fold is in the commit" 0 grep -qxF "## A note" UPGRADING.md
    warns "a fold" no
    notes_fixture hand-note
    on_branch note
    printf '## A note\n\nWords.\n' > upgrading.d/202701020304-a.md
    commit_all "a note"
    warns "a note" no
}

# ── provenance-check.sh ──────────────────────────────────────────────────────

# provenance <name> <0|1> <line>: the line, alone in a tracked file, must pass
# (0) or fail (1) the check. The fixture declares 2.5.0 with v2.4.0 tagged.
provenance() {
    printf '/// %s\n' "$3" > crates/k/notes.rs
    git_q add -A
    expect "provenance: $1" "$2" ./scripts/provenance-check.sh
}

fixture prov
set_version 2.5.0
provenance "\"in\" the version Cargo.toml names passes" 0 "Added by B12 in 2.5.0."
provenance "\"in\" a shipped release passes" 0 "Added by B12 in 2.4.0."
provenance "\"in\" a release past Cargo.toml's fails" 1 "Added by B12 in 2.6.0."
provenance "\"in\" without a run id, after \"Added\", is checked" 1 "Added in 2.6.0; nothing else."
provenance "\"after\" an older tag passes" 0 "Added by B12, after 2.4.0."
provenance "\"after\" the version Cargo.toml names fails" 1 "Added by B12, after 2.5.0."
provenance "\"after\" a version with no tag fails" 1 "Added after 2.3.0 (B12b)."
provenance "a wrapped line with the run id passes" 0 "B12.2 in 2.5.0: a new function."
provenance "a version with no run id is not provenance" 0 "The fix is in 9.9.9 upstream."
provenance "\"in\" an older version that was never tagged fails" 1 "Added by B12 in 2.3.0."
# A comment wrapped between the word and the version is read as one line.
printf '    // Thing (added by B12, after\n    // 2.6.0; see the design note).\n' > crates/k/notes.rs
git_q add -A
expect "provenance: \"after\" wrapped onto the next line is still checked" 1 ./scripts/provenance-check.sh
printf '/// Added by B12 in\n/// 2.5.0, wrapped.\n' > crates/k/notes.rs
git_q add -A
expect "provenance: a valid wrapped \"in\" passes" 0 ./scripts/provenance-check.sh
# A file whose first bytes hold a NUL is binary and is not read as text.
printf '\211PNG\r\n\032\n\000\nAdded by B12 in 9.9.9.\n' > crates/k/image.png
printf '/// fine\n' > crates/k/notes.rs
git_q add -A
expect "provenance: a binary file is not checked" 0 ./scripts/provenance-check.sh
git_q rm -q --cached crates/k/image.png && rm crates/k/image.png
# A tracked path is only ever a file name: Perl's two argument open would run
# "touch pwned |" as a command.
printf 'x\n' > "touch pwned |"
git_q add -A
expect "provenance: a path that looks like a command passes" 0 ./scripts/provenance-check.sh
if [ -e pwned ]; then fail "provenance: a path that looks like a command is not run"; else
    pass "provenance: a path that looks like a command is not run"; fi
git_q rm -q --cached "touch pwned |" && rm "touch pwned |"
# The bug B486 fixed: Cargo.toml still names the release being prepared, and
# the comment names that same number as the one the item followed.
set_version 2.4.0
provenance "\"after\" the unshipped next release fails (B486)" 1 "Added by B273, after 2.4.0."
set_version 2.5.0
printf '/// fine\n' > crates/k/notes.rs
printf 'Added by B12, after 9.0.0.\n' > UPGRADING.md
printf 'Added by B12 in 9.0.0.\n' >> CHANGELOG.md
git_q add -A
expect "provenance: CHANGELOG.md and UPGRADING.md are not checked" 0 ./scripts/provenance-check.sh
mkdir -p upgrading.d
printf '## A note\n\nAdded by B12, after 9.0.0.\n' > upgrading.d/202701020304-a.md
git_q add -A
expect "provenance: nor is an upgrade note" 0 ./scripts/provenance-check.sh
printf 'Added by B12, after 9.0.0.\n' > upgrading.d/README.md
git_q add -A
expect "provenance: but the notes' README is" 1 ./scripts/provenance-check.sh

# ── semver-check.sh's baseline ───────────────────────────────────────────────

# Only the choice of baseline; running cargo-semver-checks needs a build.
dir="$WORK/semver"
rm -rf "$dir" && mkdir -p "$dir/scripts" && cd "$dir"
cp "$ROOT/scripts/semver-check.sh" scripts/
git_q init -q -b main
echo one > f && commit_all "first"
echo two > f && commit_all "second"
head=$(git rev-parse HEAD)
parent=$(git rev-parse HEAD~1)
baseline() { # baseline <name> <want> [<arg>...]
    local name=$1 want=$2 got
    shift 2
    got=$(./scripts/semver-check.sh --print-baseline "$@" 2>/dev/null | tail -1)
    if [ "$got" = "$want" ]; then pass "semver: $name"; else fail "semver: $name"; echo "     wanted $want, got $got"; fi
}
baseline "no argument and no tag compares against HEAD" "$head"
baseline "an empty base (an event with none) falls back to HEAD~1" "$parent" ""
baseline "an all zero base falls back to HEAD~1" "$parent" 0000000000000000000000000000000000000000
git_q tag -a v1.0.0 -m "Trovato 1.0.0" "$parent"
echo three > f && commit_all "third"
baseline "the newest v* tag reachable from the base" v1.0.0 "$head"
baseline "--baseline-rev is used as given" v0.9.9 --baseline-rev v0.9.9

# ── image-version.sh ─────────────────────────────────────────────────────────

# image <name> <ref> <want version> <want is_release>
image() {
    local name=$1 ref=$2 want="version=$3
is_release=$4" got
    local status=0
    got=$(./scripts/image-version.sh "$ref" 2>&1) || status=$?
    # The workflow pipes the script into $GITHUB_OUTPUT under pipefail, so a
    # nonzero exit fails the publish even when the lines are right.
    if [ "$status" -eq 0 ] && [ "$got" = "$want" ]; then pass "image: $name ($3)"; else
        echo "     exit status: $status"
        fail "image: $name"
        echo "     wanted: $want" | tr '\n' ' '; echo
        echo "     got:    $got" | tr '\n' ' '; echo
    fi
}
commits() { for _ in $(seq "$1"); do echo "x" >> crates/k/lib.rs; commit_all "a change"; done; }

# A repository with no release tag at all, heading for 0.106.0.
dir="$WORK/img"
rm -rf "$dir" && mkdir -p "$dir/scripts" "$dir/crates/k" && cd "$dir"
cp "$ROOT/scripts/image-version.sh" scripts/
git_q init -q -b main
set_version 0.106.0
echo "fn a() {}" > crates/k/lib.rs
commit_all "first"
commits 2
image "no tag: a prerelease of the minor, commits since the root" refs/heads/main 0.106.0-nightly.3 false
git_q tag -a v0.105.0 -m "Trovato 0.105.0"
commits 4
image "no tag of this minor: commits since the previous release" refs/heads/main 0.106.0-nightly.4 false
git_q tag -a v0.106.0 -m "Trovato 0.106.0"
image "the release tag push itself" refs/tags/v0.106.0 0.106.0 true
image "tag v0.106.0, 0 commits since: a prerelease of the next patch" refs/heads/main 0.106.1-nightly.0 false
commits 5
image "tag v0.106.0, 5 commits since: below v0.106.1, not 0.106.5" refs/heads/main 0.106.1-nightly.5 false
git_q tag -a v0.106.1 -m "Trovato 0.106.1"
set_version 0.106.1
commit_all "after the patch release"
commits 1
image "tag v0.106.1: a prerelease of 0.106.2" refs/heads/main 0.106.2-nightly.2 false
image "the patch release tag push itself" refs/tags/v0.106.1 0.106.1 true
set_version 0.107.0
commit_all "the first change after the release raises the version"
image "Cargo.toml raised to 0.107.0: a prerelease of 0.107.0" refs/heads/main 0.107.0-nightly.3 false
git_q checkout -q -b other v0.106.0
image "a tag not reachable from HEAD is not counted from" refs/heads/other 0.106.1-nightly.0 false

# ── new-migration.sh and migration-version-check.sh (B623) ───────────────────

# A repository whose `main` holds three kernel migrations, the newest dated in
# the future, and a branch `work` cut from it. Leaves the shell on `work`.
migration_fixture() {
    local dir="$WORK/$1"
    rm -rf "$dir"
    mkdir -p "$dir/scripts" "$dir/crates/kernel/migrations"
    cd "$dir"
    cp "$ROOT/scripts/new-migration.sh" "$ROOT/scripts/migration-version-check.sh" scripts/
    git_q init -q -b main
    for f in 20260101000000_a 20261201199001_b 20261231003601_c; do
        echo "-- $f" > "crates/kernel/migrations/$f.sql"
    done
    git_q add -A
    git_q commit -q -m "main"
    git_q checkout -q -b work
}

# new_migration <name> <now> <offset>: run the helper with a fixed clock.
new_migration() {
    NEW_MIGRATION_NOW=$2 NEW_MIGRATION_OFFSET=$3 scripts/new-migration.sh "$1"
}

# names <name> <expected file list>: the migrations directory holds exactly these.
names() {
    local got
    got="$(cd crates/kernel/migrations && ls | tr '\n' ' ')"
    if [ "$got" = "$2 " ]; then pass "$1"; else
        fail "$1"
        echo "     wanted: $2"
        echo "     got:    $got"
    fi
}

migration_fixture helper
new_migration later 20270102030405 7 > /dev/null
names "helper: the UTC time plus the random offset when now sorts after every version" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql 20270102030412_later.sql"
migration_fixture helper-future
new_migration soon 20261220120000 90 > /dev/null
names "helper: the newest plus a random offset, carried as a time, when now sorts before it" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql 20261231003731_soon.sql"
migration_fixture helper-carry
rm crates/kernel/migrations/20261231003601_c.sql
new_migration carry 20261120120000 3600 > /dev/null
names "helper: an out of range field in the newest carries (minute 90 is 20:30)" \
    "20260101000000_a.sql 20261201199001_b.sql 20261201213001_carry.sql"
expect "helper: refuses a name that is not lower case words" 1 \
    new_migration Bad-Name 20270102030405 1
expect "helper: refuses an offset that would not sort after the newest" 1 \
    new_migration zero 20261120120000 0

migration_fixture check-pass
new_migration mine 20261220120000 90 > /dev/null
git_q add -A
git_q commit -q -m "a migration from the helper"
expect "check: a branch migration after main's newest passes" 0 scripts/migration-version-check.sh main

migration_fixture check-stale
new_migration mine 20261220120000 90 > /dev/null
git_q add -A
git_q commit -q -m "mine"
git_q checkout -q main
NEW_MIGRATION_NOW=20261220120000 NEW_MIGRATION_OFFSET=600 scripts/new-migration.sh theirs > /dev/null
git_q add -A
git_q commit -q -m "another branch landed a later one"
git_q checkout -q work
git_q merge -q --no-edit main
expect "check: a branch migration below one that landed on main meanwhile fails" 1 \
    scripts/migration-version-check.sh main
grep -q "scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003731_mine.sql" "$WORK/out" &&
    pass "check: the failure names the branch's file and how to renumber it" ||
    fail "check: the failure names the branch's file and how to renumber it"
git_q update-ref refs/remotes/origin/main main
expect "helper: --renumber refuses a migration already on origin/main" 1 \
    scripts/new-migration.sh --renumber crates/kernel/migrations/20261231004601_theirs.sql
NEW_MIGRATION_NOW=20261220120000 NEW_MIGRATION_OFFSET=5 \
    scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003731_mine.sql > /dev/null
git_q commit -q -m "renumbered"
names "helper: --renumber moves the branch's own file after the newest" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql 20261231004601_theirs.sql 20261231004606_mine.sql"
expect "check: the renumbered branch passes" 0 scripts/migration-version-check.sh main

migration_fixture check-rename
git_q mv crates/kernel/migrations/20261231003601_c.sql crates/kernel/migrations/20261231009999_c.sql
git_q commit -q -m "renumber one on main"
expect "check: renaming a migration already on main fails" 1 scripts/migration-version-check.sh main

migration_fixture check-malformed
echo "-- x" > crates/kernel/migrations/2027_short.sql
git_q add -A
git_q commit -q -m "a hand-made name"
expect "check: a new file without a 14 digit version fails" 1 scripts/migration-version-check.sh main

# Two independent checkouts, one base, one clock second: the random offset, not
# the clock, separates them. Twenty draws from 3600 are all equal with chance
# 3600^-19, so this does not flake; a helper that used the clock alone gives
# one version twenty times.
migration_fixture helper-same-second
versions=""
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    rm -rf "$WORK/same-second-$i"
    cp -R crates/kernel/migrations "$WORK/same-second-$i"
    out="$(MIGRATIONS_DIR="$WORK/same-second-$i" NEW_MIGRATION_NOW=20270102030405 scripts/new-migration.sh mine)"
    versions="$versions ${out##*/}"
done
distinct="$(printf '%s\n' $versions | sort -u | wc -l | tr -d ' ')"
if [ "$distinct" -gt 1 ]; then
    pass "helper: checkouts made in the same second from one base draw different versions"
else
    fail "helper: checkouts made in the same second from one base draw different versions"
    echo "     got:$versions"
fi
migration_fixture helper-future-same-second
versions=""
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    rm -rf "$WORK/future-$i"
    cp -R crates/kernel/migrations "$WORK/future-$i"
    out="$(MIGRATIONS_DIR="$WORK/future-$i" NEW_MIGRATION_NOW=20261220120000 scripts/new-migration.sh mine)"
    versions="$versions ${out##*/}"
done
distinct="$(printf '%s\n' $versions | sort -u | wc -l | tr -d ' ')"
if [ "$distinct" -gt 1 ]; then
    pass "helper: checkouts from one base whose newest is in the future draw different versions"
else
    fail "helper: checkouts from one base whose newest is in the future draw different versions"
    echo "     got:$versions"
fi

migration_fixture helper-multiline
expect "helper: refuses a name with a second line" 1 \
    new_migration "$(printf 'ok_name\nSELECT 1;')" 20270102030405 1
names "helper: a refused name writes no file" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql"

migration_fixture helper-no-origin
new_migration mine 20261220120000 90 > /dev/null
expect "helper: --renumber refuses without origin/main to tell the branch's files from main's" 1 \
    scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003731_mine.sql
expect "helper: --renumber without origin/main refuses even a file on main" 1 \
    scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003601_c.sql
names "helper: a refused --renumber moves nothing" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql 20261231003731_mine.sql"

# A branch creates a table at A and alters it at B; `main` lands one between.
migration_fixture renumber-order
new_migration create_t 20261220120000 100 > /dev/null
new_migration alter_t 20261220120000 300 > /dev/null
git_q add -A
git_q commit -q -m "create then alter"
git_q checkout -q main
new_migration between 20261220120000 200 > /dev/null
git_q add -A
git_q commit -q -m "main landed one between"
git_q update-ref refs/remotes/origin/main main
git_q checkout -q work
git_q merge -q --no-edit main
expect "check: a branch's earlier migration below one main landed fails" 1 \
    scripts/migration-version-check.sh main
grep -q "scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003741_create_t.sql crates/kernel/migrations/20261231004241_alter_t.sql" "$WORK/out" &&
    pass "check: it says to renumber the later branch migration with it, in order" ||
    fail "check: it says to renumber the later branch migration with it, in order"
expect "helper: --renumber refuses to move the earlier file past the later one" 1 \
    scripts/new-migration.sh --renumber crates/kernel/migrations/20261231003741_create_t.sql
grep -q "20261231004241_alter_t.sql" "$WORK/out" &&
    pass "helper: the refusal names the file to renumber with it" ||
    fail "helper: the refusal names the file to renumber with it"
NEW_MIGRATION_NOW=20261220120000 NEW_MIGRATION_OFFSET=5 scripts/new-migration.sh --renumber \
    crates/kernel/migrations/20261231004241_alter_t.sql crates/kernel/migrations/20261231003741_create_t.sql > /dev/null
git_q commit -q -m "renumbered both"
names "helper: --renumber of both keeps create before alter" \
    "20260101000000_a.sql 20261201199001_b.sql 20261231003601_c.sql 20261231003921_between.sql 20261231004246_create_t.sql 20261231004251_alter_t.sql"
expect "check: the renumbered branch passes" 0 scripts/migration-version-check.sh main

# git quotes a path holding a double quote unless asked for -z; a quoted one
# would end in `"` and slip past a check for `.sql`.
migration_fixture check-quoted
echo "-- x" > 'crates/kernel/migrations/20260102000000_odd".sql'
git_q add -A
git_q commit -q -m "a stale migration with a quote in its name"
expect "check: a new file with an unusual name fails" 1 scripts/migration-version-check.sh main

migration_fixture check-duplicate
new_migration mine 20261220120000 90 > /dev/null
cp crates/kernel/migrations/20261231003731_mine.sql crates/kernel/migrations/20261231003731_also.sql
git_q add -A
git_q commit -q -m "two branch migrations with one version"
expect "check: two files sharing a version fail" 1 scripts/migration-version-check.sh main
expect "check --duplicates: two files sharing a version fail" 1 scripts/migration-version-check.sh --duplicates
grep -q "crates/kernel/migrations/20261231003731_also.sql and crates/kernel/migrations/20261231003731_mine.sql" "$WORK/out" &&
    pass "check --duplicates: the failure names both files" ||
    fail "check --duplicates: the failure names both files"
git_q rm -q crates/kernel/migrations/20261231003731_also.sql
expect "check --duplicates: one file per version passes" 0 scripts/migration-version-check.sh --duplicates

echo
if [ "$FAILS" -eq 0 ]; then
    echo "all checks passed"
else
    echo "$FAILS check(s) failed"
    exit 1
fi
