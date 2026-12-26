#!/usr/bin/env bash
# Bring a site's stored files to where they were at a moment, from the
# bucket's versions (decision 10 (part 3); docs/deployment/restore-runbook.md).
# Only files a row of the restored database names come back: whatever else was
# in the bucket then is an upload that was never finished.
#
#   restore-files.sh --from <bucket> --at <time> --to <bucket>    # a copy
#   restore-files.sh --from <bucket> --at <time> --in-place       # the site's own bucket
#   ... --dry-run                                                 # only say what it would do
#
# --at is UTC, as in 2026-12-24T09:30:00Z: the moment the database was restored
# to. The names come from the database, at DATABASE_URL or as libpq's own variables
# (PGHOST, PGPASSWORD) say, or from --names <file> (one stored path a line). In place, a wanted file that changed since is copied
# back over itself and a file no row names is deleted; both only add a version,
# so nothing is lost for good before the bucket's 90 days are up.
#
# Fails, naming each, when a file the database names has no version left. A
# lost S3 bucket is restored the same way from its Frankfurt replica (--from
# the replica). Needs aws, jq and, without --names, psql. The drills' image has
# jq 1.6, which takes no keyword ($then, $end) as a variable's name.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
from="" to="" at="" names="" prefix="files" jobs=16 dry=no place=no
while [[ $# -gt 0 ]]; do
    case "$1" in
        --from) from="${2:-}"; shift 2 ;;
        --to) to="${2:-}"; shift 2 ;;
        --at) at="${2:-}"; shift 2 ;;
        --names) names="${2:-}"; shift 2 ;;
        --jobs) jobs="${2:-}"; shift 2 ;;
        --in-place) place=yes; shift ;;
        --dry-run) dry=yes; shift ;;
        *) die "unknown argument $1 (see the top of this script)" ;;
    esac
done
[[ -n "$from" ]] || die "--from <bucket> is needed"
[[ "$at" =~ ^20[0-9]{2}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]] || die "--at is a UTC time such as 2026-12-24T09:30:00Z"
if [[ "$place" == yes ]]; then
    [[ -z "$to" ]] || die "--in-place writes to --from: give no --to"
    to="$from"
else
    [[ -n "$to" && "$to" != "$from" ]] || die "--to <another bucket>, or --in-place"
fi
for tool in aws jq; do command -v "$tool" >/dev/null 2>&1 || die "$tool is needed"; done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
if [[ -n "$names" ]]; then
    cp "$names" "$work/names"
else
    command -v psql >/dev/null 2>&1 || die "psql is needed"
    psql -XAtq -v ON_ERROR_STOP=1 ${DATABASE_URL:+"$DATABASE_URL"} -c "SELECT substr(uri, 9) FROM (SELECT uri FROM file_managed UNION SELECT uri FROM site_static_file) f WHERE uri LIKE 'local://%'" >"$work/names"
fi

# In place, whatever no row names is deleted: an empty list is a query that
# failed, not a site without files.
if [[ "$place" == yes ]] && ! grep -q . "$work/names"; then
    die "no file names were read: in place that would delete every file (nothing was changed)"
fi

# Every version and delete marker, then for each key the newest entry not
# after the moment. S3 lists a key's versions newest first and to the second,
# so the first of two in one second wins; a file wins over its deletion in the
# same second, unless the deletion is what stands today.
aws s3api list-object-versions --bucket "$from" --prefix "$prefix/" --output json >"$work/versions"
jq -r --arg at "${at%Z}" --arg prefix "$prefix/" --rawfile names "$work/names" '
    ($names | split("\n") | map(select(. != "") | {key: ., value: true}) | from_entries) as $named
    | def owner: . as $p | if $named[$p] then $p
        elif startswith("styles/") then (split("/") | .[2:] | join("/")) as $o | if $named[$o] then $o else null end
        else null end;
    def working: test("^(data-export/|\\.trovato-(import|write-check|tmp)-)");
    ([(.Versions // [])[] | {k: .Key, v: .VersionId, t: .LastModified[0:19], l: .IsLatest, d: false}]
     + [(.DeleteMarkers // [])[] | {k: .Key, v: .VersionId, t: .LastModified[0:19], l: .IsLatest, d: true}])
    | to_entries | map(.value + {i: .key, p: (.value.k | ltrimstr($prefix))})
    | (map(select(.l and (.d | not))) | map({key: .k, value: .v}) | from_entries) as $now
    | (group_by(.k) | map(map(select(.t <= $at)) | select(length > 0) | max_by([.t, .l, (.d | not), -.i]) | select(.d | not))) as $past
    | ($past | map(select((.p | working | not) and (.p | owner) != null))) as $want
    | ($want | map({key: .k, value: true}) | from_entries) as $keep
    | ($want[] | [if $now[.k] == .v then "same" else "copy" end, .v, .k]),
      ($past[] | select($keep[.k] | not) | ["left", .v, .k]),
      ($now | to_entries[] | select($keep[.key] | not) | ["drop", .value, .key]),
      ($named | keys[] | select($keep[$prefix + .] | not) | ["missing", "", $prefix + .])
    | @tsv' "$work/versions" >"$work/plan"

count() { awk -F'\t' -v w="$1" '$1 == w { n++ } END { print n + 0 }' "$work/plan"; }
encode() { jq -rn --arg k "$1" '$k | split("/") | map(@uri) | join("/")'; }
copy_one() { # <version> <key>
    aws s3api copy-object --bucket "$to" --key "$2" --copy-source "$from/$(encode "$2")?versionId=$1" >/dev/null ||
        { echo "could not copy $2" >&2; return 1; }
}
drop_one() { aws s3api delete-object --bucket "$to" --key "$2" >/dev/null || { echo "could not delete $2" >&2; return 1; }; }
export -f copy_one drop_one encode
export from to

each() { # each <function>: the plan's lines on stdin, --jobs at a time
    # shellcheck disable=SC2016 # expanded by the inner shell
    tr '\n\t' '\0\0' | xargs -0 -n 2 -P "$jobs" bash -c "$1"' "$@"' _
}
pick() { awk -F'\t' -v w="$1" '$1 ~ w { print $2 "\t" $3 }' "$work/plan"; }

if [[ "$dry" == yes ]]; then
    if [[ "$place" == yes ]]; then
        pick '^copy$' | awk -F'\t' '{ print "would copy back: " $2 }'
        pick '^drop$' | awk -F'\t' '{ print "would delete: " $2 }'
    fi
else
    # In place, a file that never changed needs nothing.
    wanted='^(copy|same)$'
    [[ "$place" == no ]] || wanted='^copy$'
    if [[ -n "$(pick "$wanted" | head -n 1)" ]]; then pick "$wanted" | each copy_one || die "some files were not copied"; fi
    if [[ "$place" == yes && "$(count drop)" -gt 0 ]]; then pick '^drop$' | each drop_one || die "some files were not deleted"; fi
fi
awk -F'\t' '$1 == "missing" { print "missing: " $3 }' "$work/plan"
echo "files: $(($(count copy) + $(count same))) restored, $(count left) left out because no row names them, $(count missing) missing"
[[ "$(count missing)" -eq 0 ]] || exit 3
