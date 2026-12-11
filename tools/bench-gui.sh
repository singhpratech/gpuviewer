#!/usr/bin/env bash
# Measure gpuviewer-gui's own idle cost on a REAL X11 session (not Xvfb): CPU of the GUI
# process alone (its collector child excluded), resident memory, and which GPU device
# nodes it holds (the renderer wgpu picked), at a given window size.
#
# usage: tools/bench-gui.sh [seconds=120] [WxH=1440x900] [bindir=target/release] [gui args...]
#   e.g. tools/bench-gui.sh 120 3840x2160 target/release --mock
#
# Needs: a running X session in $DISPLAY, xdotool. Hermetic: XDG_DATA_HOME/XDG_CONFIG_HOME/
# XDG_RUNTIME_DIR point into a scratch dir; --no-tray, so no tray is started. The window is
# resized with xdotool AFTER it maps (a size larger than the screen still renders the
# whole surface — the cost that matters). 20 s warm-up, then the measured window.
set -euo pipefail

secs="${1:-120}"
size="${2:-1440x900}"
bindir="${3:-target/release}"
shift 3 2>/dev/null || shift $#
[ -n "${DISPLAY:-}" ] || { echo "no DISPLAY: run inside an X session" >&2; exit 1; }
for b in gpuviewer gpuviewer-gui; do
  [ -x "$bindir/$b" ] || { echo "build first: $bindir/$b missing" >&2; exit 1; }
done
bindir="$(cd "$bindir" && pwd)"
scratch="$(mktemp -d)"
trap 'kill "$gui" 2>/dev/null || true; rm -rf "$scratch"' EXIT
export XDG_DATA_HOME="$scratch/data" XDG_CONFIG_HOME="$scratch/config" XDG_RUNTIME_DIR="$scratch/run"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
export GPUVIEWER_BIN="$bindir/gpuviewer"
hz="$(getconf CLK_TCK)"
ticks() { awk '{ sub(/.*\) /, ""); print $12 + $13 }' "/proc/$1/stat"; }

"$bindir/gpuviewer-gui" --no-tray "$@" >"$scratch/gui.log" 2>&1 &
gui=$!
win=""
for _ in $(seq 150); do
  win="$(xdotool search --onlyvisible --class gpuviewer-gui 2>/dev/null | head -1 || true)"
  [ -n "$win" ] && break
  sleep 0.2
done
[ -n "$win" ] || { echo "no gpuviewer-gui window" >&2; cat "$scratch/gui.log" >&2; exit 1; }
# The GUI fits its first window to the monitor when its display report arrives (and
# auto-DPI refits a 4K one): resize after that, or the fit undoes the requested size.
sleep 6
xdotool windowsize "$win" "${size%x*}" "${size#*x}"
sleep 20
# Per thread too: the main thread (view, layout, draw, present) vs the rest.
threads() { for t in /proc/"$gui"/task/*; do
  awk -v t="${t##*/}" '{ n = $0; sub(/^[^(]*\(/, "", n); sub(/\).*/, "", n); gsub(/ /, "_", n)
    sub(/.*\) /, ""); print t, n, $12 + $13 }' "$t/stat"; done | sort; }
threads >"$scratch/threads0"
t0="$(ticks "$gui")"
sleep "$secs"
t1="$(ticks "$gui")"
threads >"$scratch/threads1"
join "$scratch/threads0" "$scratch/threads1" | awk -v hz="$hz" -v s="$secs" '
  $5 > $3 { printf "  thread %s (tid %s): %.2f%%\n", $2, $1, ($5 - $3) / hz / s * 100 }'
rss="$(awk '/^VmRSS:/ { print $2 }' "/proc/$gui/status")"
geom="$(xdotool getwindowgeometry "$win" | awk '/Geometry/ { print $2 }')"
nodes="$(find /proc/"$gui"/fd -maxdepth 1 -type l -printf '%l\n' 2>/dev/null \
  | grep -oE '^/dev/(nvidia[0-9a-z-]*|dri/[a-zA-Z]+[0-9]+)' | sort -u | tr '\n' ' ' || true)"
screen="$(xdpyinfo 2>/dev/null | awk '/dimensions/ { print $2 }')"
awk -v a="$t0" -v b="$t1" -v hz="$hz" -v s="$secs" -v rss="$rss" -v g="$geom" -v n="$nodes" \
    -v scr="$screen" -v args="$*" 'BEGIN {
  printf "| %s (screen %s)%s | %.2f%% | %.1f MiB | %s|\n", g, scr, (args == "" ? "" : " " args),
    (b - a) / hz / s * 100, rss / 1024, n }'
echo "(columns: window | GUI CPU, % of one core over ${secs} s after a 20 s warm-up | RSS | GPU device nodes held)"
