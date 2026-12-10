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
  inet="$(cat /proc/"$pid"/net/{tcp,tcp6,udp,udp6,raw,raw6} 2>/dev/null \
    | awk 'NR > 1 && $10 ~ /^[0-9]+$/ { print $10 }' | sort -u)"
  socks="$(find /proc/"$pid"/fd -maxdepth 1 -type l -printf '%l\n' 2>/dev/null \
    | sed -n 's/^socket:\[\([0-9]*\)\]$/\1/p' | sort -u)"
  bad="$(comm -12 <(printf '%s\n' "$inet") <(printf '%s\n' "$socks") | grep -v '^$' || true)"
  if [ -n "$bad" ]; then
    echo "FAIL: $label (pid $pid) holds inet sockets: $bad" >&2
    exit 1
  fi
  echo "$label (pid $pid): $(printf '%s\n' "$socks" | grep -c . || true) sockets, none inet"
done
