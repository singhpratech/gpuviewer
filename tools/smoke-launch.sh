#!/usr/bin/env bash
# Launch smoke test for the desktop binaries on Linux: proves gpuviewer-gui really opens
# (and maps) a window and gpuviewer-tray really registers its StatusNotifierItem on a
# D-Bus session — the two things iced_test and the unit tests never exercise — and that
# both then exit cleanly via --smoke-exit-after. Then the DEFAULT path (no --no-tray):
# the window starts the tray, switches to its stream, and the tray keeps recording after
# the window closes.
#
# usage: tools/smoke-launch.sh [bindir=target/release]
# Needs: xvfb-run, xdotool, xwininfo (x11-utils), xwd (x11-apps), python3,
# dbus-run-session, dbus-send.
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
grep -q "smoke OK: window opened: yes" "$2/gui.log" \
  || { echo "FAIL: the GUI did not report an opened window and a live frame" >&2; cat "$2/gui.log" >&2; exit 1; }
echo "gui: exited 0 after --smoke-exit-after ($(grep -o 'smoke OK.*' "$2/gui.log"))"
EOF
tools="$(cd "$(dirname "$0")" && pwd)"
xvfb-run -a -s "-screen 0 1440x900x24" bash "$scratch/gui.sh" "$bindir" "$scratch" "$tools"

# --- GUI dialogs on the CPU renderer: no black blocks over an open modal ---------------
# tiny-skia (what renderer.rs picks on a machine with only a software adapter) once
# re-blended drop shadows unclipped on every partial redraw, so within seconds the About
# box and the shortcut list sat under black rectangles (theme::SHADOWS). iced_test
# renders offscreen, one whole frame, and cannot see it: this dumps the REAL window after
# several live ticks and fails when more than 1% of it is black (it was ~20%).
cat >"$scratch/modal.sh" <<'EOF'
set -u
ICED_BACKEND=tiny-skia "$1/gpuviewer-gui" --mock --no-tray --about --smoke-exit-after 25 \
  >"$2/gui-modal.log" 2>&1 &
gui=$!
w=""
for _ in $(seq 100); do
  w="$(xdotool search --onlyvisible --class gpuviewer-gui 2>/dev/null | head -1 || true)"
  [ -n "$w" ] && break
  sleep 0.1
done
[ -n "$w" ] || { echo "FAIL: no gpuviewer-gui window for the modal check" >&2; kill "$gui"; exit 1; }
check() { # name: dump the window and judge its black share
  xwd -id "$w" -silent >"$2/$1.xwd" || { echo "FAIL: xwd of the $1 dialog" >&2; exit 1; }
  share="$(python3 "$3/xwd-dark-share.py" "$2/$1.xwd")"
  echo "modal: $1 dialog on tiny-skia, black share $share"
  python3 -c "import sys; sys.exit(float('$share') > 0.01)" \
    || { echo "FAIL: the $1 dialog is drawn over with black blocks on tiny-skia" >&2; kill "$gui"; exit 1; }
}
sleep 6
check about "$2" "$3"
xdotool windowfocus --sync "$w"
xdotool key Escape
sleep 0.5
xdotool key question
sleep 6
check shortcuts "$2" "$3"
wait "$gui" || { echo "FAIL: gpuviewer-gui (modal check) exited non-zero" >&2; cat "$2/gui-modal.log" >&2; exit 1; }
EOF
xvfb-run -a -s "-screen 0 1440x900x24" bash "$scratch/modal.sh" "$bindir" "$scratch" "$tools"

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

# --- the DEFAULT path: no --no-tray -------------------------------------------------
# What a user gets from the menu entry: the window starts gpuviewer-tray detached, the
# tray's child records and re-broadcasts, and the window subscribes to that stream once
# the hello matches ("live via tray") instead of polling the GPUs a second time. Then
# the window closes and the tray keeps recording (its core promise) until it is asked
# to quit; the stop mark proves a clean end.
rm -f "$db" "$db-wal" "$db-shm"
cat >"$scratch/default.sh" <<'EOF'
set -u
"$1/gpuviewer-gui" --mock --smoke-exit-after 25 >"$2/gui-default.log" 2>&1
code=$?
[ "$code" = 0 ] || { echo "FAIL: gpuviewer-gui (default path) exited $code" >&2; cat "$2/gui-default.log" >&2; exit 1; }
grep -q "smoke OK: window opened: yes; live source: live via tray" "$2/gui-default.log" \
  || { echo "FAIL: the window never switched to the tray's stream" >&2; cat "$2/gui-default.log" >&2; exit 1; }
echo "default: $(grep -o 'smoke OK.*' "$2/gui-default.log")"
tray="$(cat "$XDG_RUNTIME_DIR/gpuviewer/tray-mock.pid" 2>/dev/null || true)"
[ -n "$tray" ] || { echo "FAIL: the window did not leave a tray running" >&2; exit 1; }
sock="$XDG_RUNTIME_DIR/gpuviewer/live-mock.sock"
[ -S "$sock" ] || { echo "FAIL: no tray endpoint at $sock" >&2; exit 1; }
echo "default: tray pid $tray still running after the window closed, endpoint $sock"
# Recording continued after the window closed: doctor judges it from fresh rows.
sleep 12
"$1/gpuviewer" doctor --mock | grep -q "recording     live" \
  || { echo "FAIL: the recording did not continue after the window closed" >&2; "$1/gpuviewer" doctor --mock >&2; exit 1; }
echo "default: recording still live after the window closed"
kill -TERM "$tray"
for _ in $(seq 100); do kill -0 "$tray" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$tray" 2>/dev/null; then echo "FAIL: the tray ignored SIGTERM" >&2; exit 1; fi
exit 0
EOF
dbus-run-session -- xvfb-run -a -s "-screen 0 1440x900x24" bash "$scratch/default.sh" "$bindir" "$scratch"
"$bindir/gpuviewer" report --json --mock --db "$db" --since 5m | grep -q '"recording_stopped"' \
  || { echo "FAIL: the default path's recording has no stop mark" >&2; exit 1; }
echo "default: recording carries its stop mark"
echo "smoke: OK"
