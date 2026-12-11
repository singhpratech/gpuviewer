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
mkdir -p "$c"/{fdinfo_amd,fdinfo_intel,gpu_metrics,sysfs_amd,sysfs_intel,proc_meta,host_proc,kmsg_xid,ndjson_hello,ndjson_frame,config_toml,gpvr,gpvr_rows,apple_parse,wddm_instance,timespec,gui_settings,doctor_parse,ipc_text,wddm_capture,pci_ids,proc_env}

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

printf 'NAME="Ubuntu"\nPRETTY_NAME="Ubuntu 24.04.1 LTS"\nID=ubuntu\n' >"$c/doctor_parse/os-release"
grab /etc/os-release "$c/doctor_parse/os-release-here"
printf '<?xml version="1.0"?><plist><dict>\n\t<key>ProductBuildVersion</key>\n\t<string>24C101</string>\n\t<key>ProductVersion</key>\n\t<string>15.2</string>\n</dict></plist>\n' \
  >"$c/doctor_parse/systemversion-plist"
printf '\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\r\n    CurrentBuild    REG_SZ    26100\r\n    CurrentBuildNumber    REG_SZ    26100\r\n    DisplayVersion    REG_SZ    24H2\r\n    ProductName    REG_SZ    Windows 10 Pro\r\n    UBR    REG_DWORD    0xa2d\r\n' \
  >"$c/doctor_parse/reg-query"
printf 'boolean true\n' >"$c/doctor_parse/name-has-owner"

printf 'autostart: on\n' >"$c/ipc_text/autostart"
printf '4242-1699999000000-1700000000000\n77-x-1700000000001\n' >"$c/ipc_text/signal-notes"

printf 'pdh|0|\\GPU Engine(*)\\Utilization Percentage|pid_1001_luid_0x00000000_0x0000C739_phys_0_eng_3_engtype_3D|0x00000000|12.5\npdh|3|\\GPU Adapter Memory(*)\\Dedicated Usage|luid_0x00000000_0x0000C739_phys_0|0x00000000|1048576\n' \
  >"$c/wddm_capture/pdh"
printf 'adapter|0|0x10de|0x2757|0|0x0000c739|17179869184|8589934592|0000:01:00.0|NVIDIA GeForce RTX 4090 Laptop GPU\nperf|0|451|0|8001000000|-\n' \
  >"$c/wddm_capture/adapters"

# pci_ids: 4 bytes = (vendor, device) u16 LE, 1 flag byte (bit 0: also read it as a file
# under a root, bits 2+: which of the three paths; bit 1: a second vendor for the excerpt),
# then the database. Synthetic with decoys, plus each vendor's block from this machine's
# database when it has one (a world-readable, public file: no personal data).
pci_hdr() { printf "\\x$1\\x$2\\x$3\\x$4\\x$5"; }
{
  pci_hdr 86 80 a0 a7 03
  printf '# comment\n10de  NVIDIA Corporation\n\t2684  AD102 [GeForce RTX 4090]\n'
  printf '8086  Intel Corporation\n\t56a0  DG2 [Arc A770]\n\ta7a0  Raptor Lake-P [Iris Xe Graphics]\n'
  printf '\t\t1043 1e5f  subsystem decoy\n\ta7a1  decoy after\n'
  printf '1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t744c  Navi 31 [Radeon RX 7900 XT/7900 XTX]\n'
  printf 'C 03  Display controller\n\t00  VGA compatible controller\n'
} >"$c/pci_ids/synthetic"
{ pci_hdr 02 10 4c 74 06; printf '8086\tIntel\n\ta7a0\tRaptor Lake-P\n1002  AMD\n\t744c  Navi 31\n8086  again\n'; } \
  >"$c/pci_ids/tabs-and-repeats"
for db in /usr/share/hwdata/pci.ids /usr/share/misc/pci.ids /usr/share/pci.ids; do
  [ -r "$db" ] || continue
  # Each block cut to its GPU families' device lines: the whole Intel block is ~430 KiB,
  # past the 64 KiB max_len run-all.sh gives this target.
  { pci_hdr 86 80 a0 a7 07; awk '/^8086 /{p=1} /^8087 /{p=0} p' "$db" |
      grep -E $'^8086 |^\t(a7|56|7d|46|64|e2)' || true; } >"$c/pci_ids/system-8086"
  { pci_hdr 02 10 4c 74 05; awk '/^1002 /{p=1} /^1003 /{p=0} p' "$db" |
      grep -E $'^1002 |^\t(74|15|73|67)' || true; } >"$c/pci_ids/system-1002"
  break
done

# proc_env: 1 byte picks a secret-named key to plant (>= 96: none), then a synthetic
# environ — never this machine's /proc/self/environ (it would put real values in the
# corpus).
printf '\xffHOME=/home/u\0PATH=/usr/bin:/bin\0HF_TOKEN=hf_x\0DATABASE_URL=postgres://u:pw@db/x\0LANG=C.UTF-8\0' \
  >"$c/proc_env/plain"
printf '\x02CUDA_VISIBLE_DEVICES=0\0NO_EQUALS\0A=b\tc\x1b[2J\0' >"$c/proc_env/planted"

for d in "$c"/*; do echo "$(ls "$d" | wc -l) seeds  $d"; done
