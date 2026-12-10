#!/usr/bin/env bash
# Run every cargo-fuzz target for a bounded time each (nightly toolchain + cargo-fuzz).
#
# usage: fuzz/run-all.sh [seconds-per-target=20] [target...]
# Run from the repository root after fuzz/seed-corpora.sh. A crash leaves its input in
# fuzz/artifacts/<target>/ and fails the run; reproduce with
#   cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<crash-file>
# then add a regression test in the crate that owns the parser (the in-tree `mod fuzz`
# suites or the crate's tests/) before fixing it.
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
    ndjson_frame | sysfs_amd | sysfs_intel) echo 65536 ;;
    *) echo 8192 ;;
  esac
}

failed=()
for t in "${targets[@]}"; do
  mkdir -p "corpus/$t" "artifacts/$t"
  echo "=== $t (${secs}s)"
  if ! cargo +nightly fuzz run -O "$t" "corpus/$t" -- \
      -max_total_time="$secs" -max_len="$(max_len "$t")" -rss_limit_mb=4096 \
      -timeout=10 -print_final_stats=1 2>&1 | tail -n 25; then
    failed+=("$t")
  fi
  # `cargo fuzz run` exits non-zero on a crash, but a pipeline only sees tail's status.
  if compgen -G "artifacts/$t/*" >/dev/null; then
    failed+=("$t")
  fi
done

if [ ${#failed[@]} -gt 0 ]; then
  echo "FUZZ FAILURES: ${failed[*]} (inputs under fuzz/artifacts/)" >&2
  exit 1
fi
echo "all ${#targets[@]} targets ran ${secs}s each without a finding"
