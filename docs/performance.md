# What gpuviewer costs

A monitor that eats the machine it watches is lying about that machine. This page holds
measured numbers only — each with the command that produced it, so you can run the same
thing on your hardware and compare. Nothing here is a projection.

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

and the recorder's whole-process CPU in the soak below dropped from 4.6% to 1.9% of a
core. A regression test pins the skip for both vendors
(`fdinfo_walk_skips_fds_that_are_not_device_nodes`, `fdinfo_walk_skips_fds_whose_link_is_not_a_device_node`).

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

## At scale (simulated)

`cargo test --release -p gpuviewer-tui --bin gpuviewer scale_ -- --nocapture`
(`collector::scale`: 16 mock GPUs × 5,000 processes, synthetic 1 s clock, 900 ticks,
recording on through the real background writer):

| setup | p50 | p95 | p99 | max | CPU per tick | RSS at end |
|---|---|---|---|---|---|---|
| 16 GPUs × 5,000 processes, recording on | 143.64 ms | 209.32 ms | 264.91 ms | 379.19 ms | 227.5 ms | 548 MiB |

This is the stress ceiling, not a typical machine: 80,000 process rows per tick through
event derivation, the session ledger and the recorder. The writer shed nothing
(`dropped_process_rows: 0`). RSS is dominated by the per-process session ledger and
history rings; it reached 546 MiB by minute 11 and stayed flat after (548 MiB at minute
15), i.e. it is bounded by the live window, not growing.

## Disk

`cargo test --release -p gpuviewer-history --test db_growth -- --ignored --nocapture`
(one synthetic day through the real recorder):

| setup | written per day | steady state (48 h detail + 30 d long tail) | bytes per process row |
|---|---|---|---|
| 1 GPU, 6 processes | 9.9 MiB | 25.6 MiB | 177 |
| 4 GPUs, 4 processes each | 28.9 MiB | 79.0 MiB | 186 |
| 16 GPUs, 4 processes each | 115.8 MiB | 315.5 MiB | 187 |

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
harness for 30 minutes daily (`.github/workflows/deep-checks.yml`) and fails on a dead
process or RSS growth past 25%.

## Run it yourself

```sh
cargo build --release -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui
cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored bench_ --nocapture
GPV_BENCH_REAL=1 tools/bench-idle.sh 300
tools/soak.sh 75             # needs dbus-run-session, xvfb-run, script (util-linux)
```

A hardware report with these numbers from an AMD card, an Arc, or another NVIDIA
generation is the most useful thing you can send
([hardware report](https://github.com/singhpratech/gpuviewer/issues/new?template=hardware-report.yml)).
