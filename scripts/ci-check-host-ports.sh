#!/usr/bin/env bash
#
# Every host port a compose file publishes, including the default of a
# `${VAR:-port}` mapping, must be below 32768.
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

bad=0
for file in "$@"; do
  [ -f "$file" ] || { echo "::error::no such compose file: $file"; exit 1; }
  # A port mapping is a list item of the form [ip:]host:container, the host
  # part either a number or ${VAR:-number}.
  while read -r port; do
    if [ "$port" -ge 32768 ]; then
      echo "::error file=$file::host port $port is in the ephemeral range (32768 and up); pick one below 32768"
      bad=1
    fi
  done < <(sed -nE \
    -e 's/^[[:space:]]*-[[:space:]]*"?([0-9.]+:)?\$\{[A-Za-z_][A-Za-z0-9_]*:-([0-9]+)\}:[0-9]+.*/\2/p' \
    -e 's/^[[:space:]]*-[[:space:]]*"?([0-9.]+:)?([0-9]+):[0-9]+(\/[a-z]+)?"?[[:space:]]*$/\2/p' \
    "$file")
done
[ "$bad" -eq 0 ] || exit 1
echo "every published host port is below 32768."
