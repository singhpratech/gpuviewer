#!/usr/bin/env bash
# Launch smoke test for the desktop binaries on the runner's NATIVE desktop (Windows,
# macOS) — the counterpart of tools/smoke-launch.sh (Linux: Xvfb + a private D-Bus).
# Used by ci.yml `launch-smoke` over target/release and by release.yml over the unpacked
# release assets, so the GUI-subsystem Windows exes users run (windows_subsystem =
# "windows" only in release builds) are the ones launched.
#
# usage: tools/smoke-launch-native.sh <bindir>
#
# 1. gpuviewer-gui --no-tray: a window opens and a live frame arrives ("smoke OK: window
#    opened: yes"), then a clean exit.
# 2. gpuviewer-tray: its icon is created ("tray icon created"; a failed icon exits 1
#    under --smoke-exit-after), it records, and quits cleanly WITH its stop mark.
# 3. The DEFAULT path (no --no-tray): the window starts the tray detached and switches to
#    its stream ("live via tray"); the tray outlives the window and then — handed
#    --smoke-exit-after through the window's --smoke-tray-exit-after — quits through the
#    menu's clean Quit on its own (Windows has no signal to ask with), adding a stop mark
#    of its own session (counted: step 1's window left one in the same mock db).
#
# Not hermetic: it uses the runner user's default (mock) history and state dirs.
set -euo pipefail

bindir="${1:?usage: tools/smoke-launch-native.sh <bindir>}"
for b in gpuviewer gpuviewer-gui gpuviewer-tray; do
  [ -x "$bindir/$b" ] || [ -x "$bindir/$b.exe" ] || { echo "missing $bindir/$b" >&2; exit 1; }
done
os="$(uname -s)"
case "$os" in
  MINGW* | MSYS* | CYGWIN*) windows=1 ;;
  *) windows=0 ;;
esac
tmp="${RUNNER_TEMP:-$(mktemp -d)}"
logs="$tmp/smoke-logs"
mkdir -p "$logs"
db="$tmp/smoke-tray.db"
rm -f "$db" "$db-wal" "$db-shm"

fail() { echo "::error::$*"; exit 1; }

# Bounded wait without coreutils `timeout` (absent on macOS).
run_bounded() {
  local limit="$1"
  shift
  "$@" &
  local pid=$!
  for _ in $(seq "$limit"); do
    if ! kill -0 "$pid" 2>/dev/null; then
      wait "$pid"
      return $?
    fi
    sleep 1
  done
  kill "$pid" 2>/dev/null || true
  echo "::error::$1 did not exit within ${limit}s"
  return 124
}

# Both find `gpuviewer` as their sibling in $bindir (no GPUVIEWER_BIN: a Git-Bash path
# is not a Windows path).
run_bounded 120 "$bindir/gpuviewer-gui" --mock --no-tray --smoke-exit-after 10 \
  2> "$logs/gui.log" || { cat "$logs/gui.log"; exit 1; }
grep "smoke OK: window opened: yes" "$logs/gui.log" \
  || { cat "$logs/gui.log"; fail "gpuviewer-gui exited 0 without proving a window and a frame"; }

run_bounded 120 "$bindir/gpuviewer-tray" --mock --db "$db" --smoke-exit-after 8 \
  2> "$logs/tray.log" || { cat "$logs/tray.log"; exit 1; }
grep "tray icon created" "$logs/tray.log" \
  || { cat "$logs/tray.log"; fail "gpuviewer-tray exited 0 without creating its icon"; }
"$bindir/gpuviewer" report --json --mock --db "$db" --since 5m | grep -q '"recording_stopped"' \
  || fail "the tray's recording has no stop mark"
echo "tray: icon created, recording stopped cleanly with its stop mark"

stops() {
  { "$bindir/gpuviewer" report --json --mock --since 15m 2>/dev/null || true; } \
    | { grep -o '"recording_stopped"' || true; } | wc -l | tr -d ' '
}
tray_running() {
  if [ "$windows" = 1 ]; then
    tasklist //FI "IMAGENAME eq gpuviewer-tray.exe" | grep -q gpuviewer-tray
  else
    kill -0 "$(cat "${TMPDIR%/}/gpuviewer-$(id -u)/tray-mock.pid" 2>/dev/null)" 2>/dev/null
  fi
}
before="$(stops)"
run_bounded 150 "$bindir/gpuviewer-gui" --mock --smoke-exit-after 30 --smoke-tray-exit-after 75 \
  2> "$logs/gui-default.log" || { cat "$logs/gui-default.log"; exit 1; }
grep "smoke OK: window opened: yes; live source: live via tray" "$logs/gui-default.log" \
  || { cat "$logs/gui-default.log"; fail "the window never switched to the tray's stream"; }
tray_running || fail "no gpuviewer-tray running after the window closed"
if [ "$windows" = 0 ]; then
  state="${TMPDIR%/}/gpuviewer-$(id -u)"
  [ -S "$state/live-mock.sock" ] || fail "no tray endpoint in $state"
fi
echo "default: tray still running after the window closed — waiting for its clean quit"
for _ in $(seq 120); do tray_running || break; sleep 1; done
if tray_running; then
  [ "$windows" = 1 ] && taskkill //F //T //IM gpuviewer-tray.exe
  fail "the window-started tray did not quit through --smoke-exit-after"
fi
after="$(stops)"
echo "default: stop marks before $before, after $after"
[ "$after" -gt "$before" ] || fail "the window-started tray quit without its stop mark"
echo "default: the window-started tray quit cleanly with its stop mark"
echo "smoke-launch-native: OK"
