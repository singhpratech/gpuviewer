#!/usr/bin/env bash
# Launch smoke test for the AppImage's DESKTOP routes (release.yml, Linux job) — the
# routes tools/smoke-release-assets.sh never reaches (it only asks the CLI route for
# --version):
#
# 1. `--tray`: the tray under a private D-Bus session, through AppRun's run_and_hold,
#    exits 0 via --smoke-exit-after (a failed icon exits 1 under the flag) and its
#    recording carries a stop mark.
# 2. no arguments with a display: AppRun opens gpuviewer-gui — a visible window of class
#    gpuviewer-gui appears under Xvfb. The window (its _NET_WM_PID) and the tray it
#    started (its pid note) are then asked to quit (SIGTERM) — only these, never by
#    name — and AppRun, which holds while anything runs from the image, exits.
#
# usage: tools/smoke-launch-appimage.sh <gpuviewer-<ver>-x86_64.AppImage>
# Needs: xvfb-run, xdotool, xwininfo (x11-utils), dbus-run-session. No FUSE: the image
# runs with APPIMAGE_EXTRACT_AND_RUN=1, as on GitHub runners.
# Hermetic: XDG_DATA_HOME / XDG_RUNTIME_DIR / XDG_CONFIG_HOME point into a scratch dir.
set -euo pipefail

img="${1:?usage: tools/smoke-launch-appimage.sh <AppImage>}"
img="$(cd "$(dirname "$img")" && pwd)/$(basename "$img")"
[ -f "$img" ] || { echo "missing $img" >&2; exit 1; }
chmod +x "$img"
scratch="$(mktemp -d)"
# A desktop session may mount portal/gvfs FUSE dirs into XDG_RUNTIME_DIR; never let their
# cleanup decide the verdict.
trap 'rm -rf "$scratch" 2>/dev/null || true' EXIT
export XDG_DATA_HOME="$scratch/data" XDG_CONFIG_HOME="$scratch/config" XDG_RUNTIME_DIR="$scratch/run"
export APPIMAGE_EXTRACT_AND_RUN=1
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
cd "$scratch"

# --- 1. the --tray route -------------------------------------------------------------
dbus-run-session -- "$img" --tray --mock --smoke-exit-after 8 >"$scratch/tray.log" 2>&1 \
  || { echo "FAIL: AppImage --tray exited $?" >&2; cat "$scratch/tray.log" >&2; exit 1; }
"$img" report --json --mock --since 5m | grep -q '"recording_stopped"' \
  || { echo "FAIL: the AppImage tray's recording has no stop mark" >&2; exit 1; }
echo "appimage --tray: exited 0 after --smoke-exit-after, stop mark recorded"

# --- 2. the default (no-argument) route opens the GUI ---------------------------------
cat >"$scratch/default.sh" <<'EOF'
set -u
"$1" >"$2/default.log" 2>&1 &
app=$!
found=""
for _ in $(seq 300); do
  found="$(xdotool search --onlyvisible --class gpuviewer-gui 2>/dev/null | head -1 || true)"
  [ -n "$found" ] && break
  kill -0 "$app" 2>/dev/null || break
  sleep 0.1
done
if [ -z "$found" ]; then
  echo "FAIL: the AppImage's default route opened no gpuviewer-gui window within 30 s" >&2
  cat "$2/default.log" >&2
  kill "$app" 2>/dev/null
  exit 1
fi
xwininfo -id "$found" | grep -q "Map State: IsViewable" || { echo "FAIL: window not viewable" >&2; exit 1; }
echo "appimage (no args): window $found mapped, title: $(xdotool getwindowname "$found")"
gui="$(xdotool getwindowpid "$found")"
# The tray the window started (no --mock: tray.pid, not the --tray route's tray-mock.pid):
# give it a moment to write its pid note.
tray=""
for _ in $(seq 100); do
  tray="$(cat "$XDG_RUNTIME_DIR/gpuviewer/tray.pid" 2>/dev/null || true)"
  [ -n "$tray" ] && kill -0 "$tray" 2>/dev/null && break
  tray=""
  sleep 0.1
done
[ -n "$tray" ] || { echo "FAIL: the AppImage's window left no tray pid note" >&2; kill -TERM "$gui"; exit 1; }
echo "appimage (no args): gui pid $gui, tray pid $tray — asking both to quit"
kill -TERM "$gui" "$tray"
for _ in $(seq 60); do kill -0 "$app" 2>/dev/null || break; sleep 1; done
if kill -0 "$app" 2>/dev/null; then
  echo "FAIL: AppRun still holding 60 s after its programs were asked to quit" >&2
  kill "$app" 2>/dev/null; exit 1
fi
echo "appimage (no args): AppRun exited once its programs did"
EOF
dbus-run-session -- xvfb-run -a -s "-screen 0 1440x900x24" bash "$scratch/default.sh" "$img" "$scratch"
echo "smoke-launch-appimage: OK"
