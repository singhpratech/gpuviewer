#!/usr/bin/env bash
# Fail if any given Linux pid holds an AF_INET/AF_INET6 socket ("no network calls",
# runtime half; the dependency half is deny.toml). Every socket fd's inode is looked up
# in the pid's network-namespace inet tables; Unix and netlink sockets are local.
#
# usage: tools/assert-no-inet.sh <label> <pid>...
set -euo pipefail
label="$1"
shift
for pid in "$@"; do
  # A table the kernel does not have (no IPv6, no raw sockets — seen on the ARM64 runner)
  # holds no sockets; read each that exists. A bare `cat` of all six failed under
  # pipefail and ended this script silently.
  inet="$(for t in tcp tcp6 udp udp6 raw raw6; do
      f=/proc/"$pid"/net/$t
      [ -r "$f" ] && awk 'NR > 1 && $10 ~ /^[0-9]+$/ { print $10 }' "$f" || true
    done | sort -u)"
  socks="$(find /proc/"$pid"/fd -maxdepth 1 -type l -printf '%l\n' 2>/dev/null \
    | sed -n 's/^socket:\[\([0-9]*\)\]$/\1/p' | sort -u)"
  bad="$(comm -12 <(printf '%s\n' "$inet") <(printf '%s\n' "$socks") | grep -v '^$' || true)"
  if [ -n "$bad" ]; then
    echo "FAIL: $label (pid $pid) holds inet sockets: $bad" >&2
    exit 1
  fi
  echo "$label (pid $pid): $(printf '%s\n' "$socks" | grep -c . || true) sockets, none inet"
done
