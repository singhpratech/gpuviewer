# gpuviewer architecture

How gpuviewer is built, what each backend reads, and how it got here. The decision records
behind every choice are in [`research/04-synthesis.md`](research/04-synthesis.md) and
[`design/cross-platform.md`](design/cross-platform.md).

## The workspace

```
gpuviewer-core      trait GpuBackend (nvtop's vtable, translated to Rust)
                    ├─ nvidia: nvml-wrapper (runtime dlopen, never hard-linked)
                    │          + on Windows: per-process fill from the shared PDH snapshot
                    ├─ amd:    sysfs/hwmon/gpu_metrics(v1.0–v3.0)/fdinfo (zero library deps)
                    ├─ intel:  fdinfo (i915 + xe dialects) + sysfs
                    ├─ wddm:   Windows cross-vendor (DXGI + PDH + D3DKMT — OS surfaces only)
                    ├─ apple:  macOS device-level (Metal + IOKit PerformanceStatistics +
                    │          IOReport via dlopen — the private tiers hardware-unverified)
                    └─ mock:   deterministic simulation (CI + demo; no GPU required)
gpuviewer-history   RAM rings (live window) → 10s/1m SQLite rollups + event log
gpuviewer-tui       ratatui — live · overview · timeline · replay, process ledger,
                    story feed + report · demo · export (.gpvr) · view · config
                    (+ --json mode, --once snapshot)
gpuviewer-tray      tray icon supervising `gpuviewer --json` (reads the NDJSON contract;
                    ksni on Linux, tray-icon + tao on Windows/macOS)
gpuviewer-gui       iced desktop app: live data from a `gpuviewer --json --no-persist` child,
                    history read-only; starts gpuviewer-tray, which owns the recording
```

Built in Rust, with an all-Rust dependency tree apart from the bundled SQLite. Missing
drivers degrade gracefully, `NOT_SUPPORTED` is a normal per-metric outcome, and the tool
tries hard not to out-consume what it monitors (adaptive polling; the low-power cadence is
shown in the footer).

## What is in the binary

- **Backends:** NVIDIA (NVML, runtime-loaded — never hard-linked), AMD (sysfs/hwmon +
  versioned `gpu_metrics` throttle decoders v1.0–v3.0, including the MI300 residency
  counters, + fdinfo with the standardized `drm-resident-*` keys and media engines), Intel
  (fdinfo in both the i915 and xe dialects + sysfs, xe card→pkg power fallback), Windows
  (NVML device truth + PDH per-process fill, joined by LUID↔PCI match; cross-vendor WDDM
  through PDH, DXGI and D3DKMT), macOS Apple Silicon (Metal, plus utilization and in-use
  memory from IOKit and GPU power and clock from IOReport), deterministic mock fallback.
  Devices are deduped across backends by PCI address; NVML registers first, so it claims
  NVIDIA boards ahead of the WDDM backend.
- **Always-on recording:** SQLite (WAL) 10s/1m rollups + an append-only event log, with
  per-process rollups (memory, util, CPU%, container identity and redacted command line
  when knowable), retention sweeps, and corrupt-database quarantine. A rollup bucket that
  is re-opened by a restart inside the same minute is merged, not overwritten. Raw 1 Hz
  samples never touch disk — the live window rides in RAM rings.
- **Timeline overview:** the whole recording as solid strips, 1h–7d zoom, peak-per-column
  (labeled as such), event lane, time cursor with nearest-event readout, `Enter` drills into
  replay at the cursor. Gaps stay blank.
- **Scroll-back replay:** `r` from the live view, or `Enter` on any event in the story feed
  to jump straight to it; scrub by 10s/5m; works on your real history, the demo, and
  exported recordings.
- **Narrated events (20 kinds):** throttle onset/recovery with clock deltas, process
  attach/exit with freed VRAM, VRAM-pressure ETA, idle gap, suspected hang, CPU spillover,
  NVIDIA Xid errors from the kernel log, uncorrectable ECC errors, power-limit changes, a
  PCIe link stuck below its generation under load, host suspend, collector stall
  self-reports, device lost/returned, recording started/stopped/degraded, history reset.
- **Task manager:** sortable, filterable process table with stable selection, a
  recently-exited section, an all-GPUs list, and a per-process detail popup (lifetime,
  peaks, sparklines, device energy while it ran, rewind to first sighting); multi-GPU
  overview; device info panel; the per-GPU "why" badge.
- **Metrics:** util, VRAM, power vs limit, temperatures (edge, plus junction/memory where
  exposed), clocks, fan % and rpm, P-state, memory-controller busy, encoder/decoder,
  PCIe link, ECC, voltage, Intel per-engine split (render/copy/video/compute, when every
  client is visible); per-process user and start time on Linux; host CPU and RAM.
- **Subcommands and sinks:** `report` (plain-text digest, or `--json`), `demo` (pre-seeded
  incident), `export`/`view` (shareable `.gpvr` incident files that replay anywhere),
  `doctor` (what this build can see here), `--json` (NDJSON contract v1 with JSON Schema
  and a conformance test that runs the built binary), `--once` (plain-text snapshot),
  `config`, the `--on-event` command sink, adaptive idle backoff.

## How it is tested

CI has no GPUs, by design, so the whole suite runs on any machine:

- a deterministic mock backend implements the same trait as the real ones, and every
  history, event and UI test runs against it;
- the sysfs/fdinfo collectors read committed fixture trees, and the AMD `gpu_metrics`
  decoders are tested against decoy-laden binary blobs for every struct revision;
- the NDJSON contract has a conformance suite that runs the built binary against the spec;
- the CLI is pinned by tests that run the real binary hermetically, including signal
  storms, a full disk via `ulimit -f`, and a terminal that hangs up;
- every parser has a fixed-seed fuzz test, and both front-ends have torture tests that
  render every screen at sizes from 1×1 up with 0 to 16 hostile devices;
- CI runs on Linux, Windows and macOS on every push, with clippy on each leg, and guards
  the test counts so a cfg gate cannot silently drop a suite.

Real-hardware checks are a manual pre-release checklist:
[`release-checklist.md`](release-checklist.md).

## Roadmap

- **Windows** reads device truth from NVML and per-process VRAM/util from the Windows GPU
  performance counters — the numbers NVML architecturally cannot see under WDDM, which is
  where Task Manager misleads. The cross-vendor WDDM backend covers AMD and Intel (and
  NVIDIA without NVML) over the same counters plus DXGI and D3DKMT. It compiles and passes
  its tests in CI; it has not yet been validated on a real Windows machine.
- **macOS Apple Silicon** reads device-level telemetry through Metal, IOKit's
  PerformanceStatistics and IOReport (the last two unverified on real hardware until the
  release check passes). Per-process GPU attribution is prohibited by the OS for
  third-party tools, so the UI says so and blames the OS rather than going quiet.
- **Scale:** store writes run on a dedicated writer thread behind a bounded queue
  (`crates/history/src/writer.rs`), so the 10-second boundary that completes 80,000
  per-process rows at 16 GPUs × 5,000 processes no longer runs inside a collection tick.
  A writer that falls behind sheds the oldest pending per-process rows (never device
  rollups or events first) and narrates it as `recording_degraded`. Disk use per day is
  measured in [`guide.md`](guide.md#retention-and-where-history-lives).
- **Next:** a Prometheus exporter, multi-host views, a signed macOS `.app`, and
  vendor-depth Windows AMD/Intel beyond what the WDDM counters expose.

Deliberately not chasing: fan/OC control (LACT owns it), a daemon/client split
("always-on" means by virtue of normal use), cluster views, and eBPF causal tracing (we
hand off to profilers: "idle gap at 02:14:31 — if recurring, capture a trace").

## The journey

This project was built research-first, and the research is in the repo:

1. **Study the field before writing code.** [`research/`](research/) holds the June-2026
   evidence — the market gap, every competitor's actual capabilities (with issue numbers),
   the vendor API minefield, and the stack decision record
   ([`04-synthesis.md`](research/04-synthesis.md)). The architecture wasn't guessed; it
   was argued in writing.
2. **Learn from other people's scars.** No vendor SDK is hard-linked because soname churn
   broke btop on AMD twice. NVML is loaded by its versioned name (`libnvidia-ml.so.1`)
   because the bare `.so` only exists with the CUDA toolkit installed. Polling is adaptive
   because monitoring tools have kept GPUs awake (bottom #1291) and broken GFXOFF. WSL2's
   per-process wall is detected and explained because crashing on it is a known trap
   (nvtop #459).
3. **Mock-first, so everything is testable.** The full suite passes on machines with no
   GPU.
4. **Ship the recorder, then the narrator, then the time machine.** History rollups came
   first, then the event engine with the facts-vs-likely contract, then scroll-back replay,
   then `.gpvr` export, the zoomed-out timeline, the task manager, and in 0.3 the tray and
   the desktop app — each layer riding on the one before it.
5. **Then try to break it.** Before 0.3.0, two dedicated passes attacked the store (kill
   -9, disk full, corrupt and read-only files, clock steps, DST), the signal handling, every
   parser, and every screen and flag. Each defect found was fixed with a regression test
   that fails without the fix.
