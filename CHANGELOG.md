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
- **Ending a process offers SIGINT** (`i` in the TUI confirm, "Interrupt (SIGINT)…" in the
  GUI) beside SIGTERM and SIGKILL — what Ctrl-C sends, so a Python job raises
  `KeyboardInterrupt` and can checkpoint. Same guards as the other two.
- `doctor` reports the OS release (macOS from its version plist; Windows build from the
  registry; Linux distribution from `/etc/os-release` and the glibc version), a
  **desktop** section (session type, whether a StatusNotifierItem host is on the session
  bus, the tray's lock/pid and the recording-lock holder, the GUI and tray versions next
  to it), and the AMD `gpu_metrics` table revision each device exposes, or
  "unsupported vX.Y".
- `doctor --capture <dir>`: copies the sysfs/hwmon/`gpu_metrics` and DRM fdinfo files the
  AMD/Intel backends read, pids renumbered and nothing user-identifying kept, so a
  hardware report can become a test fixture. The first real capture (an i915 iGPU) is
  committed beside the synthetic trees.
- `gpuviewer about`: version, author, license, and credit to every open-source project
  gpuviewer is built on (the same list as the GUI's About box). Release archives carry
  `THIRD-PARTY-NOTICES.txt` (every compiled-in crate's license text, generated per
  target by `tools/third-party-notices.py`) and the bundled fonts' `OFL.txt`; the deb,
  rpm and AppImage install both under `/usr/share/doc/gpuviewer/`.
- `install.sh`/`install.ps1`: `GPUVIEWER_BASE_URL` (`-BaseUrl`) installs from a mirror
  or a local directory, checksum still verified. Every release job now RUNS what it
  ships before checksumming — the unpacked binaries, and the installer against a local
  mirror of the assets just built (`tools/smoke-release-assets.sh`, and the pwsh twin).
- Launch smoke: the GUI must report an opened window and a live frame, the tray a
  created icon (a failed icon under `--smoke-exit-after` exits 1), every OS checks the
  stop mark, and the default path (no `--no-tray`) must end on the tray's stream with
  the tray still recording after the window closed. Deep checks also run on pull
  requests that touch code.
- The stall-then-exit narration: a stall that ends in the job's exit is narrated once,
  as likely; an exit after a signal sent from gpuviewer says so.
- NVIDIA boards without a fan record the observed cause (`no_fan`) instead of a bare "—".
- NDJSON: frame `cadence_ms` (the sleep actually taken — backoff is visible to
  consumers); process `ppid`/`host_mem_bytes`/`enc_pct`/`dec_pct`; the `report` object.
  The JSON Schema is now validated against the live stream by the contract suite.
- `GPV_MOCK_SCENARIO=idle` — a parked simulation for measuring idle self-impact.
- NVIDIA limits and thresholds (power-limit default/min/max, target, max-operating,
  memory-max and shutdown temperatures, max memory/video clocks, persistence and compute
  mode), encoder sessions/fps/latency, and each clocks-event reason's share of the
  interval; AMD critical/shutdown temperatures per labeled sensor, power-cap range and top
  memory clock; an integrated GPU's per-process system-RAM GPU memory (never shown as
  VRAM). NDJSON `info.limits`. Every per-process "—" carries its reason (process popup,
  `--once`, `doctor`, GUI record).
- TUI: the process popup charts CPU and host memory too, shows host memory, video engines,
  parent and the signals you sent; `m` marks several processes for one `K` (or `!`); `!`
  sends SIGHUP/SIGUSR1/SIGUSR2/SIGSTOP/SIGCONT (a separate prompt from `K`, same guards;
  unix only); `e` in the detail shows the process's environment (your own processes only,
  redacted, never recorded); a first-run note in replay/timeline while the recording is
  young; the info panel scrolls (wheel, ↑↓, Tab).
- GUI: one window per user (a second launch raises it, `--about` opens About in it); wheel
  zoom / drag pan on the timeline, Shift+←→ pan, clickable report events and chart dots;
  TUI-parity keys (`/ S R x u Space a d f e i p q`); the tray menu's "About gpuviewer".
- An animated training manual (`docs/manual/`), rendered from the real app code over mock
  data.
- `deny.toml` bans network crates (a CI `deny` job, which also fails on a yanked or
  RUSTSEC-flagged crate in `Cargo.lock`) and a runtime check that no binary opens an inet
  socket; fuzz smoke, Miri and TSan jobs on every pull request and push to main; per-OS
  test-count floors for every target.

### Changed
- **Upgrade note — one-way history upgrade.** The first 0.3.0 session that records into
  `history.db` migrates it from schema v4 to v5 (new columns only; nothing recorded is
  lost or rewritten). After that, a 0.2.x binary — an old `cargo install` copy, or a
  downgrade — still monitors live and can still `report`/`export` the file, but refuses
  to record into it ("its schema is v5, written by a newer gpuviewer"; the file is left
  untouched). Upgrade every copy together, or point an old one at its own `--db`.
- `--json` runs the same adaptive idle backoff as the TUI (`--no-backoff` disables it).
- `report`: throttle on a source that cannot observe it prints "not observable on this
  source" (JSON `throttle_buckets: null`), never "0".
- IdleGap/HangSuspected/CpuSpillover never blame a graphics-only process (a compositor
  holding VRAM is not a stalled job).
- Command-line redaction widened to a documented pattern set (see the guide).
- History writes moved to a dedicated writer thread.
- **`report` numbers changed**: utilization is now weighted by each bucket's frame count
  (a session's 1-frame partial bucket no longer counts as much as a full one) and memory is the
  window's **peak**, not its mean — `report --json` prints different numbers for the
  same recording than 0.2 did.
- amdgpu/i915/xe report the in-tree driver version (the kernel release) instead of "—".
- Temperatures are labelled by each source's own sensor (NVIDIA core, AMD edge, Intel package).
- A throttle end never claims "recovered" off an idle clock.
- Vendors with no device here stay silent at launch (`doctor` still lists them).
- A process that only released the GPU is "left the GPU" (with whether it is still
  running), not "exited", and returns to the live list when it re-attaches.
- An idle gap is attributed only to a holder that was working before it — a ~0%
  bystander is never blamed.
- A power cap marks the power gauge, not the temperature gauge.
- Idle backoff absorbs a brief light blip (hysteresis); `--pcie-throughput` warns and
  stretches its cadence when its measured cost would dominate the interval.

### Fixed
- A hostile or corrupted `.gpvr`/history file can no longer crash `view` or surface
  fabricated numbers: out-of-range cells read as unknown (seeded mutation suite).
- `--on-event` on Windows: event text is stripped of `cmd.exe` metacharacters, so a crafted
  process name cannot inject through `%GPV_EVENT_*%`; the event JSON is also on stdin.
- `K` on a simulated (`--mock`) process is refused: its pid is invented, and a real
  signal could have landed on an unrelated process with that number.
- `view`/`report`/`export`/`doctor` refuse a FIFO, socket or device path instead of
  blocking on it.
- `--once` aligns its user column; the TUI info panel's labels no longer collide.
- GUI: chart series are drawn where the axes say (clipped analytically), recorded history
  loads with the first frame instead of reading as "not recorded", an empty chart on a
  recorded GPU says why, the end-process confirm is a centred dialog, a scale change refits
  the window, and the process drawer stacks before its table would squeeze to nothing.
- The timeline's "(N recorded)" counts from the first recorded bucket.

### Security
- SQLite 3.54.1 (rusqlite 0.41, libsqlite3-sys 0.39) for RUSTSEC-2026-0459 — a crafted
  database plus a sibling `-wal` file could make reads return uninitialized memory (a
  hostile `.gpvr` shared together with its `-wal` would be that pair); serde_json 1.0.157
  for RUSTSEC-2026-0649/0650/0659.
- History databases, locks, pid notes and logs are owner-only (`0600`) in `0700`
  directories; lock files refuse symlinks and foreign owners. The tray↔GUI endpoint checks
  the peer's uid (Unix) / the pipe owner's SID (Windows). See `SECURITY.md`.
- `report`, `doctor` and `--once` strip terminal control sequences and bidi overrides from
  recorded strings (process names, command lines), so a hostile process name cannot
  rewrite your terminal.
- Command-line redaction also covers `az login -p`, positional login tokens of `wandb`,
  `huggingface-cli`/`hf` and `replicate`, Stripe `sk_live_`/`rk_live_`, Groq `gsk_`,
  `npm_`, `pypi-`, Replicate `r8_`, Google `AIza`, Slack `xoxe-`/`xoxs-`, bare JWTs and
  40-hex Weights & Biases keys (full list in the guide); then secret `key=value` pairs and
  DSN userinfo inside a word, `xai-`/`glsa_`/`dop_v1_`/SendGrid/Telegram tokens, login
  CLIs behind an interpreter, and process NAMES (re-applied by `export` to old
  recordings). `report`, `--once` and `doctor` flatten newlines in every untrusted field, so
  a hostile name cannot forge an output line.
- The GUI's "quit the tray" goes through the same guarded signal path as ending a process,
  with a pid-note age check — never a bare `kill`; the tray's macOS launch script is
  private and uniquely named.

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
