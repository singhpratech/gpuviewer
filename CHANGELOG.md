# Changelog

All notable changes to gpuviewer. Versions follow [Semantic Versioning](https://semver.org);
the NDJSON stream is versioned separately (`docs/spec/ndjson-v1.md` — additive fields only
within v1).

## 0.3.0 — unreleased

The release that makes gpuviewer a GPU **task manager that remembers what happened and
tells you why**: three programs (CLI/TUI, desktop window, tray recorder) over one recording.

### Added
- **Desktop app** `gpuviewer-gui` (iced): live dashboard with the "why it's slow" banner
  and its FACT/LIKELY basis, all-GPUs overview, timeline, replay, per-process record,
  report, settings. It subscribes to the tray's live stream instead of polling the GPUs a
  second time.
- **Tray recorder** `gpuviewer-tray`: records in the background with a state-colored
  icon; closing a window never stops the recording. Single instance (exit 3 when one is
  already running), start-at-login per OS.
- **TUI task manager**: interactive process table (stable selection, sort `S` and reverse
  `R`, filter `/`, tree view `T`, all-GPUs list `u`, recently-exited section `x`), the
  per-process detail popup with device energy while it ran, mouse row selection, and `K`
  to end one of *your* processes after a confirm (refused if the pid was recycled).
- **Event detail** (`e`): any story event with its raw evidence and whether it is a fact
  or a "likely" inference; `Enter` replays from it.
- Multi-GPU overview (`o`), device info panel (`i`) with **why each metric is "—"** per
  source, the inline "why" badge, chart panels, help overlay (`?`), config file,
  `NO_COLOR`, a compact layout down to 60×16.
- Process columns: user, start time/runtime, CPU%, container, command line, and from
  0.3.0 also **host memory** (RSS), **parent pid**, and per-process **video encoder/decoder**
  share (NVIDIA on Linux).
- `doctor --json`; every absent metric in `doctor` now carries its reason.
- NDJSON: frame `cadence_ms` (the sleep actually taken — backoff is visible to
  consumers); process `ppid`/`host_mem_bytes`/`enc_pct`/`dec_pct`; the `report` object.
  The JSON Schema is now validated against the live stream by the contract suite.
- `GPV_MOCK_SCENARIO=idle` — a parked simulation for measuring idle self-impact.

### Changed
- `--json` runs the same adaptive idle backoff as the TUI (`--no-backoff` disables it).
- `report`: throttle on a source that cannot observe it prints "not observable on this
  source" (JSON `throttle_buckets: null`), never "0".
- IdleGap/HangSuspected/CpuSpillover never blame a graphics-only process (a compositor
  holding VRAM is not a stalled job).
- Command-line redaction widened to a documented pattern set (see the guide).
- History writes moved to a dedicated writer thread.

### Fixed
- A hostile or corrupted `.gpvr`/history file can no longer crash `view` or surface
  fabricated numbers: out-of-range cells read as unknown (seeded mutation suite).
- `--on-event` on Windows: event text is stripped of `cmd.exe` metacharacters, so a crafted
  process name cannot inject through `%GPV_EVENT_*%`; the event JSON is also on stdin.

### Security
- History databases, locks, pid notes and logs are owner-only (`0600`) in `0700`
  directories; lock files refuse symlinks and foreign owners. The tray↔GUI endpoint checks
  the peer's uid (Unix) / the pipe owner's SID (Windows). See `SECURITY.md`.

## 0.2.2 — 2026-11-08
### Fixed
- `export` copies columns by name — throttle counters were scrambled in `.gpvr` files.

## 0.2.1 — 2026-11-08
### Fixed
- Crate documentation and descriptions.

## 0.2.0 — 2026-11-08
### Added
- `doctor`; `report --json`; process command lines; `export --until` and
  `--keep-cmdline`; story-feed filter; live power limit and PCIe link in the gauge row.
- Events: power-limit changes, degraded PCIe links (judged by generation only), ECC
  errors, NVIDIA Xid from the kernel log.
- AMD `gpu_metrics` v1.0/1.5/1.7/1.8 throttle decoding and junction temperature; Intel
  xe power channel fallback and new fixture trees.
- Clean exit on SIGTERM/SIGINT/SIGHUP with the recording's stop mark.

## 0.1.1 — 2026-08-09
### Fixed
- crates.io pages: readme, docs link, discovery metadata.

## 0.1.0 — 2026-08-09
- First release: Linux NVIDIA/AMD/Intel TUI with persistent history, replay, timeline,
  narrated events, `--json` NDJSON stream, `report`, `export`/`view` of `.gpvr` slices.
