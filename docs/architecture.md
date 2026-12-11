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
                    ksni on Linux, tray-icon + tao on Windows/macOS); re-broadcasts that
                    stream to local viewers over a per-user socket / named pipe
gpuviewer-gui       iced desktop app: live data from the tray's stream when it serves the
                    same source, else its own `gpuviewer --json --no-persist` child;
                    history read-only; starts gpuviewer-tray, which owns the recording
```

## One collector, many viewers

While `gpuviewer-tray` runs, its `gpuviewer --json` child is the only process polling the
GPUs. The tray re-broadcasts that child's NDJSON v1 lines — byte for byte, never
re-encoded — to local subscribers, and the desktop app subscribes instead of starting a
second collector of its own (`crates/tray/src/{broadcast,endpoint}.rs`,
`crates/gui/src/livesource.rs`).

- **Endpoint.** Linux/macOS: a Unix domain socket, `live.sock` (`live-mock.sock` for a
  `--mock` tray), in `$XDG_RUNTIME_DIR/gpuviewer/` on Linux when that is set, else in
  `<temp dir>/gpuviewer-<uid>/` (on macOS `$TMPDIR`, which is already per-user) — or,
  when another user squatted that shared-temp path, the user's own
  `<data dir>/gpuviewer/run/` (`gpuviewer_ipc::resolve_state_dir`). This is
  session state, like the tray's instance lock beside it, so it stays out of the
  history-db resolver and the tray keeps its no-path-dependency rule. Windows: a named pipe,
  `\\.\pipe\gpuviewer-live-<user SID>[-mock]`.
- **Handshake.** Every connection starts with one line,
  `{"v":1,"type":"hello","source":"gpuviewer-tray","version":…,"pid":…,"mock":…,"db":…,"interval_ms":…}`
  (`db`/`interval_ms` are `null` when the tray uses gpuviewer's defaults). That is an
  additive v1 line: generic consumers ignore an unknown `"type"`. Next comes the tray's
  latest frame, so a viewer paints at once instead of waiting up to a backed-off 10 s
  tick, and then every line as the child prints it.
- **When the GUI uses it.** Only while the tray owns the recording (the default; the GUI's
  `--no-tray` keeps its own recording child), and only when the hello matches: the same
  flavor (simulated vs real — never mixed), the same history database (`db: null` means
  gpuviewer's default for that flavor, as resolved in the GUI's environment), and a
  sampling interval at least as fast as the window asks for. Anything else and the window
  runs its own `--no-persist` child, as before. The header says which: **live via tray**,
  or **live, own collector**, with a tooltip giving the reason. While on its own child the
  window probes the endpoint every 5 s (30 s after a mismatch). The GUI starts the tray at
  boot, so its first seconds run on its own child; it hands over when the tray answers,
  killing that child (it was `--no-persist`, so nothing is lost) without a restart banner.
  When the tray's stream ends (the tray quit, or dropped the window as slow) the window
  reconnects at once, else falls back to its own child. A cached frame the window has
  already shown is never folded twice.
- **Back-pressure.** Each subscriber has its own writer thread and a bounded queue (64
  lines). Publishing is a non-blocking `try_send`. A subscriber whose queue is full is
  dropped on the spot, and any single write blocked for 5 s ends that subscriber too. A
  stuck viewer can therefore never stall the tray's stdout reader, and so never the
  recorder child behind its pipe. A dropped viewer reconnects and repaints from the latest
  frame. At most 16 viewers are served at once.

**Threat model.** The stream carries what `gpuviewer --json` prints: device telemetry and
per-process rows, including process names, users, and (redacted) command lines. That
belongs to the user who runs the tray, and to nobody else on the machine. The design keeps
it local and per-user, and it refuses to be fooled by another local user:

- *No network.* There is no TCP listener and no address to bind. The Windows pipe sets
  `PIPE_REJECT_REMOTE_CLIENTS`.
- *Disclosure to other local users.* Unix: the directory is created 0700 and must be a real
  directory (not a symlink) owned by the tray's uid. A loose mode on our own directory is
  tightened, and one owned by anyone else is refused, never used. The socket is chmod 0600,
  and every accepted peer's uid is checked (`SO_PEERCRED` / `getpeereid`) and refused unless
  it matches. Windows: the pipe gets an explicit security descriptor. Its owner and its only
  ACE are the current user's SID. The default named-pipe DACL is not used because it also
  grants Everyone read access.
- *Spoofing (a fake tray feeding the window invented numbers).* The GUI checks again from
  its end before trusting a byte. Unix: the directory must be private and ours, the socket
  must be a socket owned by our uid, and the server's peer uid must be ours. Windows: the
  pipe's owner SID must equal ours. A squatter that created the name first owns its own pipe
  and cannot make us its owner. The tray creates its first instance with
  `FILE_FLAG_FIRST_PIPE_INSTANCE`, so on a squatted name it refuses to serve rather than
  joining someone else's pipe. The GUI opens the pipe at Identification QoS, so a server
  can never impersonate it.
- *Stale endpoints.* A crashed tray's socket file is removed by the next tray only when it
  is a socket owned by us and a connect to it is refused. A live endpoint, or anything that
  is not a socket, is never touched. The GUI treats a leftover file as "no tray".
- *Out of scope.* Root/Administrator, and other processes running as the same user, can
  already read the GPU state and `/proc` directly. The endpoint grants them nothing new.
  An endpoint-mismatch in the GUI only ever falls back to polling for itself; it never
  shows another source's data.

**Measured** (2026-12-09). Setup: one Linux laptop with 20 threads and an RTX 4090 Laptop
GPU; release builds; default 1 s interval; the GUI under Xvfb with a private D-Bus
session; scratch data and runtime directories. Each run is 30 s of CPU time (utime+stime
from `/proc`), taken after a 12 s warm-up so the GUI has already handed over to the tray.
Figures are percent of one core, summed over the tray, its child, the GUI, and the GUI's
child where one exists:

| run | before (0.3.0 at 61a9ec0) | after |
|---|---|---|
| real GPU, run 1 | 12.3% (tray child 5.2, GUI child 5.7, GUI 1.4) | 7.2% (tray child 5.8, GUI 1.5, no GUI child) |
| real GPU, run 2 | 12.9% (tray child 5.9, GUI child 5.9, GUI 1.1) | 6.7% (tray child 5.8, GUI 0.8, no GUI child) |
| `--mock` | 1.50% (each child 0.03, GUI 1.4) | 1.53% (tray child 0.07, GUI 1.4) |

With real GPUs the second NVML poller is gone, which saves about 5.5 points of one core.
With `--mock` the simulated child costs almost nothing, so there is nothing to save, and
the difference is noise. Other builds were running on the machine at the same time. The
GUI's own figure is for software rendering under Xvfb.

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

## Unsafe

Every crate root denies `clippy::undocumented_unsafe_blocks` and `unsafe_op_in_unsafe_fn`:
each unsafe operation sits in its own `unsafe {}` block with a `// SAFETY:` comment, and
each `unsafe fn` states its caller contract under `# Safety`. `gpuviewer-gui` and
`gpuviewer-history` forbid `unsafe` outright (history outside tests). The inventory, by
reason — all of it is calls into OS interfaces, none is a performance trick:

| where | what the unsafe is for |
|---|---|
| `core/src/apple/{cf,ioreport,iokit}.rs` | CoreFoundation, IOKit and the private `libIOReport` (via `dlopen2`): raw CF pointers, Get/Create-rule ownership, one `Send` impl for the IOReport sampler |
| `core/src/wddm.rs`, `core/src/wddm/{pdh,adapters}.rs` | Windows PDH counters, DXGI adapter enumeration, D3DKMT queries, `OpenProcess`/`QueryFullProcessImageNameW` |
| `core/src/nvidia.rs` | one call: `nvmlDeviceGetRemappedRows` through its raw symbol (nvml-wrapper exposes no safe wrapper) |
| `core/src/nvidia/extras.rs` | two calls through raw symbols nvml-wrapper wraps nowhere: `nvmlDeviceGetMarginTemperature` (a versioned out-struct) and `nvmlDeviceGetJpgUtilization`/`nvmlDeviceGetOfaUtilization` (two out-ints); a symbol the loaded driver lacks reads as `driver_too_old`, never a failure |
| `core/src/proc_signal.rs` | `pidfd_open`/`pidfd_send_signal`/`kill`, `getpid`/`geteuid`, macOS `proc_pidinfo` for the start-time identity check (the TUI `K` / GUI end-process path) |
| `core/src/proc_meta.rs` | `sysconf(_SC_PAGESIZE)`, `sysconf(_SC_CLK_TCK)` |
| `core/src/proc_env.rs` | `geteuid`: a process's environment is read only when its owner is the caller (the `e` environment view) |
| `ipc/src/{unix,win}.rs` | `geteuid`, the socket peer-uid query, Windows SID/ACL and pipe-owner checks |
| `tray/src/{endpoint,autostart,supervisor}.rs` | the Windows named pipe (owner+DACL, overlapped writes), the HKCU Run key, sending SIGTERM to the child |
| `tui/src/{signals,app/run}.rs` | signal-hook handler registration (SIGTERM/SIGINT/SIGHUP/SIGXFSZ), writing the terminal-restore sequence to fd 1 from the second-signal exit, `poll(2)` on stdin, `isatty` |
| `tui/src/doctor.rs` | glibc's `gnu_get_libc_version` and reading its static C string (`CStr::from_ptr`) for the `doctor` platform line |
| tests and examples only | `core/tests/nvml_stub/stub.rs` (the C-ABI NVML stub), `core/src/apple/tests.rs` (CF objects handed to the parser), `core/examples/macos_probe.rs` (the manual IOReport/IOKit capture), `history/src/tests.rs` (env vars), `tui/tests/launch_artifacts.rs` (a pty pair and `setrlimit` for the hang-up and `ulimit -f` tests), `tui/tests/no_network.rs` (a pty pair to drive the interactive TUI while its sockets are sampled) |

`crates/tui/tests/code_quality.rs` fails when a file gains `unsafe` without a row here,
or a row names a file that no longer has any.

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
- key screens are pinned by goldens: the TUI's exact cell text plus a style digest
  (`crates/tui/tests/goldens/`), the GUI's pixel hash under tiny-skia
  (`crates/gui/tests/goldens/`); `UPDATE_GOLDENS=1` re-records them after an intended
  change, and the diff is reviewed like code;
- a recording session SIGKILLed at random points, repeatedly, must leave a database that
  passes `quick_check`, holds no row outside the time the sessions ran, and makes the
  next session narrate the unclean end (`launch_artifacts.rs`);
- CI runs on Linux, Windows and macOS on every pull request and push to main, with clippy on each leg, guards the
  test counts of every target so a cfg gate cannot silently drop a suite, verifies every
  crate's package by building it, and launches the real GUI and tray on each OS's desktop
  (on Linux: the window must be mapped and the tray's StatusNotifierItem registered).

### Deep checks (daily and on every code PR, `.github/workflows/deep-checks.yml`)

| check | covers | does not cover |
|---|---|---|
| **cargo-fuzz** (`fuzz/`, 22 targets, ~20 s each daily and 4 s each on every pull request and push to main (`fuzz-smoke` in ci.yml); `fuzz/run-all.sh` — the deep targets `gpvr`, `gpvr_rows` and `proc_meta` get 8× that, at least 30 s, and FAIL the run when libFuzzer reports no new coverage: on 2026-12-10, 32 s each added 24, 139 and 1,029 units) | every parser that reads input from outside the process: amdgpu and i915/xe fdinfo, AMD `gpu_metrics`, the whole AMD and Intel sysfs backends over mutated fixture trees (hwmon, DPM tables, throttle reasons, the Intel frequency table, and a `pci.ids` the harness adds to each tree), the system `pci.ids` on its own (`pci_ids`: lookup, the root-dir read, and the `doctor --capture` excerpt, which must resolve every captured id as the whole database does — the target found that it did not, 2026-12-11), a process's `/proc/<pid>/environ` as the environment view redacts it (`proc_env`: a second pass must find no secret the first left visible — it found nested URLs and five-segment JWEs shown, both fixed with regression tests), `/proc` stat/status/cmdline/cgroup/statm/meminfo, `/etc/passwd`, kmsg Xid lines, the tray handshake, NDJSON frames/events/reports as both the GUI and the tray decode them, `config.toml` and the GUI settings file (render → parse round trip), `--since`/`--until` time specs (never resolved into the future), `.gpvr` files through every read the UIs make (byte-level, plus `gpvr_rows`: hostile ROWS in a valid store: in 60 s from an empty corpus on 2026-12-09, 249 exec/s and 226 new coverage units, against 53 exec/s and 1 new unit for the byte-level target on the same loaded machine), the IOReport/PerformanceStatistics parse layer, PDH instance names and the captured `wddm` adapter/PDH text, the doctor's OS-version readers (`/etc/os-release`, `sw_vers`, `ver`), the tray's `--autostart` answer and the signal-note file names; crash inputs replay from `fuzz/regressions/` | NVML and the Windows/macOS OS APIs themselves (FFI — no input format to mutate); SQLite's C is linked but not coverage-instrumented |
| **Miri** (daily, and on every pull request and push to main in ci.yml's `miri` job) | core's pure parser unit tests: proc_meta, host, kmsg, amd, intel (fixture trees read with isolation off), apple's parse layer, wddm's PDH grammar, absence reasons, the model; cmdline/process-name redaction, the PCIe cadence rule, terminal sanitizing; the ipc handshake; there also the tray's NDJSON folding (`gpuviewer_ipc::status`), the GUI's NDJSON decoder (`gpuviewer_core::wire`) and settings file (`gpuviewer_ipc::gui_settings`), and the TUI library's config.toml, time-spec and OS-version parsers (their seeded loops run 200 iterations under Miri, `MIRI_SCALED_ITERS`) | anything behind FFI — NVML (dlopen), SQLite (so none of `gpuviewer-history`'s reads; its decode layer is covered by ASan and the `.gpvr` fuzz target instead), `/dev/kmsg`, the live backends, iced (the GUI test binary cannot start under Miri: tiny-xlib's load-time `ctor` dlopens libX11 — which is why its parsers moved into core/ipc); the fixed-seed `mod fuzz` loops (too slow interpreted) |
| **AddressSanitizer** (nightly, `-Zbuild-std`) | every core and history test, with the bundled SQLite compiled `-fsanitize=address` too — so the rusqlite boundary, the `.gpvr` mutation suite, the recorder and its writer thread run instrumented | the GUI and tray (their tests run uninstrumented); NVML (not present on CI) |
| **ThreadSanitizer** (every pull request and push to main, ci.yml `tsan`; nightly, `-Zbuild-std`, SQLite built `-fsanitize=thread`) | the history writer thread (`BackgroundRecorder`: bounded queue, shedding, sync/drop grace) and the tray's broadcast hub (per-viewer writer threads) | the collector tick loop and the GUI (not run under TSan) |
| **75-minute soak** (`GPV_SOAK_GROWTH_FROM=62 tools/soak.sh 75 --mock`) | tray + recorder child + GUI on Xvfb + TUI on a pty: fails if any process dies (its log tail is printed) or grows its RSS >25% from minute 62 to the end — after the TUI's 30-minute ring and the GUI's 60-minute live window have filled, which is growth by design | real GPUs (the 75-minute real-hardware soak is in [`performance.md`](performance.md)) |

Before the targets went into CI they ran 4 minutes each locally (2026-12-09): from
~10,000 executions for the `.gpvr` target (each one a whole SQLite file) to 90 million
for `gpu_metrics`, with no crash, hang or out-of-memory. The two targets added after that
(`timespec`, `gui_settings`) ran 4 minutes each too — 41 million and 6.4 million
executions, no finding — and the 14 earlier ones re-ran 30 s each on the final tree. On the
same day Miri passed the 137 selected core parser tests plus the ipc handshake, and ASan
passed every core and history test (with SQLite instrumented), both locally with the
exact commands the workflow runs. One defect came out of the
extended `.gpvr` mutation suite instead: a `meta.data_source` cell planted as a BLOB or
integer made the store's flavor check return an error instead of "unknown" — fixed, with
`hostile_meta_value_reads_as_unknown` pinning it.

Real-hardware checks are a manual pre-release checklist:
[`release-checklist.md`](release-checklist.md); performance evidence from real hardware
is in [`performance.md`](performance.md).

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
  rollups or events first) and narrates it as `recording_degraded`. At exit the collector
  waits for the writer at most once (30 s), and the stop mark says whether the tail was
  written; a writer that missed that grace gets only one more second, so a hung disk
  cannot hold exit for minutes. The tray kills a child that has not stopped after 5 s
  (25 s on Windows); the lost stop mark is then narrated as an unclean end by the next
  session. Disk use per day is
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
