#!/usr/bin/env bash
#
# No host port a compose file publishes, including the default of a
# `${VAR:-port}` mapping, may fall in Linux's ephemeral range, 32768 to 60999.
# Both mapping forms are read: the short `[ip:]host:container` list item,
# unquoted or in either quotes, and the long form's `published:` field.
#
#   ./scripts/ci-check-host-ports.sh                    # every docker-compose*.yml
#   ./scripts/ci-check-host-ports.sh docker-compose.cluster.yml
#
# Linux gives outgoing connections a local port from 32768 to 60999
# (net.ipv4.ip_local_port_range), so a host port in that range can already be
# held by one of them when Docker comes to bind it, and the container does not
# start: "failed to bind host port 0.0.0.0:56432/tcp: address already in use",
# which failed the Cluster job on main in run 46360659831.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
if [ "$#" -eq 0 ]; then
  set -- "$ROOT"/docker-compose*.yml
fi

# The address in front of it is one, or a `${VAR:-address}` default.
ADDRESS='([0-9.]+|\$\{[A-Za-z_][A-Za-z0-9_]*:?-[0-9.]+\})'
# A host port is a number or a `${VAR:-number}` (or `${VAR-number}`) default.
HOST='([0-9]+|\$\{[A-Za-z_][A-Za-z0-9_]*:?-([0-9]+)\})'
Q="[\"']?"

bad=0
for file in "$@"; do
  [ -f "$file" ] || { echo "::error::no such compose file: $file"; exit 1; }
  while read -r port; do
    case "$port" in
      '' | *[!0-9]*)
        echo "::error file=$file::could not read a host port from '$port'"
        exit 1
        ;;
    esac
    if [ "$port" -ge 32768 ] && [ "$port" -le 60999 ]; then
      echo "::error file=$file::host port $port is in Linux's ephemeral range (32768 to 60999); pick another"
      bad=1
    fi
  done < <(sed -nE \
    -e "s/^[[:space:]]*-[[:space:]]*$Q($ADDRESS:)?$HOST:[0-9]+(\/[a-z]+)?$Q[[:space:]]*(#.*)?\$/\3/p" \
    -e "s/^[[:space:]]*(-[[:space:]]*)?published:[[:space:]]*$Q$HOST$Q[[:space:]]*(#.*)?\$/\2/p" \
    "$file" | sed -E 's/^\$\{[^}]*-([0-9]+)\}$/\1/')
done
[ "$bad" -eq 0 ] || exit 1
echo "no published host port is in the ephemeral range."
