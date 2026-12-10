#!/usr/bin/env bash
# Launch smoke test for the desktop binaries on Linux: proves gpuviewer-gui really opens
# (and maps) a window and gpuviewer-tray really registers its StatusNotifierItem on a
# D-Bus session — the two things iced_test and the unit tests never exercise — and that
# both then exit cleanly via --smoke-exit-after.
#
# usage: tools/smoke-launch.sh [bindir=target/release]
# Needs: xvfb-run, xdotool, xwininfo (x11-utils), dbus-run-session, dbus-send.
# Hermetic: XDG_DATA_HOME / XDG_RUNTIME_DIR / XDG_CONFIG_HOME point into a scratch dir.
set -euo pipefail

bindir="${1:-target/release}"
for b in gpuviewer gpuviewer-gui gpuviewer-tray; do
  [ -x "$bindir/$b" ] || { echo "missing $bindir/$b" >&2; exit 1; }
done
bindir="$(cd "$bindir" && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
export XDG_DATA_HOME="$scratch/data" XDG_CONFIG_HOME="$scratch/config" XDG_RUNTIME_DIR="$scratch/run"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
export GPUVIEWER_BIN="$bindir/gpuviewer"

# --- GUI: a mapped window titled gpuviewer, then a clean exit ------------------------
cat >"$scratch/gui.sh" <<'EOF'
set -u
"$1/gpuviewer-gui" --mock --no-tray --smoke-exit-after 12 >"$2/gui.log" 2>&1 &
gui=$!
found=""
for _ in $(seq 100); do
  found="$(xdotool search --onlyvisible --class gpuviewer-gui 2>/dev/null | head -1 || true)"
  [ -n "$found" ] && break
  sleep 0.1
done
if [ -z "$found" ]; then
  echo "FAIL: no visible gpuviewer-gui window within 10 s" >&2
  kill "$gui" 2>/dev/null; cat "$2/gui.log" >&2; exit 1
fi
xwininfo -id "$found" | grep -q "Map State: IsViewable" || { echo "FAIL: window not viewable" >&2; exit 1; }
echo "gui: window $found mapped, title: $(xdotool getwindowname "$found")"
# No network: the GUI and its own collector child hold no inet socket.
"$3/assert-no-inet.sh" gpuviewer-gui "$gui" $(pgrep -P "$gui" || true) || { kill "$gui"; exit 1; }
wait "$gui"
code=$?
[ "$code" = 0 ] || { echo "FAIL: gpuviewer-gui exited $code" >&2; cat "$2/gui.log" >&2; exit 1; }
echo "gui: exited 0 after --smoke-exit-after"
EOF
tools="$(cd "$(dirname "$0")" && pwd)"
xvfb-run -a -s "-screen 0 1440x900x24" bash "$scratch/gui.sh" "$bindir" "$scratch" "$tools"

# --- tray: an SNI name on the session bus, a recording child, a clean exit -----------
cat >"$scratch/tray.sh" <<'EOF'
set -u
"$1/gpuviewer-tray" --mock --smoke-exit-after 8 >"$2/tray.log" 2>&1 &
tray=$!
name=""
for _ in $(seq 50); do
  name="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
    org.freedesktop.DBus.ListNames 2>/dev/null | grep -o "org.kde.StatusNotifierItem-$tray-[0-9]*" || true)"
  [ -n "$name" ] && break
  sleep 0.1
done
[ -n "$name" ] || { echo "FAIL: no StatusNotifierItem name for pid $tray" >&2; cat "$2/tray.log" >&2; exit 1; }
echo "tray: registered $name"
pgrep -P "$tray" -x gpuviewer >/dev/null || { echo "FAIL: no recorder child" >&2; exit 1; }
echo "tray: recorder child running"
"$3/assert-no-inet.sh" gpuviewer-tray "$tray" $(pgrep -P "$tray" || true) || { kill "$tray"; exit 1; }
wait "$tray"
code=$?
[ "$code" = 0 ] || { echo "FAIL: gpuviewer-tray exited $code" >&2; cat "$2/tray.log" >&2; exit 1; }
echo "tray: exited 0 after --smoke-exit-after"
EOF
dbus-run-session -- bash "$scratch/tray.sh" "$bindir" "$scratch" "$tools"

# The tray's child recorded and stopped cleanly: the stop mark is in the db.
db="$XDG_DATA_HOME/gpuviewer/history-mock.db"
"$bindir/gpuviewer" report --json --mock --db "$db" --since 5m | grep -q '"recording_stopped"' \
  || { echo "FAIL: the tray's recording has no stop mark" >&2; exit 1; }
echo "tray: recording carries its stop mark"
echo "smoke: OK"
