#!/usr/bin/env bash
#
# Tests for scripts/attribution-check.sh, the attribution guard (BG108), and
# for the commit-msg hook in .githooks/ that runs it. Fed the messages in
# scripts/fixtures/attribution/: `flagged/` holds every form of tool
# attribution the patterns in .config/attribution-patterns.txt must catch,
# among them the literal messages of three commits on `main` that carried
# one; `clean/` holds messages that name the vendor or its models in prose, in
# code identifiers and in human trailers, which must pass; `stripped/` holds
# what the hook leaves of each flagged message. The range and event checks
# run against throwaway repositories in a temporary directory. Needs git and
# jq, no network; runs in seconds.
#
#   ./scripts/attribution-check-test.sh
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CHECK="$ROOT/scripts/attribution-check.sh"
FIX="$ROOT/scripts/fixtures/attribution"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
FAILS=0

# The throwaway repositories must not see the caller's hooks, identity or
# signing settings, including the ones a parent process passes in the
# environment (GIT_CONFIG_COUNT and its keys).
unset GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0 GIT_CONFIG_PARAMETERS \
  GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL \
  GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE || true
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

pass() { echo "ok   $1"; }
fail() { echo "FAIL $1"; FAILS=$((FAILS + 1)); }

# expect <name> <0|1> <command...>: the command must exit 0 (0) or not (1).
expect() {
  local name=$1 want=$2; shift 2
  if "$@" > "$WORK/out" 2>&1; then got=0; else got=1; fi
  if [ "$got" = "$want" ]; then pass "$name"; else fail "$name"; sed 's/^/     /' "$WORK/out"; fi
}

# expect_status <name> <status> <command...>: the command exits with exactly
# that status (2 is an error, 1 a hit).
expect_status() {
  local name=$1 want=$2; shift 2
  got=0; "$@" > "$WORK/out" 2>&1 || got=$?
  if [ "$got" = "$want" ]; then pass "$name"; else fail "$name (exit $got)"; sed 's/^/     /' "$WORK/out"; fi
}

# expect_out <name> <text>: the last command's output contains the text.
expect_out() {
  if grep -qF -- "$2" "$WORK/out"; then pass "$1"; else fail "$1"; sed 's/^/     /' "$WORK/out"; fi
}

# expect_absent <name> <text>: the last command's output lacks the text. It
# reads that output as it is; running it through expect would truncate it.
expect_absent() {
  if grep -qF -- "$2" "$WORK/out"; then fail "$1"; sed 's/^/     /' "$WORK/out"; else pass "$1"; fi
}

# ── messages ────────────────────────────────────────────────────────────────

for f in "$FIX"/flagged/*.txt; do
  n=$(basename "$f")
  expect "check: flagged/$n is refused" 1 "$CHECK" check-text message "$f"
  cp "$f" "$WORK/msg"
  expect "strip: flagged/$n strips" 0 "$CHECK" strip "$WORK/msg"
  expect "strip: flagged/$n leaves what stripped/$n holds" 0 diff -u "$FIX/stripped/$n" "$WORK/msg"
  expect "strip: flagged/$n stripped passes the check" 0 "$CHECK" check-text message "$WORK/msg"
done

for f in "$FIX"/clean/*.txt; do
  n=$(basename "$f")
  expect "check: clean/$n passes" 0 "$CHECK" check-text message "$f"
  cp "$f" "$WORK/msg"
  expect "strip: clean/$n strips" 0 "$CHECK" strip "$WORK/msg"
  expect "strip: clean/$n is left byte for byte" 0 cmp "$f" "$WORK/msg"
done

# Every stripped fixture has its flagged one, so none is silently unused.
for f in "$FIX"/stripped/*.txt; do
  n=$(basename "$f")
  expect "fixtures: stripped/$n has flagged/$n" 0 test -f "$FIX/flagged/$n"
done

# A check reports each offending line, with its label, and only those.
expect "check: the report names the field" 1 "$CHECK" check-text body "$FIX/flagged/main-2dc2e1f7.txt"
expect_out "check: the report quotes the line" "body: Claude-Session: https://claude.ai/code/session_01RyGS87CqPDiaMCQrT8f7GX"
expect "check: the report has one line per hit" 0 test "$(grep -c '^body: ' "$WORK/out")" = 2
expect "check: a squash message with three trailers reports three" 1 "$CHECK" check-text message "$FIX/flagged/main-4a7b7124.txt"
expect "check: and nothing else of it" 0 test "$(grep -c '^message: ' "$WORK/out")" = 3

# Pull request bodies arrive from GitHub with CRLF line ends. (awk, not
# sed: BSD sed writes a literal r for \r.)
crlf() { awk '{ printf "%s\r\n", $0 }' "$1"; }
crlf "$FIX/flagged/generated-plain.txt" > "$WORK/crlf.txt"
expect "check: the CRLF fixture has a CR on every line" 0 test "$(tr -cd '\r' < "$WORK/crlf.txt" | wc -c | tr -d ' ')" = "$(wc -l < "$WORK/crlf.txt" | tr -d ' ')"
# The footer pattern ends in the name, so a CR after it would hide nothing;
# an anchored pattern at the end of a line is what a CR could defeat.
printf 'x\n\nModel: Claude Opus 5\n' > "$WORK/anchored.txt"
crlf "$WORK/anchored.txt" > "$WORK/crlf-anchored.txt"
expect "check: a CRLF line an end-anchored pattern catches is refused" 1 "$CHECK" check-text body "$WORK/crlf-anchored.txt"
expect "check: a CRLF body is refused" 1 "$CHECK" check-text body "$WORK/crlf.txt"
crlf "$FIX/clean/human-coauthor.txt" > "$WORK/crlf-clean.txt"
expect "check: a clean CRLF body passes" 0 "$CHECK" check-text body "$WORK/crlf-clean.txt"

# Standard input, for a title or body piped in.
expect "check: stdin is read when no file is named" 1 sh -c "printf 'x\n\nGenerated with Claude Code\n' | '$CHECK' check-text title"
expect "check: an empty text passes" 0 sh -c "printf '' | '$CHECK' check-text body"

# A bad pattern file is an error, not a silent pass.
printf 'line (\n' > "$WORK/bad-patterns.txt"
expect_status "patterns: a pattern grep cannot compile is an error" 2 env ATTRIBUTION_PATTERNS="$WORK/bad-patterns.txt" "$CHECK" check-text message "$FIX/clean/plain.txt"
printf '# nothing here\n' > "$WORK/empty-patterns.txt"
expect_out "patterns: and says which kind" "a line pattern"
printf 'line: x\n' > "$WORK/kind-patterns.txt"
expect_status "patterns: an unknown kind is an error" 2 env ATTRIBUTION_PATTERNS="$WORK/kind-patterns.txt" "$CHECK" check-text message "$FIX/clean/plain.txt"
expect_status "patterns: a file with no line pattern is an error" 2 env ATTRIBUTION_PATTERNS="$WORK/empty-patterns.txt" "$CHECK" check-text message "$FIX/clean/plain.txt"
expect_status "usage: an unknown mode is an error" 2 "$CHECK" frobnicate

# A grep that fails while scanning (status 2) is an error, never a clean
# result, and strip leaves the message as it was. The fake grep compiles
# patterns against /dev/null as the real one does, and fails on anything else.
mkdir "$WORK/badgrep"
REAL_GREP=$(command -v grep)
# shellcheck disable=SC2016 # the fake grep expands its own arguments
printf '#!/bin/sh\nfor a in "$@"; do last=$a; done\n[ "$last" = /dev/null ] && exec %s "$@"\nexit 2\n' "$REAL_GREP" > "$WORK/badgrep/grep"
chmod +x "$WORK/badgrep/grep"
expect_status "grep: a failed scan of a text is an error" 2 env PATH="$WORK/badgrep:$PATH" "$CHECK" check-text message "$FIX/flagged/session-trailer.txt"
cp "$FIX/flagged/session-trailer.txt" "$WORK/msg"
expect_status "grep: a failed scan stops strip" 2 env PATH="$WORK/badgrep:$PATH" "$CHECK" strip "$WORK/msg"
expect "grep: and the message is left as it was" 0 cmp "$FIX/flagged/session-trailer.txt" "$WORK/msg"

# A scissors line does not shelter what follows it: under --cleanup=verbatim
# git keeps it all.
printf 'Fix it\n# ------------------------ >8 ------------------------\nClaude-Session: https://claude.ai/code/session_x\n' > "$WORK/msg"
expect "strip: a line after a scissors line is stripped too" 0 "$CHECK" strip "$WORK/msg"
expect "strip: and the message passes the check" 0 "$CHECK" check-text message "$WORK/msg"

# ── commit ranges ───────────────────────────────────────────────────────────

R="$WORK/repo"
git init -q -b main "$R"
g() { git -C "$R" -c user.name='Pat Person' -c user.email=pat@example.com -c commit.gpgsign=false "$@"; }
commit() { g commit -q --allow-empty --no-verify "$@"; }

commit -m "root"
commit -F "$FIX/flagged/main-f50fcd89.txt"          # already on main: never reported
OLD_BAD=$(g rev-parse HEAD)
commit -m "clean on main"
BASE=$(g rev-parse HEAD)
g checkout -q -b topic
commit -m "a clean change"
CLEAN_HEAD=$(g rev-parse HEAD)
GIT_AUTHOR_NAME=Claude GIT_AUTHOR_EMAIL=someone@example.com commit -m "authored by the tool"
BAD_AUTHOR=$(g rev-parse HEAD)
GIT_COMMITTER_NAME='A Person' GIT_COMMITTER_EMAIL=noreply@anthropic.com commit -m "committed by the vendor address"
BAD_COMMITTER=$(g rev-parse HEAD)
g checkout -q main
commit -m "main moves on"
g checkout -q topic
g merge -q --no-ff --no-verify main -m "Merge main" -m "Claude-Session: https://claude.ai/code/session_x"
BAD_MERGE=$(g rev-parse HEAD)
commit -m "clean again"
HEAD_SHA=$(g rev-parse HEAD)

range() { (cd "$R" && "$CHECK" check-range "$@"); }
expect "range: a clean range passes" 0 range "$BASE" "$CLEAN_HEAD"
expect "range: a range from main's tip ignores what main already holds" 0 range "$OLD_BAD" "$CLEAN_HEAD"
expect "range: a range that includes a flagged commit is refused" 1 range "$BASE" "$HEAD_SHA"
expect_out "range: names the commit with the tool as author" "$BAD_AUTHOR author: Claude <someone@example.com>"
expect_out "range: names the commit with the vendor's address as committer" "$BAD_COMMITTER committer: A Person <noreply@anthropic.com>"
expect_out "range: checks merge commits" "$BAD_MERGE message: Claude-Session: https://claude.ai/code/session_x"
expect_absent "range: names no clean commit" "$CLEAN_HEAD"
expect_absent "range: never reaches commits before the base" "$OLD_BAD"
expect "range: one line per hit, no more" 0 test "$(wc -l < "$WORK/out" | tr -d ' ')" = 3
expect_status "range: an unknown base is an error" 2 range 0123456789012345678901234567890123456789 "$HEAD_SHA"

# Identities that only resemble the tool's pass.
GIT_AUTHOR_NAME='Claude Monet' GIT_AUTHOR_EMAIL=claude@example.fr commit -m "a person named Claude"
PERSON=$(g rev-parse HEAD)
expect "range: a person whose first name is Claude passes" 0 range "$HEAD_SHA" "$PERSON"
GIT_AUTHOR_NAME='claude[bot]' GIT_AUTHOR_EMAIL=bot@example.com commit -m "the bot"
BOT=$(g rev-parse HEAD)
expect "range: the tool's bot identity is refused" 1 range "$PERSON" "$BOT"
GIT_AUTHOR_NAME='Claude Opus 5 (1M context)' GIT_AUTHOR_EMAIL=model@example.com commit -m "a model as author"
MODEL_AUTHOR=$(g rev-parse HEAD)
GIT_COMMITTER_NAME='Claude Sonnet 4' GIT_COMMITTER_EMAIL=model@example.com commit -m "a model as committer"
MODEL_COMMITTER=$(g rev-parse HEAD)
expect "range: a model of the tool as author or committer is refused" 1 range "$BOT" "$MODEL_COMMITTER"
expect_out "range: names the model author" "$MODEL_AUTHOR author: Claude Opus 5 (1M context) <model@example.com>"
expect_out "range: names the model committer" "$MODEL_COMMITTER committer: Claude Sonnet 4 <model@example.com>"

# ── CI events ───────────────────────────────────────────────────────────────

ci() { (cd "$R" && GITHUB_EVENT_NAME=$1 GITHUB_EVENT_PATH=$2 "$CHECK" ci); }
pr_event() { # <file> <base> <head> <title> <body>
  jq -n --arg b "$2" --arg h "$3" --arg t "$4" --arg body "$5" \
    '{action: "edited", pull_request: {base: {sha: $b}, head: {sha: $h}, title: $t, body: $body}}' > "$1"
}
pr_event "$WORK/pr-clean.json" "$BASE" "$CLEAN_HEAD" "[B1] Fix it" "$(cat "$FIX/clean/prose-mentions.txt")"
expect "ci: a clean pull request passes" 0 ci pull_request "$WORK/pr-clean.json"
pr_event "$WORK/pr-body.json" "$BASE" "$CLEAN_HEAD" "[B1] Fix it" "$(cat "$FIX/flagged/generated-emoji-link.txt")"
expect "ci: a flagged body is refused" 1 ci pull_request "$WORK/pr-body.json"
expect_out "ci: and the report says it was the body" "body: "
pr_event "$WORK/pr-title.json" "$BASE" "$CLEAN_HEAD" "Fix it (Generated with Claude Code)" "fine"
expect "ci: a flagged title is refused" 1 ci pull_request "$WORK/pr-title.json"
expect_out "ci: and the report says it was the title" "title: "
jq '.pull_request.body = null' "$WORK/pr-clean.json" > "$WORK/pr-null.json"
expect "ci: a pull request with no body passes" 0 ci pull_request "$WORK/pr-null.json"
pr_event "$WORK/pr-commits.json" "$BASE" "$HEAD_SHA" "[B1] Fix it" "fine"
expect "ci: a flagged commit in the pull request is refused" 1 ci pull_request "$WORK/pr-commits.json"
expect_out "ci: and names it" "$BAD_MERGE"

push_event() { jq -n --arg b "$2" --arg a "$3" '{before: $b, after: $a}' > "$1"; }
push_event "$WORK/push-clean.json" "$BASE" "$CLEAN_HEAD"
expect "ci: a clean push passes" 0 ci push "$WORK/push-clean.json"
push_event "$WORK/push-old.json" "$OLD_BAD" "$BASE"
expect "ci: a push audit starts at before, so history already on main passes" 0 ci push "$WORK/push-old.json"
push_event "$WORK/push-bad.json" "$BASE" "$HEAD_SHA"
expect "ci: a flagged push fails the audit" 1 ci push "$WORK/push-bad.json"
push_event "$WORK/push-new.json" 0000000000000000000000000000000000000000 "$BAD_AUTHOR"
expect "ci: a push with no before checks the pushed commit alone" 1 ci push "$WORK/push-new.json"
expect_absent "ci: and not its ancestors" "$OLD_BAD"
expect_status "ci: another event is an error" 2 ci schedule "$WORK/push-clean.json"

# ── the commit-msg hook ─────────────────────────────────────────────────────

H="$WORK/hooked"
git init -q -b main "$H"
# Only the commit-msg hook: the repository's pre-commit hook runs the whole
# local gate, which a throwaway repository has no code for.
mkdir "$WORK/hooks"
printf '#!/bin/sh\nexec "%s/.githooks/commit-msg" "$@"\n' "$ROOT" > "$WORK/hooks/commit-msg"
chmod +x "$WORK/hooks/commit-msg"
hg() { git -C "$H" -c user.name='Pat Person' -c user.email=pat@example.com -c commit.gpgsign=false -c core.hooksPath="$WORK/hooks" "$@"; }
expect "hook: .githooks/commit-msg is executable" 0 test -x "$ROOT/.githooks/commit-msg"
for f in "$FIX"/flagged/*.txt; do
  n=$(basename "$f")
  expect "hook: a commit from flagged/$n succeeds" 0 hg commit -q --allow-empty -F "$f"
  hg log -1 --format=%B > "$WORK/logged" 2>&1 || true
  expect "hook: the commit from flagged/$n carries no attribution" 0 "$CHECK" check-text message "$WORK/logged"
  expect "hook: the commit from flagged/$n keeps its subject" 0 test "$(head -n 1 "$WORK/logged")" = "$(head -n 1 "$f")"
done
for f in "$FIX"/clean/*.txt; do
  n=$(basename "$f")
  expect "hook: a commit from clean/$n succeeds" 0 hg commit -q --allow-empty -F "$f"
  { hg log -1 --format=%B 2>&1 || true; } | sed -e :a -e '/^\n*$/{$d;N;ba' -e '}' > "$WORK/logged"
  expect "hook: the commit from clean/$n is unchanged" 0 diff -u "$f" "$WORK/logged"
done
# --cleanup=verbatim keeps a scissors line and everything after it.
printf 'Fix it\n# ------------------------ >8 ------------------------\nClaude-Session: https://claude.ai/code/session_x\n' > "$WORK/scissors.txt"
expect "hook: a verbatim commit with a scissors line succeeds" 0 hg commit -q --allow-empty --cleanup=verbatim -F "$WORK/scissors.txt"
hg log -1 --format=%B > "$WORK/logged" 2>&1 || true
expect "hook: and stores no attribution after the scissors line" 0 "$CHECK" check-text message "$WORK/logged"
expect "hook: the scissors line itself is kept, verbatim" 0 grep -q '>8' "$WORK/logged"

# ── .claude/settings.json ───────────────────────────────────────────────────

S="$ROOT/.claude/settings.json"
# .gitignore ignores the rest of .claude/; a file only on this disk would
# pass here and be missing from every clone.
expect "settings: .claude/settings.json is tracked" 0 git -C "$ROOT" ls-files --error-unmatch .claude/settings.json
expect "settings: the deprecated co-author switch is off" 0 test "$(jq -c '.includeCoAuthoredBy' "$S")" = false
expect "settings: commit attribution is empty" 0 test "$(jq -c '.attribution.commit' "$S")" = '""'
expect "settings: pull request attribution is empty" 0 test "$(jq -c '.attribution.pr' "$S")" = '""'
expect "settings: the session link is off" 0 test "$(jq -c '.attribution.sessionUrl' "$S")" = false
START=$(jq -r '.hooks.SessionStart[0].hooks[0].command' "$S" 2>/dev/null || echo false)
expect "settings: one SessionStart command, for every start" 0 test "$(jq -c '[.hooks.SessionStart[] | .hooks[]] | length' "$S"):$(jq -c '.hooks.SessionStart[0].matcher // ""' "$S")" = '1:""'

P="$WORK/project"
git init -q -b main "$P"
expect "session start: sets core.hooksPath where none is set" 0 env CLAUDE_PROJECT_DIR="$P" sh -c "$START"
expect "session start: to .githooks" 0 test "$(git -C "$P" config --get core.hooksPath)" = .githooks
expect "session start: runs again without harm" 0 env CLAUDE_PROJECT_DIR="$P" sh -c "$START"
git -C "$P" config core.hooksPath /somewhere/else
expect "session start: replaces another hooks path in the repository's config" 0 env CLAUDE_PROJECT_DIR="$P" sh -c "$START"
expect "session start: with .githooks" 0 test "$(git -C "$P" config --get core.hooksPath)" = .githooks
printf '[core]\n\thooksPath = /global/hooks\n' > "$WORK/global.gitconfig"
git -C "$P" config --unset core.hooksPath || true
expect "session start: overrides a global hooks path for this repository" 0 env GIT_CONFIG_GLOBAL="$WORK/global.gitconfig" CLAUDE_PROJECT_DIR="$P" sh -c "$START"
expect "session start: with .githooks" 0 test "$(git -C "$P" config --local --get core.hooksPath)" = .githooks
# A hooks path from the environment (a wrapper's, which runs the
# repository's own hooks after its own) applies to that process tree only;
# writing the repository's config would reach every worktree that shares it.
git -C "$P" config --unset core.hooksPath || true
expect "session start: leaves a hooks path set from the environment" 0 env GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/wrapper/hooks CLAUDE_PROJECT_DIR="$P" sh -c "$START"
expect "session start: and writes no config" 1 git -C "$P" config --local --get core.hooksPath

echo
if [ "$FAILS" -gt 0 ]; then
  echo "$FAILS attribution check test(s) failed"
  exit 1
fi
echo "all attribution check tests passed"
