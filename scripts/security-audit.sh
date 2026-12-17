#!/usr/bin/env bash
#
# Run `cargo audit` against a pinned copy of the RustSec advisory database.
#
# WHY A PIN. `cargo audit` fetches the advisory database before it scans, so a
# bare run answers a question that changes under it: not "does this branch have a
# vulnerable dependency" but "does it have one as of whenever the job happened to
# start". Every open branch therefore went red the morning an advisory landed
# against a crate none of them had touched, and the only cure was to rebase and
# burn another full CI cycle. A red audit stopped meaning anything about the
# branch it was attached to.
#
# So a pull request audits against a commit of the database that is recorded in
# this repository, with fetching disabled. A branch then fails only for an
# advisory that already existed when the pin was set, which is a real finding
# about its own dependencies, and two runs of the same commit give the same
# answer. `main` is audited live, daily, by .github/workflows/security-audit.yml,
# which is the job that is allowed to go red for reasons outside any branch
# because no merge is waiting on it.
#
#   scripts/security-audit.sh              # pinned; what pull requests and the daily pin bump run
#   scripts/security-audit.sh --live       # live fetch; what the daily live audit runs
#   scripts/security-audit.sh --db PATH    # reuse an advisory-db checkout on disk
#
# THE PIN IS A FLOOR, AND IT MOVES EVERY DAY. Every advisory published after the
# pin is invisible to every pull request, so a pin that never moves freezes the
# floor at the day it was set. A pin moved by hand did exactly that: nobody moved
# it, it went nine days stale, and eight advisories reached `main` with every pull
# request green. So nobody moves it by hand any more.
# .github/workflows/advisory-pin-bump.yml reads the advisory database head every
# day, writes it into the pin (scripts/advisory-pin-set.sh), runs this script
# against it, and opens a pull request with the change. When this script passes
# at the new head, that pull request merges itself once its required checks are
# green; when it fails, the pull request stays open and red and the issue
# "Security audit: live advisories on main" is opened, so the failure is seen.
#
# The backstop, for the day the bump itself breaks, is max_pin_age_days below: a pin
# older than that fails this script, in CI and locally, unless it is still the
# advisory database head. A bump that stops running turns every pull request red
# within a week rather than leaving them quietly blind.
#
# A real advisory is fixed by upgrading the dependency, never by moving the pin
# past it, which is why the bump merges only when this script passes at the new
# head. Moving the pin forward past a finding does not fix it: it turns every
# open pull request red for an advisory none of them caused, which is the very
# thing the pin exists to prevent, while `main` stays vulnerable.
set -euo pipefail

# The oldest pin this script will audit against. The pin moves daily
# (.github/workflows/advisory-pin-bump.yml), so a week is several missed days in
# a row: the bump is broken, or blocked by a finding nobody has fixed, and pull
# requests should stop being green on a floor that old.
max_pin_age_days=7

advisory_db_url="https://github.com/rustsec/advisory-db.git"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
pin_file="$root/.cargo/advisory-db-pin"

die() {
    echo "security-audit: $*" >&2
    exit 1
}

# Is this directory itself the root of a checkout? However it was made: a clone
# leaves a .git directory, a `git worktree add` leaves a .git file, both are fine.
#
# The top level has to match, not merely resolve. A bare `rev-parse --git-dir`
# walks up until it finds a repository, so asked about a directory nested inside
# this one it answers yes and hands back Trovato's own .git — which looks like a
# valid advisory-db checkout, fetches the pin from the wrong remote, and reports
# the pinned commit as missing from the advisory database.
is_git_checkout() {
    local top
    top="$(git -C "$1" rev-parse --show-toplevel 2> /dev/null)" || return 1
    [ "$top" = "$(cd "$1" && pwd)" ]
}

usage() {
    cat <<'USAGE'
usage: scripts/security-audit.sh [--live] [--db PATH]

  --live      audit against a freshly fetched advisory database, ignoring the
              pin. What the daily live audit runs against main.
  --db PATH   an advisory-db checkout already on disk, which must be at the
              pinned commit. Without this, the script maintains its own under
              advisory-db/ at the repository root, which is gitignored.
USAGE
}

mode="pinned"
db=""
while [ $# -gt 0 ]; do
    case "$1" in
        --live) mode="live" ;;
        --db)
            shift
            [ $# -gt 0 ] || die "--db needs a path"
            db="$1"
            ;;
        --db=*) db="${1#--db=}" ;;
        -h | --help)
            usage
            exit 0
            ;;
        *) die "unknown argument: $1 (try --help)" ;;
    esac
    shift
done

# Absolute, before the cd below: CI passes a workspace-relative path.
if [ -n "$db" ]; then
    db="$(cd "$db" 2> /dev/null && pwd)" || die "no such directory: $db"
fi

cd "$root"

if [ "$mode" = "live" ]; then
    [ -z "$db" ] || die "--db and --live are contradictory"
    echo "security-audit: live fetch, no pin. Advisories published since the pin"
    echo "security-audit: was set are in scope, and a finding here is real."
    exec cargo audit
fi

[ -f "$pin_file" ] || die "no pin at ${pin_file#"$root"/}"

# The one 40-hex line in the file. Everything else in it is the comment saying
# when it was set and why.
pin="$(grep -oE '^[0-9a-f]{40}$' "$pin_file" | head -n 1 || true)"
[ -n "$pin" ] ||
    die "${pin_file#"$root"/} holds no 40-character commit id"

if [ -z "$db" ]; then
    # Gitignored, and outside target/ so that a Rust build cache cleaning target/
    # cannot take the checkout with it.
    db="$root/advisory-db"
    mkdir -p "$db"
    is_git_checkout "$db" || git init -q "$db"
    git -C "$db" remote get-url origin > /dev/null 2>&1 ||
        git -C "$db" remote add origin "$advisory_db_url"
    if [ "$(git -C "$db" rev-parse --verify --quiet HEAD || true)" != "$pin" ]; then
        echo "security-audit: fetching advisory-db at $pin"
        # Asking for one commit by id is cheap but not guaranteed: a server with
        # uploadpack.allowReachableSHA1InWant disabled refuses it outright with
        # "upload-pack: not our ref". So the cheap request is an optimization and a
        # full fetch is the fallback that always works. Not a retry of the same
        # request: a different one.
        if ! git -C "$db" fetch --depth 1 --quiet origin "$pin" 2> /dev/null; then
            echo "security-audit: fetch by commit id refused; fetching all refs"
            git -C "$db" fetch --quiet --tags origin ||
                die "could not fetch $advisory_db_url"
        fi
        git -C "$db" checkout -q --detach "$pin" ||
            die "$pin is not in $advisory_db_url"
    fi
fi

is_git_checkout "$db" ||
    die "$db is not a git checkout of the advisory database"

# Whoever produced the checkout, it has to be the pin. A CI step that checked out
# the wrong ref would otherwise audit against a database nobody recorded.
head_sha="$(git -C "$db" rev-parse HEAD)"
[ "$head_sha" = "$pin" ] ||
    die "$db is at $head_sha, not the pinned $pin"

pin_epoch="$(git -C "$db" log -1 --format=%ct)"
pin_date="$(git -C "$db" log -1 --format=%cs)"
age_days=$((($(date +%s) - pin_epoch) / 86400))

echo "security-audit: advisory-db pinned at $pin ($pin_date, $age_days days old)"

if [ "$age_days" -gt "$max_pin_age_days" ]; then
    # An old pin that is still the database head is not stale: the database
    # itself has not moved, so nothing is hidden from pull requests. Without this
    # a quiet week at RustSec would turn every pull request red for no finding.
    remote_head="$(git ls-remote "$advisory_db_url" HEAD 2> /dev/null | cut -f1 || true)"
    if [ "$remote_head" = "$pin" ]; then
        echo "security-audit: the pin is past the $max_pin_age_days day limit but is still the advisory-db head; nothing is hidden"
    else
        cat >&2 <<EOF
security-audit: the pinned advisory database is $age_days days old, past the
security-audit: $max_pin_age_days day limit. Every advisory published since
security-audit: $pin_date is invisible to pull requests until it moves.

The pin moves daily, by .github/workflows/advisory-pin-bump.yml, so this means
that workflow has stopped: it is failing, or its pull request is held open by a
finding (look for the open issue "Security audit: live advisories on main"), or
its pull request is not merging. Find out which in the Actions tab and fix that.

To see what the newer floor reports locally, or to move the pin by hand in a
pull request of its own:

  scripts/advisory-pin-set.sh        # the advisory database head, today
  scripts/security-audit.sh          # see what the newer floor reports

If that turns up a real advisory, fix it by upgrading the dependency, in its own
pull request, before or alongside the bump. Never move the pin past a finding.
EOF
        exit 1
    fi
fi

# --no-fetch is the point: the database does not move under the run, so the same
# commit audited twice gives the same answer.
exec cargo audit --no-fetch --db "$db"
