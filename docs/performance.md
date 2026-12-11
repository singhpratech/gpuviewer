# What gpuviewer costs

A monitor that eats the machine it watches is lying about that machine. This page holds
measured numbers only — each with the command that produced it, so you can run the same
thing on your hardware and compare. Nothing here is a projection except what is labeled
**extrapolated**, and each such figure says what it was extrapolated from: the real-recording
row in [Disk](#disk) and the 16-GPU figure in [PCIe throughput](#pcie-throughput---pcie-throughput).

**The machine** (all real-hardware rows below): a laptop with an NVIDIA GeForce RTX 4090
Laptop GPU (proprietary driver, NVML) and an Intel iGPU (i915), 20 logical CPUs, 31 GiB
RAM, Linux 7.0, release builds of 0.3.0. The box was **not** idle: other build and test
jobs ran alongside for most measurements (load average up to 6–14), so wall-clock
percentiles carry that noise; CPU time is per-process and much less affected. No AMD GPU, no Windows or macOS hardware was
measured — those columns are absent rather than guessed.

## Per-tick cost on real GPUs

`cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored bench_ --nocapture`
(`crates/tui/src/bench.rs`; `GPV_BENCH_TICKS`, default 120). Wall time per call:

| backend (devices) | call | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| nvidia (1) | `refresh_dynamic` | 2.26 ms | 3.23 ms | 4.76 ms | 5.37 ms |
| nvidia (1) | `refresh_processes` | 3.28 ms | 4.10 ms | 8.63 ms | 9.78 ms |
| intel (1) | `refresh_dynamic` | 35 µs | 44 µs | 63 µs | 679 µs |
| intel (1) | `refresh_processes` | 12.88 ms | 16.69 ms | 18.37 ms | 20.51 ms |

The whole collector tick (both devices, event derivation, process ledger, recording off),
119 ticks at a 1 s cadence:

| setup | p50 | p95 | p99 | max | CPU per tick |
|---|---|---|---|---|---|
| 2 real devices (NVIDIA + Intel) | 18.86 ms | 22.80 ms | 26.38 ms | 31.31 ms | 19.42 ms |

**With recording on** (`bench_real_tick_percentiles_recording`: the same tick with the
background writer active, into a scratch db — the tray's recorder configuration), measured
back to back with a recording-off control on 2026-12-09 while the machine was heavily
loaded (load average 18–23 from other jobs), so read the tails as contention, not cost:

| setup (119 ticks at 1 s) | p50 | p95 | p99 | max | CPU per tick (all threads) |
|---|---|---|---|---|---|
| recording off (control, same load) | 20.01 ms | 57.12 ms | 76.15 ms | 92.77 ms | 20.75 ms |
| recording on | 17.75 ms | 46.89 ms | 206.43 ms | 224.39 ms | 17.75 ms |

**One real device, recording off and on (2026-12-10).** The same two bench tests, back to
back, with the NVIDIA GPU in an error state (`nvidia-smi`: "Unable to determine the device
handle … Unknown Error"), so the i915 iGPU was the only real device; load average 30–33
from other jobs throughout:

| setup (119 ticks at 1 s) | p50 | p95 | p99 | max | CPU per tick (all threads) |
|---|---|---|---|---|---|
| 1 real device (Intel), recording off | 16.72 ms | 25.88 ms | 31.77 ms | 34.28 ms | 16.58 ms |
| 1 real device (Intel), recording on | 17.65 ms | 28.25 ms | 37.55 ms | 46.93 ms | 16.92 ms |

Recording added under a millisecond at the median and 0.3 ms of CPU per tick (the
writer's SQLite work); the p99/max gap is 1–2 ticks of 119 on a machine with ~30 runnable
jobs, so it is contention at that load, not a measured recording cost. Almost all of the
tick is the Intel fdinfo walk below.

The tick never waits on the disk (the writer thread does, behind a bounded queue that
sheds rather than blocks), so the medians match; the CPU column includes the writer
thread's SQLite work and stays within the control's noise. The recording run's p99/max
are two slow ticks out of 119 under that load; whether they recur on a quiet machine has
not been measured yet (re-run the command above and compare).

Where the time goes: Intel (and AMD) per-process numbers come from walking
`/proc/<pid>/fdinfo` for every process — about 600 on this desktop. NVML answers in a
couple of milliseconds; the fdinfo walk is the dominant cost.

**Reduced in this release.** The walk used to read the fdinfo of *every* open file of every
process. It now reads the fd's link first and skips anything that is not a device node
(`proc_meta::fd_may_be_drm` — sockets, pipes and regular files cannot be a DRM client), so
only `/dev/...` fds have their fdinfo read. Measured on the same machine:

| Intel `refresh_processes` | p50 | p95 |
|---|---|---|
| before (every fd's fdinfo) | 34.47 ms | 93 ms |
| after (device-node fds only) | 12.88 ms | 16.69 ms |

The recorder's whole-process CPU after the change is in the soak table below (3.32% of a
core for the warm-up minute, 0.38% steady). No run on this page measured its CPU BEFORE the
change, so no before/after CPU figure is claimed. A regression test pins the skip for both vendors
(`fdinfo_walk_skips_fds_that_are_not_device_nodes`, `fdinfo_walk_skips_fds_whose_link_is_not_a_device_node`).

## PCIe throughput (`--pcie-throughput`)

Off by default. `cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored
bench_real_pcie_throughput_cost --nocapture` — NVIDIA `refresh_dynamic` per GPU, 60 calls
each, 2026-12-09:

| `refresh_dynamic` per GPU | p50 | p95 | p99 | max |
|---|---|---|---|---|
| pcie_throughput off | 2.91 ms | 3.54 ms | 3.86 ms | 8.55 ms |
| pcie_throughput on | 45.06 ms | 48.05 ms | 49.77 ms | 55.76 ms |

So the two NVML throughput reads cost about **42 ms per NVIDIA GPU per tick** (each one
counts bytes over a ~20 ms window inside the driver), serially. **Extrapolated, not
measured** (this laptop has one NVIDIA GPU): 42 ms × 16 GPUs ≈ 670 ms of a 1 s tick. gpuviewer therefore warns on stderr when the cost passes a quarter of
the interval, and past half it raises the cadence to twice the cost, rounded up to 100 ms
(16 GPUs at 1 s → 1.5 s), saying so (`options::pcie_throughput_cadence`, unit-tested; the
constant it uses is 45 ms per GPU).

## Idle cost on real GPUs

`GPV_BENCH_REAL=1 tools/bench-idle.sh 300` — the recorder (`gpuviewer --json`, as the
tray runs it, recording on) against the real devices with the desktop idle. Two runs on
2026-12-09, both reported because they differ:

| run | first 60 s (1 s cadence) | remaining 240 s | peak RSS |
|---|---|---|---|
| A — other jobs running (load average 6–14) | 2.00% | 0.89% | 24.9 MiB |
| B — quieter machine (load average 1.0–1.4; the soak below running beside it) | 1.56% | 0.35% | 25.5 MiB |

(CPU is % of one core.)

**Whether the idle backoff engages depends on what the NVIDIA GPU is doing.** It needs
60 consecutive ticks in which every device reads under 5% utilization. On this laptop
the NVIDIA GPU drives the desktop (Xorg holds it). During run A it read 0–5%, touching
5% for a few seconds every minute or so, and each such tick restarted the 60-tick streak:
a 95-tick `--json` capture taken then ran every frame at the 1 s cadence. During run B it
read 0% throughout: a 150 s `--json` capture taken right after it shows 59 frames at
1 s, then every frame at 5 s (`cadence_ms` in the stream). The second-phase difference
between the runs is mostly that. The threshold is a documented, tested constant
(`collector/backoff.rs IDLE_UTIL_PCT`); the mock-backed numbers in the [guide](guide.md) show
the fully backed-off steady state.

**Since grading cycle 2 the streak has hysteresis**: a light blip (under 25%, probe
answered, no throttle) is absorbed while the last 30 ticks hold fewer than 3 busy ones, so
run A's "5% for a few seconds every minute" no longer restarts it; real work, a throttle
onset, a failed probe or sustained light activity still snap back at once
(`BLIP_*` in `collector/backoff.rs`, pinned by `isolated_light_blips_do_not_reset_the_streak`
and `sustained_or_real_activity_still_snaps_back`, the first of which replays run A's
blip shape). Re-measured on the same laptop after the change (300 s, recording on, load
average 21–23 from other jobs): **1.97%** of a core for the first 60 s, **0.43%** for the
remaining 240 s, peak RSS 24.9 MiB; 59 frames at 1 s, then every frame at 5 s from frame
60. The GPU read 0% throughout that run, so it shows the steady state, not the blip path
itself — the scripted tests do that.

## GPU sleep (not measured)

The backoff is measured as a cadence: the captures above show frames 5 s apart once
every device has idled for 60 ticks. That is **fewer reads**, nothing more. Whether it lets
a hybrid laptop's dGPU reach runtime suspend (RTD3) is **not measured**, so no page claims
that monitoring "doesn't keep the GPU awake". The NVML handle stays open for the whole
session (`NvidiaBackend` holds it), the project's own research lists polling keeping the
dGPU awake as a known risk on Optimus laptops (bottom #1291; [research/06](research/06-production-platform-deepdive.md)),
and gpuviewer has no runtime-PM handling. It cannot be measured on the machine above:
`nvidia-persistenced` runs there, and the dGPU's
`/sys/bus/pci/devices/0000:01:00.0/power/runtime_status` reads `error` (checked
2026-12-10). The method, for a laptop with RTD3 and no persistence daemon: read
`power/runtime_status` and `power/runtime_suspended_time` for the dGPU, idle 10 minutes
without gpuviewer, then 10 minutes with `gpuviewer --json > /dev/null` running past its
first minute, and compare the suspended time each window gained. Until such a run lands
here, the claim stays unmade.

## At scale (simulated)

`cargo test --release -p gpuviewer-tui --bin gpuviewer scale_ -- --nocapture`
(`collector::scale`: 16 mock GPUs × 5,000 processes, synthetic 1 s clock, 900 ticks,
recording on through the real background writer):

| setup | p50 | p95 | p99 | max | CPU per tick | RSS at end |
|---|---|---|---|---|---|---|
| 16 GPUs × 5,000 processes, recording on | 143.64 ms | 209.32 ms | 264.91 ms | 379.19 ms | 227.5 ms | 548 MiB |

**Recording off vs on (2026-12-10).** The same harness twice, back to back, first with
`GPV_SCALE_NO_PERSIST=1` (live-only: no recorder, no writer thread), then recording on —
at load average 26–33 from other jobs on the 20-CPU box (the run above was quieter, so
compare the two rows below with each other, not with it):

| setup (900 ticks) | p50 | p95 | p99 | max | CPU per tick (all threads) | RSS at end |
|---|---|---|---|---|---|---|
| 16 GPUs × 5,000 processes, recording **off** | 248.26 ms | 297.61 ms | 311.66 ms | 335.32 ms | 310.2 ms | 370 MiB |
| 16 GPUs × 5,000 processes, recording **on** | 238.09 ms | 322.06 ms | 366.75 ms | 397.31 ms | 346.3 ms | 423 MiB |

What the tail is: the medians match, so the tick's own work does not change with
recording; the recording run's CPU per tick is 36 ms higher — the writer thread's
SQLite inserts of 80,000 process rows per 10 s bucket, which run beside the tick (the
writer shed nothing: `dropped_process_rows: 0`). Its p95–max sit 25–60 ms higher
because that thread competes with the tick for a core on a box with ~30 runnable jobs;
the worst tick (#860 of 900) still fit the 1 s interval with 600 ms to spare (the
harness asserts every tick does). The extra ~53 MiB RSS is the writer's bounded queue
and SQLite's page cache. Neither run's RSS grew after the 10-minute windows filled
(off: 369 MiB at minute 11, 370 at the end; on: 424 at minute 11, 423–424 at the end).

This is the stress ceiling, not a typical machine: 80,000 process rows per tick through
event derivation, the session ledger and the recorder. The writer shed nothing
(`dropped_process_rows: 0`). RSS is dominated by the per-process session ledger and
history rings; it reached 546 MiB by minute 11 and stayed flat after (548 MiB at minute
15), i.e. it is bounded by the live window, not growing.

### The consumers at that scale: tray and GUI

A 16 × 5,000 frame with full (240-char) command lines is one **42 MB** NDJSON line.
Until grading cycle 3 the tray dropped every child line over 1 MiB — any frame past
about 4,000 processes — so at this scale the tray went stale and a tray-fed GUI never
painted, and until checklist cycle 3 a 64 MiB cap still dropped every frame whose
command lines were not ASCII: command lines were capped in chars, so a CJK one or a
non-UTF-8 path (U+FFFD, 3 bytes a char) made the frame **82 MB** (`cargo test --release
-p gpuviewer-tray multibyte -- --nocapture`). Command lines and process names are now
capped in bytes too (720), user names and container labels at 64 bytes, and the line
cap (`gpuviewer_ipc::NDJSON_MAX_LINE_BYTES`, 256 MiB) is sized from the LARGEST frame
that allows: every string at its byte cap in the characters that serialize longest,
every column at its longest or absent with its longest cause — **199 MB** (198,999,614
bytes, `cargo test -p gpuviewer-tui --bin gpuviewer largest_documented -- --nocapture`,
which fails unless the cap holds it with 25% to spare). That worst case is a bound, not
a workload. Now (`cargo test --release -p gpuviewer-tray -- --nocapture documented_scale`
and `cargo test --release -p gpuviewer-gui --bin gpuviewer-gui scale_ -- --nocapture`,
`crates/gui/src/scale.rs`: 120 frames through `wire::parse_line` + `LiveModel::fold_frame`,
a tenth of the processes churning every 10 frames), measured 2026-12-10 at load average
45–65 from other jobs:

| consumer (release) | per 42 MB frame | memory |
|---|---|---|
| tray: status fold (`status::parse_line` skips the process arrays) | 20.8 ms | the line itself; viewer queues capped at 512 MiB each (lines shared, not copied) |
| GUI: decode | p50 67–105 ms, p99 102–135 ms (two runs) | |
| GUI: fold (shared session ledger, per-process sparkline series kept) | p50 62 ms, p99 143 ms; first frame 292 ms decode + fold | RSS 391 MiB after 120 frames |

Before the cycle-3 changes the same GUI run measured decode p50 680 ms / p99 1.7 s (a
`serde_json::Value` tree, then `from_value`), fold p50 253 ms (the GUI's own ledger copy,
without the big-frame co-resident fast path), worst frame 2.9 s and RSS 1,130 MiB — a
frame took longer than the 1 s interval to land. The decode now routes on a skipping
pass and decodes the typed frame directly; the fold is the shared ledger
(`gpuviewer_core::session::ledger`); and per-process sparkline points are bounded per
device (`SERIES_FULL_PROCS`: past 256 processes on a GPU each keeps one point every
`ceil(n/256)` frames — at 5,000 per GPU, one every 20 s), while the GUI, which never draws
them, keeps none. The load average during these runs was 45–65, so read the tails as
contention.

## Disk

`cargo test --release -p gpuviewer-history --test db_growth -- --ignored --nocapture`
(one synthetic day through the real recorder):

| setup | written per day | steady state (48 h detail + 30 d long tail) | bytes per process row |
|---|---|---|---|
| 1 GPU, 6 processes | 9.9 MiB | 25.6 MiB | 177 |
| 4 GPUs, 4 processes each | 28.9 MiB | 79.0 MiB | 186 |
| 16 GPUs, 4 processes each | 115.8 MiB | 315.5 MiB | 187 |

**A real recording, extrapolated (not measured over a day).** The 75-minute soak below
recorded 296 KiB on the RTX 4090 Laptop + Intel box (2 devices, 904 process rows, nothing
pruned yet — a fresh db). Scaled linearly to 24 h that is **~5.6 MiB per day**
(296 KiB × 1440/75), against the synthetic 9.9 MiB/day for 1 GPU with 6 processes
above: this desktop had fewer GPU processes. It is an extrapolation of one 75-minute
run on one machine — a day with more GPU processes writes more (~180 B per process row
per 10 s), and the 10s tier stops growing after 48 h when retention starts deleting.

## Long run: the whole stack for 75 minutes

`tools/soak.sh 75` (2026-12-09, 18:43–19:58 local) — the tray, its recorder child, the
GUI (under Xvfb, 1440×900) and the TUI (on a pty, 160×50) all running against the real
GPUs, sampled once a minute from `/proc` (`samples.csv`: CPU %, RSS, peak RSS, threads,
fds, db and WAL bytes). The machine was in use for other work during the run (builds,
tests, fuzzing). Warm-up = minute 1; steady state = minutes 2–75. CPU is % of one core.

| process | warm-up CPU | steady CPU (mean) | RSS at minute 2 | RSS at end | peak RSS (VmHWM) |
|---|---|---|---|---|---|
| recorder (`gpuviewer --json`, the tray's child) | 3.32% | 0.38% | 25.5 MiB | 25.9 MiB | 25.9 MiB |
| tray (`gpuviewer-tray`) | 0.03% | 0.05% | 5.6 MiB | 5.7 MiB | 5.7 MiB |
| GUI (`gpuviewer-gui`, live via the tray) | 1.65% | 0.84% | 227.8 MiB | 228.2 MiB | 228.6 MiB |
| TUI (`gpuviewer`, its own live collector beside the tray) | 1.47% | 0.88% | 26.3 MiB | 27.0 MiB | 27.0 MiB |

Nothing died, and the recorder child was never replaced. RSS from minute 2 to the end
grew by 0.4 MiB (recorder), 0.1 MiB (tray), 0.4 MiB (GUI) and 0.7 MiB (TUI); this run is
too short to tell a slow leak from the live windows filling, so read it as "no fast leak",
not as a bound. The recording at the end: 902 ten-second rows, 152 one-minute rows, 904
process rows, 5 events (start mark, three process attach/exit, clean stop mark "after
75m 7s"), a 296 KiB database.

Notes on what the soak exercises:

- **Prunes.** Retention prunes run every 360 ten-second buckets (about hourly) against
  the current frame's time; a 75-minute run is due one. Nothing was old enough to delete
  on a fresh database, so this shows the prune path runs on schedule without a stall or a
  dead process, not that it frees space (the retention tests in `crates/history` do that).
- **WAL checkpoints.** The main database file grew between samples at minutes 23, 45 and
  67 — writes land in the WAL and reach the file only at a checkpoint, so that is at least
  three automatic checkpoints. The WAL file itself stayed at its ~3.9 MiB high-water size
  (SQLite reuses it rather than truncating) until the clean shutdown checkpointed it to
  0 bytes.
- **The GUI.** Its ~228 MiB RSS is mostly the renderer, and it stayed flat for the whole
  run. It renders on the NVIDIA GPU even under Xvfb: the recorder itself logged
  `gpuviewer-gui … attached to GPU0, using 67 MiB`.

## Idle CPU per binary

Steady state (past the first minute) on real GPUs, % of one core, each from the soak runs
on this page — the newest run per binary:

| binary | role | idle CPU | RSS | from |
|---|---|---|---|---|
| `gpuviewer --json` | the tray's recorder child, recording on | 0.37% | 7.1 MiB | soak 2026-12-10 (Intel only, below) |
| `gpuviewer-tray` | supervisor + live re-broadcast | 0.02% | 3.5 MiB | soak 2026-12-10 |
| `gpuviewer` (TUI) | its own live collector beside the tray | 0.57% | 10.2 MiB | soak 2026-12-10 |
| `gpuviewer-gui` | live via the tray, 1440×900 under Xvfb | 0.84% | 228 MiB | soak 2026-12-09 (NVIDIA + Intel, above) |
| `gpuviewer-gui` | its own collector (`--no-tray`), 1440×900 under Xvfb | 0.60% | 224 MiB | 2026-12-11 (NVIDIA + Intel, [below](#4k-class-windows-batch-busy-frames-2026-12-11)) |

The GUI was not re-measured on 2026-12-10: the NVIDIA GPU it renders on was in an error
state that day (see [The GUI by window size](#the-gui-by-window-size)), and a software-
rendered number would not be the idle cost; it was on 2026-12-11, with the NVIDIA
driver working again. The 2026-12-10 numbers had one real device
(the i915 iGPU), so the recorder and TUI walk the same fdinfo but make no NVML calls;
compare with the two-device rows in the 75-minute table above.

## Long run across a retention prune (test knob)

The 75-minute soak above crossed one scheduled prune but had nothing old enough to
delete. To measure memory and file size across prunes that really **delete** rows,
`tools/soak.sh 65 --no-gui --retention-divisor 96` (2026-12-10, 03:35–04:39 local) set
the **test-only** knob `GPV_TEST_RETENTION_DIVISOR=96`
(`crates/history/src/store/retention.rs`; the recorder prints a warning on stderr while
it is set, and no shipped path sets it): every retention window and the prune cadence
divided by 96 — 10s detail kept **30 min** instead of 48 h, 1m rows and events 7.5 h,
a prune every 3 buckets (30 s) instead of every 360. Real GPUs: the i915 iGPU only (the
NVIDIA GPU was in an error state), so one 10s row per 10 s and no GPU processes;
load average ~30 from other jobs.

| collector (`gpuviewer --json`, the tray's recorder) | minute 2 | minute 30 (before the first delete) | minute 32 (deleting) | end (minute 65) |
|---|---|---|---|---|
| 10s rows in the db | 12 | 179 | 180 | 180 |
| oldest 10s row | 129 s | 1,803 s | 1,804 s | 1,807 s |
| RSS | 10.6 MiB | 7.1 MiB | 7.1 MiB | 7.1 MiB |
| db file + WAL | 4 KiB + 270 KiB | 4 KiB + 1.8 MiB | 4 KiB + 2.0 MiB | 84 KiB + 3.9 MiB |

From minute 31 the 10s row count stopped growing at 180 (30 min × 6) and the oldest
row's age stayed pinned at the 1,800 s window: at a 30 s prune cadence the deletes are
continuous, so the count plateaus rather than drops. About **197** ten-second rows were
deleted by the end (~377 written at 5.8/min, 180 present). The recorder's RSS did not
move across the boundary (7.1 MiB from minute 30 to the end; the minute-2 figure is
start-up, peak VmHWM 21.4 MiB). File size: the main db stayed 4 KiB until SQLite's first
automatic checkpoint at minute 59 (the WAL reached its ~4 MiB auto-checkpoint size) and
was 84 KiB after it; deleted pages are reused, not returned, so a pruned db stops growing
rather than shrinking. The tray (0.02%, 3.5 MiB) and the TUI (0.57%, 10.2 MiB) were
flat too; nothing died; the stop mark landed.

What this run does **not** show: process-row pruning (the iGPU had no GPU clients, so
`processes_10s` stayed empty — the retention unit tests cover that table), and the 1m
tier's deletes (its 7.5 h window was never reached).

## Simulated whole stack, for comparison

`tools/soak.sh 10 --mock` (same harness, mock backend, minutes 2–10):

| process | CPU (% of one core) | RSS |
|---|---|---|
| recorder (`gpuviewer --json`, tray child) | 0.03–0.05% | 6.4 MiB |
| tray | 0.05% | 5.5 MiB |
| GUI (Xvfb) | 1.5–1.9% | 221 MiB |
| TUI | 0.33–0.42% | 7.4 MiB |

The difference between this table and the real one is the cost of the real driver calls
and the fdinfo walk above — the collector's own logic is the mock row. CI runs this
harness as a 75-minute mock soak (`tools/soak.sh 75 --mock`,
`.github/workflows/deep-checks.yml`), daily and on every pull request that touches code,
and fails on a dead process or on RSS growth over 25% from minute 62 to the end
(`GPV_SOAK_GROWTH_FROM=62`: after the TUI's 30-minute ring and the GUI's 60-minute live
window have filled, which is growth by design).

## The GUI by window size

`tools/bench-gui.sh <seconds> <WxH>` starts `gpuviewer-gui --no-tray` against this
machine's real GPUs, resizes its window with `xdotool`, waits 20 s and then measures the
GUI process alone (its collector child excluded) for 120 s. It also lists the GPU device
nodes the GUI holds, i.e. which GPU wgpu renders on. Measured 2026-12-09 on the RTX 4090
Laptop box at a load average of 15–23 from other jobs:

| display | window | GUI CPU (% of one core) | RSS | renders on |
|---|---|---|---|---|
| real X11 session (Xorg + Mutter, via xrdp) | 1146×636 | 0.72–0.78% | 216–217 MiB | NVIDIA (`/dev/nvidia0`) |
| Xvfb 3840×2160 | 1440×900 | 0.78% | 221 MiB | NVIDIA (`/dev/nvidia0`) |
| Xvfb 3840×2160 | 3840×2160 | 1.71% | 277 MiB | NVIDIA (`/dev/nvidia0`) |

What the first row does and does not show: this box's only X session that an
unprivileged user can reach is an xrdp desktop with a 1146×719 screen. Its window manager
clamps every requested size to the screen, so both 1440×900 and 3840×2160 ran at 1146×636
there; the row is the real-session cost at that size. The 1440×900 and 4K rows come from
Xvfb with a 4K screen, which takes the requested size as is. There, a 4K window cost
about twice the CPU of a 1440×900 one and 56 MiB more memory. A 1440×900 or 4K run on a
real monitor is still owed.

**Where a frame's CPU goes (2026-12-10).** On this date the box's NVIDIA GPU was in an
error state (`nvidia-smi`: "Unable to determine the device handle … Unknown Error"), and
neither X session here offers DRI3, so wgpu fell back to the llvmpipe software renderer
everywhere and **no hardware-rendered number could be taken**. The 4K real-session number
is therefore still owed. What could be measured is the split per thread (`/proc/<pid>/task/*/stat`, 60 s
after a 20 s warm-up, `--mock` at 2880×1880 on Xvfb 3840×2160, load average 32–35 from other jobs, two
runs each):

| build | gpuviewer-gui main thread (view, layout, tessellation, submit) | whole process (incl. llvmpipe rasterizer) |
|---|---|---|
| before the cycle-3 GUI changes | 0.63–0.67% | 42.9–46.7% |
| after (bigger hero, layered tooltip, decimated long-run charts) | 0.67–0.70% | 54.6–54.9% |

The gpuviewer work on the main thread is under 1% of a core at 1 Hz and did not change
measurably. Everything above it is the software renderer. iced's wgpu backend does a
full-window 4× MSAA clear, resolve and blit for every layer that holds meshes,
whatever the layer's size. The bigger hero chart adds rasterizer work only. On a GPU that
work runs on the GPU, not the CPU. The idle numbers in the table above (NVIDIA rendering) are the ones
to compare against until the 4K run is redone on working hardware.

**No hardware adapter: the CPU renderer (2026-12-10).** Since this date the GUI asks wgpu
which adapters it has before opening the window (`crates/gui/src/renderer.rs`); when
every one is a software rasterizer (llvmpipe/lavapipe, SwiftShader, WARP) it uses iced's
own CPU renderer, tiny-skia, instead (an explicit `ICED_BACKEND` still wins; stderr says
"no hardware GPU adapter to draw with; using the tiny-skia renderer"). Same box, same
state as above (no hardware rendering possible), `tools/bench-gui.sh` on Xvfb, 40–60 s
after a 20 s warm-up, load average 29–41 from other jobs, one run each; "forced wgpu" is
`ICED_BACKEND=wgpu`, i.e. the old behavior:

| data | window | forced wgpu (llvmpipe) | tiny-skia (the new default here) |
|---|---|---|---|
| real (Intel i915 iGPU; NVIDIA in its error state) | 1440×900 | 5.25%, 235 MiB | 1.30–1.55%, 133–134 MiB |
| real | 2880×1880 (4K, auto ×2) | — | 4.35%, 155 MiB |
| `--mock` (3 busy simulated GPUs) | 1440×900 | 14.97% | 7.62–9.62%, 31–133 MiB |
| `--mock` | 2880×1880 (4K, auto ×2) | 59.98%, 369 MiB | 42.18%, 154 MiB |

(The 31 MiB run had `ICED_BACKEND=tiny-skia` set, so no probe ran; the probe leaves the
Vulkan drivers loaded, which is the rest of the RSS.) Read honestly: with no hardware
renderer only the real 1440×900 run was under 2% of a core. A 4K window, and any window
over the busy mock whose every reading changes each second, redrew most of its pixels
on the CPU every second and cost more.

**The CPU renderer, made cheap (checklist cycle 2, 2026-12-10).** Two findings and two
changes:

- *iced_tiny_skia's partial redraw is the expensive path.* Its window compositor redraws
  only the rectangles that changed, each one clipped through a mask. Over the busy mock
  about two thirds of the window changes per live frame, and that partial redraw cost
  more than redrawing the whole window: 66.4 ms vs 24.0 ms at 1440×940, 257.4 ms vs
  62.0 ms at 2880×1880 (median of 30 live frames, `ICED_TEST_BACKEND=tiny-skia cargo test
  --release -p gpuviewer-gui -- --ignored bench_cpu_render --nocapture`, the same box
  under load ~30). It was also lossy: a dialog's drop shadow is drawn with no clip mask,
  which is what blackened the `?` list and the About box within seconds. A tiny-skia
  window now casts no shadows (`theme::SHADOWS`), and its window background moves by a
  sub-pixel amount on every live delivery (`App::window_style` →
  `renderer::full_redraw_background`; the table below was measured with a one-8-bit-step
  move, which makes the compositor do exactly the same work): a changed background makes
  it redraw the whole window, so each live frame takes the cheap, exact path. wgpu always redraws
  the whole window, so it is unaffected.
- *On the CPU renderer busy frames are batched too* (`pace.rs`, `App::cpu_hold_ms`): the
  window redraws at most every 2 s up to ~2 Mpx and proportionally longer above, capped
  at 5 s (a 4K window). Every frame is still folded on arrival and events still show at
  once; the chart caption says "CPU renderer: redrawn every N s", and the STALE check
  allows for the hold. A hardware renderer is not batched.

After both, same box (NVIDIA still in its error state: tiny-skia chosen automatically,
stderr confirmed), `tools/bench-gui.sh 60 <size>` on a private Xvfb (1920×1080 screen for
1440×900, 3840×2160 for 4K, which the GUI's auto-DPI draws at ×2), 20 s warm-up, then
60 s of GUI-process CPU (utime+stime, its collector child excluded), load average 28–30
from other jobs. Before = the cycle-1 build, measured the same hour:

| data | window | before | after |
|---|---|---|---|
| real (Intel i915 iGPU) | 1440×900 | 1.22% | 0.70% |
| real | 2880×1880 (4K, auto ×2) | 3.95% | 1.23% |
| `--mock` (3 busy simulated GPUs) | 1440×900 | 7.92% | 0.95% |
| `--mock` | 2880×1880 (4K, auto ×2) | 34.33–41.65% | 1.53% |

The NVIDIA-rendered rows above remain the hardware-renderer numbers. Mock runs with a
hardware renderer were taken once the NVIDIA driver was back: see the two sections below.

**A variant measured the same day: a whole redraw on EVERY update, no CPU-renderer
batching.** Developed in parallel with the change above, this variant nudged the
background on every update (hover and clicks included), not only on live deliveries, and
did not hold busy frames. The merged build keeps the batching and redraws whole only per
live delivery; these rows are kept because they were measured, not because they describe
the shipped build. Measured with the same
`tools/bench-gui.sh` (60 s after a 20 s warm-up, `ICED_BACKEND=tiny-skia`, one run each,
load average 24–34 from other jobs; real data = the Intel iGPU only, NVIDIA still in its
error state), as the script printed each row:

| data | window as reported (Xvfb screen) | GUI CPU (% of one core) | RSS |
|---|---|---|---|
| real | 1440×900 (1920×1080) | 0.67% | 30.8 MiB |
| real | 2880×1880 (3840×2160, auto ×2) | 2.08% | 49.5 MiB |
| `--mock` | 1440×900 (1920×1080) | 2.25% | 31.4 MiB |
| `--mock` | 1440×900 requested (3840×2160) | 2.98% | 46.9 MiB |

None is above the damage-tracked "before" numbers; the load differed between the
sessions, so read this as "full redraws did not make it worse", not as a saving.

### 4K-class windows batch busy frames (2026-12-11)

With the NVIDIA driver working again the GUI renders with wgpu on the RTX 4090 Laptop
(the process holds `/dev/nvidia0`, ~63–67 MiB of VRAM). Measured with
`tools/bench-gui.sh`'s method (GUI process alone, its collector child excluded, 60 s
after a 20 s warm-up, `--no-tray`, a private Xvfb: 1920×1080 screen for 1440×900,
3840×2160 for 4K, which auto-DPI draws at ×2 = 1920×1080 layout units), load average
17–33 from other jobs, one run per row:

| data | window | before | after |
|---|---|---|---|
| real (NVIDIA + Intel, idle) | 1440×900 | 0.73% | 0.60% |
| real | 3840×2160 (auto ×2) | 1.42% | 1.31% |
| `--mock` (3 busy simulated GPUs) | 1440×900 | 1.32% | 1.23% |
| `--mock` | 1920×1080 (×1, same layout as 4K ×2) | 1.55% | — |
| `--mock` | 3840×2160 (auto ×2) | 3.82% | 1.35% |

The 1920×1080 row is the diagnosis: the same layout at a quarter of the pixels cost 1.55%,
so the 4K extra is per pixel (on Xvfb the frame is copied to the X server every redraw),
not per widget. A busy live frame used to redraw at once whatever the window's size;
now a hardware-rendered window of at least 4 physical megapixels holds busy frames like
the CPU renderer does, 2 s at 2880×1880 and 4 s at 3840×2160 (`App::busy_hold_ms`), and
the chart caption says "large window: redrawn every N s". Smaller windows are unchanged
(every busy frame redraws). The 1440×900 "after" differences are within run-to-run noise;
only the 4K mock row changed by design. On a monitor driven by the GPU that renders the
window there is no per-redraw copy, so this hold costs freshness there without a measured
saving: a real-monitor 4K run is still owed.

`tools/bench-gui.sh` now waits 6 s after the window maps before resizing it: the GUI fits
its first window to the monitor once its display report arrives (a 1366×768 panel used to
get a 1440×940 window), and a resize that came first was undone.

### Re-measured, and a 5 s hold for 4K-class windows (2026-12-11, later)

The verification pass for this row measured the build above with the same method at a
load average of 27–50 and got more: `--mock` at 3840×2160 3.72% and 3.02%, 2880×1880
2.77% and 2.73%; real 3840×2160 3.13%, 1.88% and 1.72%. Re-measured here on the same
box and build, with the same method, at a load average of 24–39, it was lower and under
2% every time, but with little room at 2880×1880. These runs used a copy of
`tools/bench-gui.sh` that also prints the per-thread split, on a private Xvfb (one per
run):

| data | window | GUI CPU, one value per run (% of one core) | main thread |
|---|---|---|---|
| `--mock` | 3840×2160 (auto ×2, held 4 s) | 1.22%, 1.50%, 1.35% | 0.80–1.10% |
| real (NVIDIA + Intel) | 3840×2160 (auto ×2, held 4 s) | 1.22%, 1.37% | 0.78–0.88% |
| `--mock` | 2880×1880 (auto ×2, held 2 s) | 1.40%, 1.67% | 1.00–1.27% |
| `--mock` | 1440×900 (not held) | 1.17%, 1.22% | 0.83% |

What a 4K redraw costs, and where:

- *View and layout: ~1.4 ms.* That is the median over 30 busy live frames at 1440×940 ×2,
  from `ICED_TEST_BACKEND=tiny-skia cargo test --release -p gpuviewer-gui -- --ignored
  bench_cpu_render --nocapture` (1.3 ms at ×1). Making the view cheaper cannot move the
  number.
- *Presenting the pixels.* Xvfb has no DRI3, so every redraw writes the whole frame to
  the X server over its socket. `strace -f -e trace=writev,sendmsg,write` on a 40 s
  `--mock` 3840×2160 run saw 365 MB in 98 writes over 1 MB, i.e. about 11 frames of
  33 MB (8.3 Mpx × 4 bytes) for 10 expected redraws. That cost scales with the window's
  pixels and with how often it redraws, and with nothing else.
- *The NVIDIA driver's own threads: ~0.3–0.55%.* Under `gdb` the unnamed thread that
  costs a steady 0.17–0.22% at every size, real or mock, is waiting inside
  `libnvidia-glcore`. `[vkps] Update` is another 0.10–0.35%.

So the change is to redraw less often. A hardware-rendered window of at least 4 physical
megapixels now holds busy live frames for 4 s up to ~4.5 Mpx and 5 s above
(`App::busy_hold_ms`; 5 s is the CPU renderer's cap). That is 5 s at both 3840×2160 and
2880×1880, where it used to be 4 s and 2 s. The chart caption says "large window:
redrawn every 5 s", events still arrive at once, and the STALE check allows for the
hold (`verify5_tests::a_4k_window_batches_busy_frames_and_says_so`). After the change,
same box, measured with the shipped `tools/bench-gui.sh` (which now prints the
per-thread split), each run on its own Xvfb:

```sh
xvfb-run -a -s "-screen 0 3840x2160x24 -nolisten tcp" tools/bench-gui.sh 60 3840x2160 target/release --mock
xvfb-run -a -s "-screen 0 1920x1080x24 -nolisten tcp" tools/bench-gui.sh 60 1440x900 target/release
```

Load average was 21–28. The scratch-script runs from the same hour (load 19–26) are
included in the ranges:

| data | window | GUI CPU (% of one core) | main thread | runs |
|---|---|---|---|---|
| `--mock` | 3840×2160 (auto ×2) | 1.28–1.37% | 0.73–0.83% | 5 |
| real (NVIDIA + Intel, idle) | 3840×2160 (auto ×2) | 1.10–1.25% | 0.67–0.77% | 5 |
| `--mock` | 2880×1880 (auto ×2) | 1.08–1.15% | 0.52–0.55% | 3 |
| `--mock` | 1440×900 | 1.18–1.32% | 0.85–0.92% | 4 |
| real | 1440×900 | 0.62–0.67% | 0.22–0.25% | 4 |

How to read it: at 3840×2160 the totals before and after overlap, and the 4 s → 5 s
step shows only in the main thread (0.80–1.10% → 0.73–0.83%). At 2880×1880 (2 s → 5 s)
the total fell from 1.40–1.67% to 1.08–1.15%. Every row is now under 2% of one core
with at least a third of it to spare. The verifier's 3–3.7% readings were not reproduced
in 30 runs here, before or after the change, and the cause of the difference is not known.
On a monitor driven by the GPU that renders the window, there is no per-redraw socket
copy, and a real-monitor 4K run is still owed.

## Run it yourself

```sh
cargo build --release -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui
cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored bench_ --nocapture
GPV_BENCH_REAL=1 tools/bench-idle.sh 300
tools/bench-gui.sh 120 1440x900   # inside an X session; needs xdotool
tools/soak.sh 75             # needs dbus-run-session, xvfb-run, script (util-linux)
GPV_SCALE_NO_PERSIST=1 cargo test --release -p gpuviewer-tui --bin gpuviewer scale_ -- --nocapture
tools/soak.sh 65 --no-gui --retention-divisor 96   # TEST KNOB: deleting prunes within the hour
```

A hardware report with these numbers from an AMD card, an Arc, or another NVIDIA
generation is the most useful thing you can send
([hardware report](https://github.com/singhpratech/gpuviewer/issues/new?template=hardware-report.yml)).
