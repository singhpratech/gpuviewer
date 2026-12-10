#!/usr/bin/env bash
# Long-running soak of the whole 0.3 stack, sampled once a minute: the recording tray
# (gpuviewer-tray) and its collector child (`gpuviewer --json`, THE recorder), the desktop
# GUI (gpuviewer-gui, subscribed to the tray's live stream) and a TUI (`gpuviewer`, its
# own collector, live-only beside the tray — exactly the "TUI opened beside the tray" case).
#
# usage: tools/soak.sh [minutes=120] [--mock] [--no-gui] [--no-tui] [--out DIR]
#                      [--retention-divisor N]
#
#   --mock     simulated GPUs instead of this machine's real ones
#   --retention-divisor N   TEST KNOB: exports GPV_TEST_RETENTION_DIVISOR=N to the recorder,
#              dividing every retention window AND the ~hourly prune cadence by N (96 →
#              10s detail kept 30 min, a prune every 30 s), so a soak of an hour really
#              DELETES rows; the summary then reports the row counts and db size before
#              and after the first deleting prune. Never a real recording's setting.
#   --no-gui   skip the GUI (no Xvfb needed)        --no-tui  skip the TUI (no `script`)
#   GPV_SOAK_MAX_GROWTH_PCT=N  fail when a process's RSS grew more than N% from the
#              baseline minute to the end. GPV_SOAK_GROWTH_FROM=M (default 2, past the
#              warm-up) is that baseline: the LIVE windows fill first — the TUI's ring holds
#              1,800 samples per device (30 min at a 1 s cadence), the GUI keeps 60 min of
#              frames — and filling them is growth by design, not a leak. Gate a soak on
#              growth only from a minute after they are full.
#   --out DIR  where samples.csv / summary.md / the recording land (default: a mktemp dir)
#
# Linux only (reads /proc). Needs dbus-run-session (the tray's SNI icon registers on a
# PRIVATE session bus, so nothing appears on your panel), xvfb-run for the GUI and
# util-linux `script` for the TUI's pty. Hermetic: XDG_DATA_HOME, XDG_RUNTIME_DIR and
# XDG_CONFIG_HOME point into the scratch dir, so your real history, a running tray and
# your config.toml are never touched.
#
# Output (in DIR):
#   samples.csv  minute,role,pid,cpu_pct_last_interval,rss_kib,hwm_kib,threads,fds,
#                db_bytes,wal_bytes,rows_10s,rows_proc,oldest_10s_age_s
#                (the last three on the collector row, when sqlite3 is installed)
#                one row per process per sample; cpu_pct is the share of ONE core over the
#                interval since the previous sample (from /proc/<pid>/stat utime+stime)
#   summary.md   per role: warm-up (first 60 s) and steady-state CPU, RSS at start / end /
#                max; the db and WAL size at the end; row counts and prunes observed
#   data/        the recording itself
#
# What it covers: RSS growth over hours (a leak shows as a monotonic climb past warm-up),
# the hourly retention prune (PRUNE_EVERY_FLUSHES ≈ 360 ten-second buckets — a 2 h run
# crosses it twice) and SQLite's WAL auto-checkpoints (every ~1000 pages; counted from the
# main db file growing, see summary.md). What it does
# not: suspend/resume (CI cannot suspend), or a db at its 48 h/30 d retention steady
# state (crates/history/tests/db_growth.rs measures growth per day instead).
set -euo pipefail

minutes=120 mock=0 gui=1 tui=1 out="" divisor=1
while [ $# -gt 0 ]; do
  case "$1" in
    --mock) mock=1 ;;
    --no-gui) gui=0 ;;
    --no-tui) tui=0 ;;
    --out) out="$2"; shift ;;
    --retention-divisor) divisor="$2"; shift ;;
    [0-9]*) minutes="$1" ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

bindir="${GPV_BIN_DIR:-target/release}"
for b in gpuviewer gpuviewer-tray gpuviewer-gui; do
  [ -x "$bindir/$b" ] || {
    echo "build first: cargo build --release -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui ($bindir/$b missing)" >&2
    exit 1
  }
done
bindir="$(cd "$bindir" && pwd)"
command -v dbus-run-session >/dev/null || { echo "dbus-run-session is required" >&2; exit 1; }
[ "$gui" = 0 ] || command -v xvfb-run >/dev/null || { echo "xvfb-run is required (or --no-gui)" >&2; exit 1; }
[ "$tui" = 0 ] || command -v script >/dev/null || { echo "script is required (or --no-tui)" >&2; exit 1; }

[ -n "$out" ] || out="$(mktemp -d)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
export XDG_DATA_HOME="$out/data" XDG_CONFIG_HOME="$out/config" XDG_RUNTIME_DIR="$out/run"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME"
mkdir -m 0700 -p "$XDG_RUNTIME_DIR"
unset GPUVIEWER_BIN
export GPUVIEWER_BIN="$bindir/gpuviewer"
if [ "$divisor" != 1 ]; then
  export GPV_TEST_RETENTION_DIVISOR="$divisor"
else
  unset GPV_TEST_RETENTION_DIVISOR
fi

src=()
db="$XDG_DATA_HOME/gpuviewer/history.db"
if [ "$mock" = 1 ]; then
  src=(--mock)
  db="$XDG_DATA_HOME/gpuviewer/history-mock.db"
fi

procs=()    # the measured processes themselves
wrappers=() # dbus-run-session / xvfb-run / script: they exit (and reap their daemons) after
cleanup() {
  # SIGTERM = the tested clean-shutdown path (stop marks land). Only the real processes:
  # the wrappers then exit on their own and take their dbus-daemon / Xvfb with them.
  local p alive
  for p in "${procs[@]}"; do kill -TERM "$p" 2>/dev/null || true; done
  for _ in $(seq 300); do
    alive=0
    for p in "${procs[@]}" "${wrappers[@]}"; do kill -0 "$p" 2>/dev/null && alive=1; done
    [ "$alive" = 0 ] && break
    sleep 0.1
  done
  for p in "${procs[@]}" "${wrappers[@]}"; do kill -KILL "$p" 2>/dev/null || true; done
  # Close the TUI's FIFO. NOT `exec 9>&- 2>/dev/null`: an `exec` with no command applies
  # EVERY redirection to the shell itself, so that sent the rest of the script's stderr —
  # every FAIL verdict below — to /dev/null, and CI's soak failed with no reason shown.
  exec 9>&- || true
}
trap cleanup EXIT

# The tray on a private session bus; the shell `exec`s it so the recorded pid IS the tray.
dbus-run-session -- sh -c 'echo $$ > "$1"; shift; exec "$@"' sh "$out/tray.pid" \
  "$bindir/gpuviewer-tray" "${src[@]}" >"$out/tray.log" 2>&1 &
wrappers+=($!)
for _ in $(seq 50); do [ -s "$out/tray.pid" ] && break; sleep 0.1; done
tray="$(cat "$out/tray.pid")"
procs+=("$tray")

child=""
for _ in $(seq 100); do
  child="$(pgrep -P "$tray" -x gpuviewer || true)"
  [ -n "$child" ] && break
  sleep 0.1
done
[ -n "$child" ] || { echo "the tray did not start its collector child; see $out/tray.log" >&2; exit 1; }

gui_pid=""
if [ "$gui" = 1 ]; then
  xvfb-run -a -s "-screen 0 1440x900x24" sh -c 'echo $$ > "$1"; shift; exec "$@"' sh \
    "$out/gui.pid" "$bindir/gpuviewer-gui" "${src[@]}" >"$out/gui.log" 2>&1 &
  wrappers+=($!)
  for _ in $(seq 100); do [ -s "$out/gui.pid" ] && break; sleep 0.1; done
  gui_pid="$(cat "$out/gui.pid")"
  procs+=("$gui_pid")
fi

tui_pid=""
if [ "$tui" = 1 ]; then
  # A pty of a fixed size. script's stdin is a FIFO this shell holds open on fd 9 (an EOF
  # would end the session); closing fd 9 in cleanup releases it.
  mkfifo "$out/tui.in"
  exec 9<>"$out/tui.in"
  script -qfec \
    "stty rows 50 cols 160; echo \$\$ > '$out/tui.pid'; exec '$bindir/gpuviewer' ${src[*]}" \
    /dev/null <"$out/tui.in" >/dev/null 2>"$out/tui.log" &
  wrappers+=($!)
  for _ in $(seq 100); do [ -s "$out/tui.pid" ] && break; sleep 0.1; done
  tui_pid="$(cat "$out/tui.pid")"
  procs+=("$tui_pid")
fi

hz="$(getconf CLK_TCK)"
ticks() { awk '{ sub(/.*\) /, ""); print $12 + $13 }' "/proc/$1/stat" 2>/dev/null || echo 0; }
status_kib() { awk -v k="$2:" '$1 == k { print $2 }' "/proc/$1/status" 2>/dev/null || echo 0; }
fsize() { stat -c %s "$1" 2>/dev/null || echo 0; }

roles=(tray collector)
rpids=("$tray" "$child")
[ -n "$gui_pid" ] && { roles+=(gui); rpids+=("$gui_pid"); }
[ -n "$tui_pid" ] && { roles+=(tui); rpids+=("$tui_pid"); }

declare -A last
for i in "${!roles[@]}"; do last[$i]="$(ticks "${rpids[$i]}")"; done
last_t="$(date +%s.%N)"

echo "minute,role,pid,cpu_pct,rss_kib,hwm_kib,threads,fds,db_bytes,wal_bytes,rows_10s,rows_proc,oldest_10s_age_s" >"$out/samples.csv"
# Row counts through a READ-ONLY connection (WAL readers never block the recorder).
rows() {
  command -v sqlite3 >/dev/null && [ -f "$db" ] || { echo ",,"; return; }
  sqlite3 -separator , "file:$db?mode=ro" \
    "SELECT (SELECT count(*) FROM samples_10s), (SELECT count(*) FROM processes_10s), (SELECT CAST(strftime('%s','now') AS INTEGER) - min(bucket_ms) / 1000 FROM samples_10s)" \
    2>/dev/null || echo ",,"
}
sample() { # $1 = minute label
  local now dt
  now="$(date +%s.%N)"
  dt="$(awk -v a="$last_t" -v b="$now" 'BEGIN { print b - a }')"
  for i in "${!roles[@]}"; do
    local p="${rpids[$i]}" t
    if [ ! -d "/proc/$p" ]; then
      echo "$1,${roles[$i]},$p,DEAD,,,,,," >>"$out/samples.csv"
      continue
    fi
    t="$(ticks "$p")"
    local extra=",,"
    [ "${roles[$i]}" = collector ] && extra="$(rows)"
    printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,%s\n' "$1" "${roles[$i]}" "$p" \
      "$(awk -v a="${last[$i]}" -v b="$t" -v hz="$hz" -v dt="$dt" 'BEGIN { printf "%.3f", (b-a)/hz/dt*100 }')" \
      "$(status_kib "$p" VmRSS)" "$(status_kib "$p" VmHWM)" "$(status_kib "$p" Threads)" \
      "$(ls "/proc/$p/fd" 2>/dev/null | wc -l)" "$(fsize "$db")" "$(fsize "$db-wal")" \
      "$extra" >>"$out/samples.csv"
    last[$i]="$t"
  done
  last_t="$now"
}

echo "soak: ${minutes} min, $([ "$mock" = 1 ] && echo mock || echo real) GPUs, out=$out" >&2
echo "  tray=$tray collector=$child gui=${gui_pid:--} tui=${tui_pid:--}" >&2
sleep 60
sample 1 # the warm-up minute (1 s cadence before the idle backoff engages)
for m in $(seq 2 "$minutes"); do
  sleep 60
  sample "$m"
  # The collector child is replaced if it dies; a replacement would hide a crash — say so.
  now_child="$(pgrep -P "$tray" -x gpuviewer || true)"
  if [ "$now_child" != "$child" ]; then
    echo "minute $m: collector child changed ($child -> ${now_child:-none}) — see $out/tray.log" >&2
    child="$now_child"
    rpids[1]="${child:-0}"
  fi
done

# Clean stop first (stop marks), THEN read the recording.
cleanup
trap - EXIT

{
  echo "# gpuviewer soak — $(date -u +%Y-%m-%dT%H:%MZ)"
  echo
  echo "${minutes} min, $([ "$mock" = 1 ] && echo "mock (3 simulated GPUs)" || echo "this machine's GPUs"), $(uname -sr), $(nproc) CPUs."
  echo
  echo "| process | warm-up CPU (min 1) | steady CPU (min 2..end, mean) | RSS min 2 | RSS end | RSS max | peak (VmHWM) |"
  echo "|---|---|---|---|---|---|---|"
  awk -F, 'NR > 1 && $4 == "DEAD" { if (!($2 in dead)) dead[$2] = $1; seen_dead[$2] = 1 }
    NR > 1 && $4 != "DEAD" {
      r = $2
      if ($1 == 1) { warm[r] = $4 }
      else { s[r] += $4; n[r]++; if (!(r in r2)) r2[r] = $5; rend[r] = $5 }
      if ($5 > rmax[r]) rmax[r] = $5
      if ($6 > hwm[r]) hwm[r] = $6
      seen[r] = 1; order[r] = (r in order) ? order[r] : NR
    }
    END {
      for (r in seen)
        printf "| %s | %.2f%% | %.2f%% | %.1f MiB | %.1f MiB | %.1f MiB | %.1f MiB |\n", r, warm[r], (n[r] ? s[r]/n[r] : 0), r2[r]/1024, rend[r]/1024, rmax[r]/1024, hwm[r]/1024
      # A process that died still gets its row: a role silently missing from the table
      # is how the CI soak once hid a GUI that never started.
      for (r in seen_dead)
        printf "| %s | DEAD from minute %d | | | | | |\n", r, dead[r]
    }' "$out/samples.csv" | sort
  echo
  echo "db at end: $(( $(fsize "$db") / 1024 )) KiB (+ WAL $(( $(fsize "$db-wal") / 1024 )) KiB at the last sample before shutdown: $(tail -1 "$out/samples.csv" | cut -d, -f10) B)"
  if command -v sqlite3 >/dev/null; then
    echo
    echo "rows: $(sqlite3 "file:$db?mode=ro" "SELECT 'samples_10s=' || (SELECT count(*) FROM samples_10s) || ', samples_1m=' || (SELECT count(*) FROM samples_1m) || ', processes_10s=' || (SELECT count(*) FROM processes_10s) || ', events=' || (SELECT count(*) FROM events)" 2>&1)"
    echo
    echo "session marks: $(sqlite3 "file:$db?mode=ro" "SELECT group_concat(kind, ' ') FROM (SELECT kind FROM events WHERE kind LIKE 'recording_%' ORDER BY ts_ms)" 2>&1)"
  fi
  echo
  # Writes land in the WAL and reach the main file only at a checkpoint, so the main file
  # growing between samples is a checkpoint. (The WAL's own size is no signal: SQLite
  # reuses the file at its high-water size instead of truncating it.) A checkpoint that
  # only rewrites existing pages does not grow the file, hence "at least".
  echo "WAL checkpoints seen (main db file grew between samples): at least $(awk -F, 'NR > 1 && $2 == "collector" && $9 != "" { if (prev != "" && $9 > prev) c++; prev = $9 } END { print c + 0 }' "$out/samples.csv")"
  every=$(( 360 / divisor )); [ "$every" -ge 1 ] || every=1
  echo "retention prunes due: $(( minutes * 6 / every )) (one per $every ten-second buckets)"
  if [ "$divisor" != 1 ]; then
    echo
    echo "TEST KNOB: GPV_TEST_RETENTION_DIVISOR=$divisor (10s detail kept $(( 48 * 60 / divisor )) min, 1m rows and events $(( 30 * 24 * 60 / divisor )) min)."
    # A prune deleted 10s rows once the count stops GROWING (the recorder writes one row
    # per device per 10 s): at a short cadence (÷96 = every 30 s) the deletes are
    # continuous, so the count plateaus rather than falls — and the oldest row's age stays
    # pinned at the retention window while the run goes on. Deleted ≈ written − present,
    # with written = rows at the first sample + rows_per_min × minutes since.
    awk -F, -v keep_s="$(( 48 * 3600 / divisor ))" 'NR > 1 && $2 == "collector" && $11 != "" {
        if (first == "") { first = $11; fm = $1 }
        if (prev != "" && $11 <= prev && !held) {
          printf "first deleting prune between minute %d and %d: samples_10s %d -> %d (stopped growing), processes_10s %d -> %d, oldest 10s row %d s -> %d s (window %d s), collector RSS %.1f -> %.1f MiB, db %d -> %d KiB + WAL %d -> %d KiB\n", pm, $1, prev, $11, pp, $12, pa, $13, keep_s, prss/1024, $5/1024, pdb/1024, $9/1024, pwal/1024, $10/1024
          held = 1
          if (pm > fm) grow = (prev - first) / (pm - fm)
        }
        prev = $11; pp = $12; pm = $1; pa = $13; prss = $5; pdb = $9; pwal = $10; last = $0
      }
      END {
        if (!held) print "no prune deleted a 10s row during the run"
        split(last, f, ",")
        printf "at the last sample: samples_10s %d, processes_10s %d, oldest 10s row %d s old, collector RSS %.1f MiB\n", f[11], f[12], f[13], f[5]/1024
        if (held && grow > 0)
          printf "10s rows deleted by pruning by the end: about %d (written ~%d at %.1f/min from minute %d, %d present)\n", first + grow * (pm - fm) - f[11], first + grow * (pm - fm), grow, fm, f[11]
      }' "$out/samples.csv"
  fi
} >"$out/summary.md"
cat "$out/summary.md"

# Verdicts (what the scheduled CI soak gates on): nothing died, and — when
# GPV_SOAK_MAX_GROWTH_PCT is set — no process's RSS grew by more than that from minute 2
# (past warm-up) to the end.
# Every verdict goes to stderr AND to summary.md (CI appends that to the job summary).
status=0
verdict() { echo "$*" >&2; echo "$*" >>"$out/summary.md"; }
dead_roles="$(awk -F, 'NR > 1 && $4 == "DEAD" && !($2 in d) { d[$2] = $1; print $2 " " $1 }' "$out/samples.csv")"
if [ -n "$dead_roles" ]; then
  while read -r role minute; do
    verdict "FAIL: $role died during the soak (first seen dead at minute $minute)."
    log="$out/$role.log"
    [ "$role" = collector ] && log="$out/tray.log"
    if [ -s "$log" ]; then
      verdict "  last lines of $(basename "$log"):"
      tail -n 15 "$log" | sed 's/^/    /' | while IFS= read -r l; do verdict "$l"; done
    else
      verdict "  ($(basename "$log") is empty)"
    fi
  done <<<"$dead_roles"
  status=1
fi
if [ -n "${GPV_SOAK_MAX_GROWTH_PCT:-}" ]; then
  from="${GPV_SOAK_GROWTH_FROM:-2}"
  if [ "$from" -ge "$minutes" ]; then
    verdict "FAIL: GPV_SOAK_GROWTH_FROM=$from leaves no minutes to judge in a $minutes-minute soak"
    status=1
  fi
  growth="$(awk -F, -v pct="$GPV_SOAK_MAX_GROWTH_PCT" -v from="$from" 'NR > 1 && $4 != "DEAD" && $1 >= from {
        if (!($2 in first)) { first[$2] = $5; fm[$2] = $1 }
        last[$2] = $5; lm[$2] = $1
      }
      END {
        for (r in first) {
          g = first[r] ? (last[r] - first[r]) * 100 / first[r] : 0
          printf "%s %s RSS %d -> %d KiB from minute %d to %d (%+.1f%%, limit %s%%)\n", (last[r] > first[r] * (1 + pct / 100)) ? "FAIL:" : "ok:", r, first[r], last[r], fm[r], lm[r], g, pct
        }
      }' "$out/samples.csv" | sort)"
  while IFS= read -r l; do [ -n "$l" ] && verdict "$l"; done <<<"$growth"
  grep -q '^FAIL:' <<<"$growth" && status=1
fi
exit "$status"
