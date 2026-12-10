#!/usr/bin/env bash
# Build fuzz/corpus/<target>/ seed inputs from the committed fixtures plus a few real
# artifacts (an NDJSON stream, a `report --json`, an exported .gpvr). Seeds are generated,
# never committed: libFuzzer grows the corpus itself, and fixtures stay the one source.
#
# usage: fuzz/seed-corpora.sh [gpuviewer-binary=target/release/gpuviewer]
# Run from the repository root. Idempotent (rewrites the seed files it owns).
set -euo pipefail

bin="${1:-target/release/gpuviewer}"
[ -x "$bin" ] || { echo "build first: cargo build --release -p gpuviewer-tui ($bin missing)" >&2; exit 1; }
fx=crates/core/tests/fixtures
c=fuzz/corpus
mkdir -p "$c"/{fdinfo_amd,fdinfo_intel,gpu_metrics,sysfs_amd,sysfs_intel,proc_meta,host_proc,kmsg_xid,ndjson_hello,ndjson_frame,config_toml,gpvr,gpvr_rows,apple_parse,wddm_instance,timespec,gui_settings}

n=0
for f in "$fx"/amd-*/proc/*/fdinfo/*; do
  n=$((n + 1)); cp "$f" "$c/fdinfo_amd/seed-$n"
done
n=0
for f in "$fx"/intel-*/proc/*/fdinfo/*; do
  n=$((n + 1))
  { printf '\xe8\x03'; cat "$f"; printf '\0'; cat "$f"; } >"$c/fdinfo_intel/seed-$n"
done
n=0
for f in $(find "$fx" -name gpu_metrics | sort); do
  n=$((n + 1)); { printf '\x80'; cat "$f" "$f"; } >"$c/gpu_metrics/seed-$n"
done
# Tree targets: one byte = "fixture i, unmodified"; the fuzzer adds rewrite records.
for i in $(seq 0 15); do
  printf "\\x$(printf %02x "$i")" >"$c/sysfs_amd/seed-$i"
  printf "\\x$(printf %02x "$i")" >"$c/sysfs_intel/seed-$i"
done

# /proc files are mode 0444, and `cp` keeps that: a re-run could then not overwrite the
# seed. `cat` into a removed file writes a normal 0644 one.
grab() { rm -f "$2"; cat "$1" >"$2" 2>/dev/null || rm -f "$2"; }
for f in cmdline cgroup status stat statm; do
  grab "/proc/self/$f" "$c/proc_meta/self-$f"
done
printf 'python\0/opt/venv/bin/train.py\0--api-key\0hunter2\0--lr=3e-4\0' >"$c/proc_meta/argv"
printf '0::/system.slice/docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope\n' \
  >"$c/proc_meta/cgroup-docker"
{ cat /proc/stat; printf '\0'; cat /proc/stat; } >"$c/host_proc/stat"
grab /proc/meminfo "$c/host_proc/meminfo"

printf '4,1234,5678901234,-;NVRM: Xid (PCI:0000:01:00): 79, pid=4521, name=python, GPU has fallen off the bus.\n' \
  >"$c/kmsg_xid/xid79"
printf '6,99,1,-;NVRM: Xid (PCI:0000:c1:00): 13, pid=77, name=train, Graphics SM Warp Exception\n' \
  >"$c/kmsg_xid/xid13"

printf '{"v":1,"type":"hello","source":"gpuviewer-tray","pid":4242,"mock":true,"db":null,"interval_ms":null}\n' \
  >"$c/ndjson_hello/hello"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
XDG_DATA_HOME="$scratch" "$bin" --json --once --mock >"$c/ndjson_frame/once-mock" 2>/dev/null || true
XDG_DATA_HOME="$scratch" "$bin" demo --seed-only >/dev/null 2>&1
demo_db="$scratch/gpuviewer/history-demo.db"
XDG_DATA_HOME="$scratch" "$bin" report --json --db "$demo_db" --since 8h >"$c/ndjson_frame/report" 2>/dev/null || true
XDG_DATA_HOME="$scratch" "$bin" export --db "$demo_db" --since 10m "$c/gpvr/demo-10m.gpvr" >/dev/null 2>&1 || true

printf 'interval_ms = 2000\nchart_style = "solid"\nstory_filter = warnings\nmouse = false\ncolor = never\nno_backoff = true\n' \
  >"$c/config_toml/full"

{
  cat "$fx/ioreport/channels-m2.txt"; printf '\0'
  cat "$fx/ioreport/gpuph-m2.txt"; printf '\0'
  cat "$fx/ioreport/voltage-states9-m2.hex"; printf '\0'
  cat "$fx/ioreport/perfstats-m1.txt"
} >"$c/apple_parse/m2"
{
  cat "$fx/ioreport/channels-paravirt-macos15.txt"; printf '\0\0\0'
  cat "$fx/ioreport/perfstats-paravirt-macos15.txt"
} >"$c/apple_parse/paravirt"

printf 'pid_1234_luid_0x00000000_0x0000C739_phys_0_eng_3_engtype_3D\nluid_0x00000000_0x0000C739_phys_0_eng_0_engtype_VideoDecode\n' \
  >"$c/wddm_instance/instances"

# timespec: 8 bytes of `now` (LE), 3 of zone offset, then the spec.
for spec in 30s 45m 12h 7d 09:30 23:59 00:00 99999999999999999999d; do
  { printf '\x00\x40\x9c\xd5\x9c\x01\x00\x00\x10\x0e\x00'; printf '%s' "$spec"; } \
    >"$c/timespec/$spec"
done

printf '# gpuviewer-gui settings\ntheme = dark\nmemory_units = decimal\ntemperature_units = fahrenheit\ninterval_ms = 2000\nkeep_recording_in_tray = false\ndevice_rail = collapsed\ndrawer = closed\nui_scale = 125%%\n' \
  >"$c/gui_settings/full"

for d in "$c"/*; do echo "$(ls "$d" | wc -l) seeds  $d"; done
