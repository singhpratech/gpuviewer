#!/usr/bin/env bash
# Run every cargo-fuzz target for a bounded time each (nightly toolchain + cargo-fuzz).
#
# usage: fuzz/run-all.sh [seconds-per-target=20] [target...]
#
# The deep targets (gpvr, gpvr_rows, proc_meta: a whole SQLite file, hostile rows in a
# valid store, and five /proc formats behind one input) get DEEP_FACTOR (default 8)
# times the budget, at least 30 s — at 4 s they barely left their seeds. Each must also
# report new coverage (libFuzzer's final `stat::new_units_added` > 0): a deep target
# that explores nothing means the harness is rejecting its inputs, and fails the run.
# Run from the repository root after fuzz/seed-corpora.sh. A crash leaves its input in
# fuzz/artifacts/<target>/ and fails the run; reproduce with
#   cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<crash-file>
# then add a regression test in the crate that owns the parser (the in-tree `mod fuzz`
# suites or the crate's tests/) before fixing it, and commit the input under
# fuzz/regressions/<target>/ — every run replays those (a harness bug's input too).
set -euo pipefail

secs="${1:-20}"
shift || true
cd fuzz
targets=("$@")
[ ${#targets[@]} -gt 0 ] || mapfile -t targets < <(cargo +nightly fuzz list)

# Bigger inputs only where the format needs them: a .gpvr is a whole SQLite file.
max_len() {
  case "$1" in
    gpvr) echo 262144 ;;
    ndjson_frame | sysfs_amd | sysfs_intel | pci_ids) echo 65536 ;;
    *) echo 8192 ;;
  esac
}

is_deep() {
  case "$1" in
    gpvr | gpvr_rows | proc_meta) return 0 ;;
    *) return 1 ;;
  esac
}

budget() {
  if is_deep "$1"; then
    local b=$((secs * ${DEEP_FACTOR:-8}))
    [ "$b" -ge 30 ] || b=30
    echo "$b"
  else
    echo "$secs"
  fi
}

failed=()
log="$(mktemp)"
trap 'rm -f "$log"' EXIT
for t in "${targets[@]}"; do
  mkdir -p "corpus/$t" "artifacts/$t"
  b="$(budget "$t")"
  echo "=== $t (${b}s)"
  # Committed regression inputs (fuzz/regressions/<target>/: every past crash) are
  # replayed first on every run; new units still land in corpus/<target>/ only.
  dirs=("corpus/$t")
  [ -d "regressions/$t" ] && dirs+=("regressions/$t")
  if ! cargo +nightly fuzz run -O "$t" "${dirs[@]}" -- \
      -max_total_time="$b" -max_len="$(max_len "$t")" -rss_limit_mb=4096 \
      -timeout=10 -print_final_stats=1 >"$log" 2>&1; then
    failed+=("$t")
  fi
  tail -n 25 "$log"
  if is_deep "$t"; then
    units="$(sed -n 's/^stat::new_units_added:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$log" | tail -1)"
    if [ -z "$units" ] || [ "$units" -eq 0 ]; then
      echo "::error::$t added no new coverage in ${b}s (new_units_added=${units:-missing}) — the harness is not exploring" >&2
      failed+=("$t")
    else
      echo "$t: $units new coverage units in ${b}s"
    fi
  fi
  # A crash leaves its input behind even when the exit status is lost.
  if compgen -G "artifacts/$t/*" >/dev/null; then
    failed+=("$t")
  fi
done

# Scratch dirs the targets made (`gpv-fuzz-<pid>` in the temp dir, `gpv-fuzz-rows-<pid>`
# on /dev/shm): each target reaps dead ones at start, which leaves the LAST run's
# behind — reap them here too, so a finished run leaves nothing in RAM-backed tmpfs.
for d in /dev/shm/gpv-fuzz-rows-* "${TMPDIR:-/tmp}"/gpv-fuzz-*; do
  [ -d "$d" ] || continue
  pid="${d##*-}"
  case "$pid" in '' | *[!0-9]*) continue ;; esac
  [ -d "/proc/$pid" ] || rm -rf -- "$d"
done

if [ ${#failed[@]} -gt 0 ]; then
  echo "FUZZ FAILURES: ${failed[*]} (inputs under fuzz/artifacts/)" >&2
  exit 1
fi
echo "all ${#targets[@]} targets ran (${secs}s each, deep targets longer) without a finding"
