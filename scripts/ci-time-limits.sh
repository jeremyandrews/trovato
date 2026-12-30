#!/usr/bin/env bash
#
# What happens to a test or a target over its time limit, for the two scripts
# that measure them (scripts/ci-slow-tests.sh and scripts/ci-time-budgets.sh).
# Sourced, not run. Bash 3.2 safe.
#
# Two lines (B575ch): over the limit is a warning, and over the blocking line,
# further up, a failure, so that a passing test a little over a line does not
# stop a pull request that never touched it. A change's own tests get less
# room: one whose source file the change adds or changes fails once it is more
# than `own_tolerance` percent over its limit, and under that a follow-up pull
# request is owed to make it faster. The numbers are in .config/ci-budgets.txt.
#
# The caller sets LIMITS_TMP to a directory of its own and LIMITS_REPORT to
# `list` when it wants the failures alone. From the environment:
#
#   TIME_LIMITS_CHANGED  a file with the changed files, one a line; without it
#                  scripts/ci-changed-files.sh is asked, once, and only when
#                  something is over a limit. A list that cannot be read makes
#                  every test the change's own.
#   TIME_LIMITS_SOURCES        the tree the tests' files are looked up in, for the tests.

TIME_LIMITS_SOURCES="${TIME_LIMITS_SOURCES:-$ROOT}"

# time_warn <message>: a warning, and a line in the job summary.
time_warn() {
  [ "${LIMITS_REPORT:-}" != list ] || return 0
  echo "::warning::$1"
  [ -n "${GITHUB_STEP_SUMMARY:-}" ] || return 0
  if [ ! -e "$LIMITS_TMP/summary-started" ]; then
    printf '### Over a time limit, not blocking\n\n' >> "$GITHUB_STEP_SUMMARY"
    : > "$LIMITS_TMP/summary-started"
  fi
  echo "- $1" >> "$GITHUB_STEP_SUMMARY"
}

# read_changed: the changed files to $LIMITS_TMP/changed, once; without that
# file they could not be read.
read_changed() {
  [ ! -e "$LIMITS_TMP/changed-asked" ] || return 0
  : > "$LIMITS_TMP/changed-asked"
  if [ -n "${TIME_LIMITS_CHANGED:-}" ]; then
    if [ -r "$TIME_LIMITS_CHANGED" ]; then cp "$TIME_LIMITS_CHANGED" "$LIMITS_TMP/changed"; fi
  elif "$ROOT/scripts/ci-changed-files.sh" > "$LIMITS_TMP/changed.part"; then
    mv "$LIMITS_TMP/changed.part" "$LIMITS_TMP/changed"
  fi
  if [ ! -e "$LIMITS_TMP/changed" ]; then
    echo "the files this change touches cannot be read, so every test counts as changed here."
  fi
}

# package_dir <package>: where it is, from the Cargo.toml that names it.
package_dir() {
  local f
  for f in "$TIME_LIMITS_SOURCES"/crates/*/Cargo.toml "$TIME_LIMITS_SOURCES"/plugins/*/Cargo.toml "$TIME_LIMITS_SOURCES"/*/Cargo.toml "$TIME_LIMITS_SOURCES"/*/*/*/Cargo.toml; do
    [ -r "$f" ] || continue
    if awk -v p="$1" '/^\[/ { on = ($0 ~ /^\[package\]/) }
      on && /^name[ \t]*=/ { split($0, q, "\""); n = q[2]; if (n == p || (gsub(/-/, "_", n) && n == p)) f = 1 }
      END { exit !f }' "$f"; then
      f=$(dirname "$f"); echo "${f#"$TIME_LIMITS_SOURCES"/}"
      return 0
    fi
  done
  return 1
}

# test_sources <name>: the file or files that hold a test or a target, one a
# line, a directory with its trailing slash. The name is what the reports
# call it: `<package>::<target>[ <test>]` for an integration target,
# `<package>[::bin/<binary>] <module path>::<test>` for a unit test, and
# `doc::<crate>` for a crate's doc tests. Fails when no file is found.
test_sources() {
  local id=${1%% *} test="" dir f
  case "$1" in *" "*) test=${1#* } ;; esac
  case "$id" in
    doc::*)
      dir=$(package_dir "${id#doc::}") || return 1
      echo "$dir/src/" ;;
    *::bin/*)
      dir=$(package_dir "${id%%::*}") || return 1
      f=${id##*::bin/}
      if [ -e "$TIME_LIMITS_SOURCES/$dir/src/bin/$f.rs" ]; then echo "$dir/src/bin/$f.rs"
      elif [ -d "$TIME_LIMITS_SOURCES/$dir/src/bin/$f" ]; then echo "$dir/src/bin/$f/"
      else unit_source "$dir/src" "$test" main.rs; fi ;;
    *::*)
      dir=$(package_dir "${id%%::*}") || return 1
      f=$dir/tests/${id##*::}
      if [ -e "$TIME_LIMITS_SOURCES/$f.rs" ]; then echo "$f.rs"
      elif [ -d "$TIME_LIMITS_SOURCES/$f" ]; then echo "$f/"
      else return 1; fi ;;
    *)
      dir=$(package_dir "$id") || return 1
      unit_source "$dir/src" "$test" lib.rs ;;
  esac
}

# unit_source <src directory> <module path>::<test> <root file>: the file of
# the innermost module that has one, by its place or by a `#[path]` on it.
unit_source() {
  local mod=$2 f="" p rest
  while [ -z "$f" ]; do
    case "$mod" in *::*) mod=${mod%::*} ;; *) mod=""; f=$1/$3; break ;; esac
    p=$1/$(printf '%s' "$mod" | sed 's#::#/#g')
    if [ -e "$TIME_LIMITS_SOURCES/$p.rs" ]; then f=$p.rs; elif [ -e "$TIME_LIMITS_SOURCES/$p/mod.rs" ]; then f=$p/mod.rs; fi
  done
  [ -e "$TIME_LIMITS_SOURCES/$f" ] || return 1
  # The modules inside that file: the first of them that names a file of its own.
  rest=${2#"${mod:+$mod::}"}
  p=$(awk -v rest="$rest" '
    BEGIN { n = split(rest, m, "::"); for (i = 1; i < n; i++) inside[m[i]] = 1 }
    /^[ \t]*#\[path[ \t]*=/ { split($0, q, "\""); path = q[2]; if ($0 !~ /[ \t]mod[ \t]/) next }
    path != "" && match($0, /(^|[ \t])mod[ \t]+[A-Za-z0-9_]+/) {
      name = substr($0, RSTART, RLENGTH); sub(/.*[ \t]/, "", name)
      if (name in inside) { print path; exit }
      path = ""
    }' "$TIME_LIMITS_SOURCES/$f")
  if [ -n "$p" ]; then f=$(dirname "$f")/$p; fi
  [ -e "$TIME_LIMITS_SOURCES/$f" ] || return 1
  echo "$f"
}

# is_own <name>: whether this change adds or changes the test's file. True
# when that cannot be told: the changed files, or the test's, not found.
is_own() {
  read_changed
  [ -e "$LIMITS_TMP/changed" ] || return 0
  test_sources "$1" > "$LIMITS_TMP/sources" || return 0
  awk -v list="$LIMITS_TMP/sources" '
    BEGIN { while ((getline line < list) > 0) src[++n] = line }
    { for (i = 1; i <= n; i++) if ($0 == src[i] || (src[i] ~ /\/$/ && index($0, src[i]) == 1)) { found = 1; exit } }
    END { exit !found }' "$LIMITS_TMP/changed"
}

# judge <file> <own_tolerance>: a verdict for each line of the file, tab
# separated: `<name> <seconds> <limit> <blocking line> <what it did> <what to
# do about it>`, each over its limit. Returns 1 when one of them blocks.
judge() {
  local name v limit block what advice own bad=0
  while IFS="$(printf '\t')" read -r name v limit block what advice; do
    [ -n "$name" ] || continue
    if is_own "$name"; then own=$(awk -v l="$limit" -v t="$2" 'BEGIN { printf "%.10g", l * (100 + t) / 100 }'); else own=""; fi
    # A thousandth of a thousandth of a second: 33 s is not over 30 and a tenth.
    if awk -v v="$v" -v b="${own:-$block}" 'BEGIN { exit !(v > b + 0.000001) }'; then
      bad=1
      if [ -n "$own" ]; then
        echo "::error::$name $what, by more than the $2% a change's own tests may be over it ($own s), and its file was changed here. $advice"
      else
        echo "::error::$name $what, and over the $block s line where that blocks. $advice"
      fi
    elif [ -n "$own" ]; then
      time_warn "$name $what. Its file was changed here and it is at most $2% over, so this may merge; a follow-up pull request is owed to make it faster."
    else
      time_warn "$name $what. Not changed here, so it blocks only over $block s."
    fi
  done < "$1"
  return $bad
}
