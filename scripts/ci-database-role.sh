#!/usr/bin/env bash
# Give the role the tests connect as the limits docker-compose.yml gives it
# (docker/postgres/init). A service container starts before the checkout, so it
# cannot run those files itself.
#
#   DATABASE_URL=postgres://... ./scripts/ci-database-role.sh
set -euo pipefail

cd "$(dirname "$0")/.."
command -v psql >/dev/null 2>&1 || sudo apt-get install -y -qq postgresql-client
for file in docker/postgres/init/*.sql; do
    psql "$DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -f "$file"
done
echo "temp_file_limit is $(psql "$DATABASE_URL" -X -At -c 'SHOW temp_file_limit')"
