#!/usr/bin/env bash
# Put one site's data back to how a restored copy of its database has it, on
# the instance the site uses (docs/deployment/restore-runbook.md, One site,
# back to a moment). Run in the runbook's pod, as the site's own database role:
#
#   restore-site.sh dump          # the copy, the site as it is, and its erasure ledger, into files
#   restore-site.sh replace then  # the site gets the copy's data
#   restore-site.sh replace now   # or its own back, as it was at the dump
#   restore-site.sh names         # every stored file the site's database names
#
# The pod holds the login of the one site the drills are set up for, SITE.
# WANT_SITE is the site the operator means, and anything else is refused.
# COPY_HOST and LIVE_HOST name the two instances and DB_NAME the site's
# database (COPY_DB when the copy's has another name); PGUSER and PGPASSWORD
# log in. The files are $DUMPS (/tmp by default): then.dump, now.dump and
# erased.dump. `replace` refuses while anything is connected to the site's
# database, keeps the list of accounts erased since, and drops mail that
# waited at the moment, so that none is sent twice. Stopped partway, run it
# again: it starts from the files.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }
DUMPS="${DUMPS:-/tmp}"
: "${LIVE_HOST:?}" "${DB_NAME:?}" "${SITE:?}" "${WANT_SITE:?}"
[[ "$SITE" == "$WANT_SITE" ]] ||
    die "this pod works on $SITE, not $WANT_SITE: run setup-drills.sh $WANT_SITE, then open the pod again (nothing was changed)"
export PGOPTIONS="-c client_min_messages=warning"
live() { psql -XAtq -v ON_ERROR_STOP=1 -h "$LIVE_HOST" -d "$DB_NAME" "$@"; }
usable() { [[ -s "$1" ]] && pg_restore --list "$1" >/dev/null 2>&1; }

case "${1:-}" in
    dump)
        : "${COPY_HOST:?}"
        dump() { # dump <file> <host> <database> [options]: whole, or not there
            local file="$DUMPS/$1"
            pg_dump -h "$2" -d "$3" -Fc --no-owner --no-acl "${@:4}" -f "$file.part"
            mv "$file.part" "$file"
        }
        dump then.dump "$COPY_HOST" "${COPY_DB:-$DB_NAME}"
        dump now.dump "$LIVE_HOST" "$DB_NAME"
        dump erased.dump "$LIVE_HOST" "$DB_NAME" --data-only -t erased_account
        echo "dumped: $(du -h "$DUMPS/then.dump" | cut -f1) then, $(du -h "$DUMPS/now.dump" | cut -f1) now"
        ;;
    replace)
        what="${2:-}"
        [[ "$what" == "then" || "$what" == now ]] || die "replace then, or replace now"
        for f in "$what" erased; do
            usable "$DUMPS/$f.dump" || die "$DUMPS/$f.dump is not a whole dump: run $(basename "$0") dump first"
        done
        others="$(live -c "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND usename IS NOT NULL AND pid <> pg_backend_pid()")"
        [[ "$others" == 0 ]] || die "$others connection(s) to $DB_NAME are open: stop the site first (nothing was changed)"
        live -c "DROP SCHEMA public CASCADE" -c "CREATE SCHEMA public"
        pg_restore -h "$LIVE_HOST" -d "$DB_NAME" --no-owner --no-acl --exit-on-error "$DUMPS/$what.dump"
        # The ledger may be of a newer release than the backup, with the site
        # each account was of.
        live -c "TRUNCATE erased_account" -c "ALTER TABLE erased_account ADD COLUMN IF NOT EXISTS tenant_id uuid"
        pg_restore -h "$LIVE_HOST" -d "$DB_NAME" --data-only --exit-on-error "$DUMPS/erased.dump"
        if [[ "$what" == "then" ]]; then
            live -c "DELETE FROM mail_outbox WHERE status IN ('queued', 'sending')" -c "DELETE FROM message_outbox WHERE status IN ('queued', 'sending')"
        fi
        live -c "SELECT 'replaced: ' || count(*) || ' items, the newest change ' || coalesce(to_timestamp(max(changed))::text, 'none') FROM item"
        ;;
    names)
        live -c "SELECT substr(uri, 9) FROM (SELECT uri FROM file_managed UNION SELECT uri FROM site_static_file) f WHERE uri LIKE 'local://%'"
        ;;
    *) die "usage: $(basename "$0") dump | replace then|now | names" ;;
esac
