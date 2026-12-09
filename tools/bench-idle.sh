#!/usr/bin/env bash
# Measure gpuviewer's own cost on an idle machine: CPU time and peak resident memory, for
# the recorder (`gpuviewer --json`, the tray's child) running
# against the PARKED mock (GPV_MOCK_SCENARIO=idle — no load, no processes), so the adaptive
# idle backoff engages exactly as it would on a quiet box.
#
# usage: [GPV_BENCH_REAL=1] tools/bench-idle.sh [seconds=180] [binary=target/release/gpuviewer]
#
# Linux only (reads /proc). Hermetic: XDG_DATA_HOME points at a scratch dir, so nothing
# touches your real history. Prints one markdown table row per phase:
#   warm-up  = the first 60 s (full 1 s cadence until 60 idle ticks have passed)
#   steady   = the rest (backed off to 5 s)
# Numbers are for the mock backend: a real backend adds its driver calls (NVML ~ms per
# tick), which the guide's table states separately. Disk use is measured separately, per
# recorded day, by crates/history/tests/db_growth.rs (a WAL window here would measure
# checkpoint churn, not growth).
set -euo pipefail

secs="${1:-180}"
bin="${2:-target/release/gpuviewer}"
[ -x "$bin" ] || { echo "build first: cargo build --release ($bin missing)" >&2; exit 1; }
[ "$secs" -ge 90 ] || { echo "need >= 90 s (60 s warm-up + a steady phase)" >&2; exit 1; }

scratch="$(mktemp -d)"
trap 'kill "$pid" 2>/dev/null || true; rm -rf "$scratch"' EXIT
hz="$(getconf CLK_TCK)"

ticks() { # utime+stime of $1, from field 14/15 after the last ')'
  awk '{ sub(/.*\) /, ""); print $12 + $13 }' "/proc/$1/stat"
}
rss_kib() { awk '/^VmHWM:/ { print $2 }' "/proc/$1/status"; }

# GPV_BENCH_REAL=1: measure against this machine's real GPUs instead of the parked mock
# (idle them yourself first — the numbers are only "idle" if the GPUs are).
if [ -n "${GPV_BENCH_REAL:-}" ]; then
  XDG_DATA_HOME="$scratch" "$bin" --json >/dev/null 2>"$scratch/stderr" &
else
  XDG_DATA_HOME="$scratch" GPV_MOCK_SCENARIO=idle \
    "$bin" --json --mock >/dev/null 2>"$scratch/stderr" &
fi
pid=$!
sleep 1
t0="$(ticks "$pid")"
sleep 59
t60="$(ticks "$pid")"

sleep $((secs - 60))
t_end="$(ticks "$pid")"
peak="$(rss_kib "$pid")"

steady=$((secs - 60))
awk -v a="$t0" -v b="$t60" -v c="$t_end" -v hz="$hz" -v s="$steady" -v peak="$peak" \
    'BEGIN {
  printf "| phase | CPU (%% of one core) | peak RSS |\n|---|---|---|\n"
  printf "| warm-up (first 60 s, 1 s cadence) | %.2f%% | %.1f MiB |\n", (b-a)/hz/59*100, peak/1024
  printf "| steady (%d s, backed off to 5 s) | %.2f%% | %.1f MiB |\n", s, (c-b)/hz/s*100, peak/1024
}'
