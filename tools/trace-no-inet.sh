#!/usr/bin/env bash
# "No network calls", traced: every socket/connect/bind/send syscall the collector, the
# interactive TUI (in a pty, driven through the overview, info panel, help, timeline and
# replay), the tray (with its recorder child) and the GUI (with its own collector child)
# make is recorded with `strace -f`, and any AF_INET/AF_INET6/AF_PACKET one fails the run.
# tools/assert-no-inet.sh samples /proc and can miss a socket opened and closed between
# samples; a syscall trace cannot. A control run (bash's /dev/tcp) proves the checker
# sees an inet socket, and the GUI and tray traces must show their local (AF_UNIX) ones
# — an empty trace proves nothing. execve is traced too, so every trace must show the
# gpuviewer binary it was meant to follow actually ran under it.
#
# usage: tools/trace-no-inet.sh <dir with gpuviewer, gpuviewer-tray, gpuviewer-gui>
# Needs: strace, script (util-linux), timeout, xvfb-run, dbus-run-session.
set -euo pipefail
bindir="$(cd "$1" && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
export XDG_DATA_HOME="$scratch/data" XDG_CONFIG_HOME="$scratch/config" XDG_RUNTIME_DIR="$scratch/run"
export HOME="$scratch/home" GPUVIEWER_BIN="$bindir/gpuviewer"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
trace=(strace -f -qq -e signal=none -e trace=execve,socket,socketpair,connect,bind,sendto,sendmsg -o)

# inet_calls <trace file>: the offending lines, if any.
inet_calls() {
  grep -E 'socket\(AF_(INET|INET6|PACKET)\b|sa_family=AF_(INET|INET6|PACKET)\b' "$1" || true
}

# Control: the checker must flag a real inet socket.
"${trace[@]}" "$scratch/control" bash -c 'exec 3<>/dev/tcp/127.0.0.1/9' 2>/dev/null || true
[ -n "$(inet_calls "$scratch/control")" ] \
  || { echo "FAIL: the control's inet socket was not seen — the trace check is blind" >&2; exit 1; }

"${trace[@]}" "$scratch/collector" "$bindir/gpuviewer" --json --once --mock >/dev/null
"${trace[@]}" "$scratch/doctor" "$bindir/gpuviewer" doctor --mock >/dev/null
# The interactive TUI, recording, in a real pty (`script`): overview, info panel, help,
# the timeline, a drill into replay, back to live, quit. Only `q` ends it — a key that
# never landed is the timeout's 124, not a pass.
TERM=xterm-256color timeout 60 "${trace[@]}" "$scratch/tui" \
  script -qfec "stty cols 120 rows 40; exec '$bindir/gpuviewer' --mock" /dev/null \
  < <(sleep 4; printf 'o'; sleep 0.5; printf 'o'; sleep 0.5; printf 'i'; sleep 0.5
      printf 'i?'; sleep 0.5; printf '?t'; sleep 1; printf '\r'; sleep 1; printf 'r'
      sleep 1; printf 'q') \
  >"$scratch/tui.screen" 2>&1 || { echo "FAIL: the traced TUI did not quit on 'q' (rc $?)" >&2; exit 1; }
for view in TIMELINE REPLAY; do
  grep -aq "$view" "$scratch/tui.screen" \
    || { echo "FAIL: the traced TUI never drew $view — the keys did not reach it" >&2; exit 1; }
done
xvfb-run -a -s "-screen 0 1280x800x24" \
  "${trace[@]}" "$scratch/gui" "$bindir/gpuviewer-gui" --mock --no-tray --smoke-exit-after 10 \
  >"$scratch/gui.log" 2>&1 || { cat "$scratch/gui.log" >&2; exit 1; }
dbus-run-session -- \
  "${trace[@]}" "$scratch/tray" "$bindir/gpuviewer-tray" --mock --smoke-exit-after 8 \
  >"$scratch/tray.log" 2>&1 || { cat "$scratch/tray.log" >&2; exit 1; }

fail=0
for t in collector doctor tui gui tray; do
  bad="$(inet_calls "$scratch/$t")"
  local_calls="$(grep -c 'AF_UNIX' "$scratch/$t" || true)"
  procs="$(cut -d' ' -f1 "$scratch/$t" | sort -u | grep -c . || true)"
  if [ -n "$bad" ]; then
    echo "FAIL: $t made network syscalls:" >&2
    echo "$bad" >&2
    fail=1
  else
    echo "$t: $local_calls AF_UNIX calls from $procs processes, no inet socket"
  fi
done
for t in gui tray; do
  grep -q 'AF_UNIX' "$scratch/$t" \
    || { echo "FAIL: the $t trace shows no local socket either — the trace is blind" >&2; fail=1; }
done
# The TUI, GUI and tray traces must have followed their children (the TUI under
# `script`, the collector, X/D-Bus helpers) — and the TUI's must show gpuviewer itself.
for t in tui gui tray; do
  [ "$(cut -d' ' -f1 "$scratch/$t" | sort -u | wc -l)" -ge 2 ] \
    || { echo "FAIL: the $t trace did not follow its children" >&2; fail=1; }
done
grep -q "execve(\"$bindir/gpuviewer\"" "$scratch/tui" \
  || { echo "FAIL: the tui trace never saw gpuviewer start under script" >&2; fail=1; }
exit "$fail"
