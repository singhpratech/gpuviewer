<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/icon/gpuviewer.svg" width="112" alt="gpuviewer icon — a dark GPU-chip plate carrying a cyan utilization waveform that peaks and drops, crossed by an orange flight-recorder playhead" />
</p>

<h1 align="center">gpuviewer</h1>

<p align="center"><em>— the GPU flight recorder —</em></p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/replay.svg" width="880" alt="gpuviewer replay view: braille charts, process table, throttling gauges, and the narrated story feed, scrolled back to a throttle onset" />
</p>
<p align="center"><sub><em>The built-in demo (<code>gpuviewer demo</code>, simulated data and labeled as such)
opens already scrolled back to the night's last throttle onset — the first thing you see is the answer, not a gauge.</em></sub></p>

**It was already recording. Scroll back to 02:14 — it'll tell you why.** Your training run
flatlined while you slept. Every other GPU monitor would show you a beautiful live gauge —
*of a moment that no longer exists.* `gpuviewer` keeps persistent per-process history and a
narrated event log **just by being open**, so the next morning you scroll back to the moment
it happened and read the story in plain English.

<p align="center">
  <a href="https://crates.io/crates/gpuviewer-tui"><img alt="crates.io" src="https://img.shields.io/crates/v/gpuviewer-tui?logo=rust&label=crates.io&color=brightgreen" /></a>
  <a href="https://docs.rs/gpuviewer-core"><img alt="docs.rs" src="https://img.shields.io/docsrs/gpuviewer-core?logo=docsdotrs&label=docs.rs" /></a>
  <a href="https://github.com/singhpratech/gpuviewer/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/singhpratech/gpuviewer?label=release&color=brightgreen" /></a>
  <a href="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="#license"><img alt="license" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" /></a>
  <a href="#architecture"><img alt="MSRV" src="https://img.shields.io/badge/rust-1.95+-f74c00?logo=rust&logoColor=white" /></a>
</p>

<p align="center">
  <a href="https://singhpratech.github.io/gpuviewer/"><strong>Scrub an example night in your browser →</strong></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#how-it-compares">How it compares</a> ·
  <a href="#the-honesty-contract">Honesty contract</a> ·
  <a href="#status">Status</a> ·
  <a href="#the-task-manager-that-remembers">Task manager</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#keybinds">Keybinds</a>
</p>

> **Status — `v0.3.0`: the GPU task manager that remembers.** Prebuilt binaries for Linux (`tar.gz` / `.deb` / `.rpm` /
> AppImage), Windows (`zip`) and macOS Apple Silicon (`tar.gz`), each with checksums and
> build-provenance attestations. Linux covers NVIDIA, AMD and Intel; Windows covers all
> three through NVML and the WDDM performance counters; macOS covers Apple Silicon at the
> device level. [Install](#install) · [Releases](https://github.com/singhpratech/gpuviewer/releases)

## How gpuviewer is different

GPU monitoring is a **well-served space** — and this section is here to be honest about
that. `nvtop`, `nvitop`, `btop`, `all-smi` and `qmassa` are all good at showing you *right
now*, and several are more mature than this. What almost none of them do is **remember**:
close the terminal and the evidence is gone, so the incident you actually care about is the
one nobody was watching.

- 🎞️ **Always-on recording, no setup** — history and events are written by virtue of the
  binary being open. No daemon to install, no `record` subcommand you had to run *before*
  the incident. *(all-smi and qmassa ship real replay — of recordings you started in
  advance.)*
- 🕰️ **Scroll-back replay** — jump to any recorded moment and get the full picture back:
  charts, process table, gauges, story feed. `Enter` on any event lands you exactly there.
- 🗣️ **Narrated causes, not thresholds** — throttle onset with clock deltas, VRAM climb with
  an ETA, the process that exited and what it freed — in sentences, with the raw evidence
  attached. *(Alert rules tell you a number crossed a line; they don't tell you why.)*
- ⚖️ **Facts and inferences are different things** — every event carries
  `confidence: fact | likely`. Observed state transitions are asserted plainly; anything
  derived says "likely" *in the sentence* and expands to the numbers behind it.
- 🧾 **A task manager that remembers** — exited processes stay on screen with how long
  they were seen and their peak VRAM; any row opens a lifetime record and rewinds replay to
  the moment it first appeared. *(nvtop, nvitop, btop and Task Manager forget a process the
  instant it exits.)*
- 🔍 **Per-process across all three Linux vendors** — NVIDIA, AMD, and Intel in both the
  i915 and xe dialects, with CPU% and container identity where the kernel exposes them.
- 📦 **One unprivileged binary** — no root, no kernel module, no daemon, no Python
  environment. It degrades instead of failing when a driver won't answer.

## Three altitudes on one recording

| | view | question it answers |
|---|---|---|
| 🔭 | **Timeline** (`t`) | *"What did the whole night look like?"* — hours of history as solid strips, event markers underneath |
| 🎞️ | **Replay** (`r`, or `Enter` on anything) | *"What exactly happened at 02:14?"* — full charts, processes, gauges, story feed at any recorded moment |
| 📡 | **Live** | *"What is it doing right now?"* — and it's recording the other two views while you watch |

You move between them with single keys: spot the anomaly on the timeline, `Enter` to drill
into replay at that exact column, `Esc` back to live. The cursor line always shows the
nearest recorded event.

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/timeline.svg" width="920" alt="gpuviewer timeline view: hours of utilization and VRAM history as solid strips with an event lane and time cursor">
</p>
<p align="center"><sub><em>The timeline zooms from 1h to 7d (<code>+</code>/<code>-</code>). Each column is the recorded peak —
and time that wasn't recorded stays <strong>blank</strong>, never painted as zero. The footer says exactly how much is real: "12h (8h recorded)".</em></sub></p>

## The task manager that remembers

The live view is a full GPU task manager — and every number on it has its "why" next to
it, and its history behind it.

- **Process table that remembers.** `j`/`k` select a row (the selection follows the
  process, not the row number, across re-sorts and ticks), `S` cycles the sort
  (mem · util · cpu · pid · name · runtime), `/` filters by name, command line, user,
  container or pid, `u` merges every GPU's processes into one list. Processes that left
  the GPU this session stay in a **recently exited** section (`x` toggles it) with when
  they were gone by, how long they were seen and their peak VRAM. A list cut off by the
  pane says "+N more", never stops silently.
- **Per-process lifetime record.** `Space` opens the detail for the selected row: full
  command line, user, container, start time and runtime, first seen and seen-for, VRAM and
  util now and at peak with sparklines (their scale stated), and the **device energy
  while it ran**. `Enter` there jumps to replay at the moment the process was first seen.
- **Multi-GPU overview.** `o` shows one card per GPU — util, VRAM, temperature,
  power/limit, fan, clock, process count, LOST/STALE status — plus host CPU and RAM. `0`-`9`
  jump straight to a GPU in any mode.
- **The "why" badge.** The selected GPU's tab says why it is where it is: `THERMAL
  THROTTLE`, `POWER CAP`, `HW SLOWDOWN` (driver facts, shown plainly), or a recent
  inference whose premise still holds — `VRAM pressure (likely)`, `HANG suspected
  (likely)` — or `IDLE — low-power cadence`.
- **Device info panel.** `i` lists everything the driver will say: PCIe link as
  "Gen4 x8 of Gen4 x16" (width shown, never judged), power limit now vs at startup,
  clocks, P-state, memory-controller busy, ECC, edge/junction/memory temps, voltage, fan
  % and rpm. Every unreadable field is "—".
- **Chart panels.** `v` cycles util·VRAM → power·temp → clocks·fan → engines; `[`/`]`
  zoom the live window from 1m to 1h, backfilled from the 10s rollups once it reaches
  past the in-memory ring (and labeled as such). A throttle strip under the chart marks
  throttled time in red, readable-and-quiet time as a dim dot, and unobservable time as
  blank.
- **Quality of life.** `?` shows every key; the mouse selects tabs, scrolls the story and
  process list and moves the timeline cursor; terminals down to 60×16 get a compact layout
  (smaller ones get a one-line "terminal too small" notice, not a squashed lie);
  `NO_COLOR`/`--color never` move every color's meaning onto bold/dim/reverse.

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/process.svg" width="880" alt="gpuviewer process detail popup in replay: the command line, first recorded time and seen-for span, VRAM and util peaks with sparklines, and device energy while it ran, shared with one other process" />
</p>
<p align="center"><sub><em>Process detail (<code>Space</code>) over the demo recording: the run as recorded, its peaks, and the device
energy while it ran — labeled as approximate from 10s averages and as shared with the other process on that GPU.</em></sub></p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/overview.svg" width="880" alt="gpuviewer multi-GPU overview: host CPU and RAM, then one card per GPU with util and VRAM bars, temperature, power against its limit, fan, clock and process count" />
</p>
<p align="center"><sub><em>The overview (<code>o</code>) on simulated GPUs. An unread value is "—" — here the simulated Arc reports no VRAM use — never 0.</em></sub></p>

## What it tells you

Example narrations, in the exact shape the event engine emits them. The tag is the
confidence tier: facts are observed state transitions; inferences always say "likely" in
the sentence itself and carry the raw numbers in an auditable evidence field.

- `[fact]` GPU0 began throttling (thermal) — clocks 2520→1815 MHz
- `[fact]` GPU0 stopped throttling after 1m 31s
- `[likely]` GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min (largest holder: python pid 4521)
- `[likely]` GPU0 sat idle 47s while python (pid 4521) stayed attached — likely a dataloader or checkpoint stall
- `[likely]` GPU0: python (pid 4521) likely hung — held 20.1 GiB for 10m 12s with zero GPU activity, process still alive
- `[likely]` ollama (pid 7777) loaded 11.3 GiB but GPU1 is ~idle while its CPU runs hot — likely partial CPU offload (model may not fit in VRAM)
- `[fact]` GPU0 driver reported Xid 79: GPU has fallen off the bus (python pid 4521)
- `[fact]` GPU0 reported 2 new uncorrectable ECC memory errors (3 since driver load)
- `[fact]` GPU0 power limit lowered 450→350 W
- `[likely]` GPU0 PCIe link likely degraded — Gen1 x16 under load for 1m 0s (supports Gen4)
- `[likely]` host likely asleep for 6h 12m (23:58:10–06:10:31) — nothing was recorded; the gap is the machine suspended, not the GPU idle
- `[fact]` collection stalled 42.0s — no frames were taken; the data gap is recorded, last good frame at 02:14:31
- `[fact]` python (pid 4521) left GPU0, freeing 21.3 GiB

Inference thresholds are deliberately conservative — a hang is only narrated after ten
unbroken minutes of held VRAM with zero engine activity, and any break in the premise drops
the claim silently. A degraded PCIe link is only judged while the GPU is busy (links slow
down at idle by design), and only by generation — laptop boards wired x8 report a x16
maximum, so the width is shown but never judged. A confidently-wrong narration is worse
than no narration.

Xid errors are read from the kernel log, which needs `CAP_SYSLOG` where
`kernel.dmesg_restrict=1` (the Ubuntu/Debian default); without it gpuviewer simply records
no Xid events, and `gpuviewer doctor` tells you which case you are in.

## The morning-after digest

Plain text, no ANSI, paste-able into Slack or a bug report:

```console
$ gpuviewer report --since 22:00
gpuviewer report — 2026-06-06 22:00 .. 2026-06-07 08:41 (23 events: 17 facts, 6 inferences)

GPU0 (GeForce RTX 4090): util avg 81% / max 99%, temp max 88°C, mem max 23.3 GiB, throttle buckets 14
GPU1 (Radeon RX 7900 XTX): util avg 12% / max 87%, temp max 71°C, mem max 12.4 GiB, throttle buckets 0

23:41:07  INFO  [fact]    ollama (pid 7777) attached to GPU1, using 11.3 GiB
02:14:31  WARN  [fact]    GPU0 began throttling (thermal) — clocks 2520→1815 MHz
02:14:48  INFO  [likely]  GPU0 sat idle 17s while python (pid 4521) stayed attached — likely a dataloader or checkpoint stall
02:16:02  INFO  [fact]    GPU0 stopped throttling after 1m 31s
03:02:11  WARN  [likely]  GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min (largest holder: python pid 4521)
06:58:40  INFO  [fact]    python (pid 4521) left GPU0, freeing 21.3 GiB
```

`report --json` prints the same digest as one JSON object (`"type":"report"`) for scripts
and dashboards.

## Install

```sh
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.sh | sh
# Windows (PowerShell)
irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex
# Homebrew (macOS / Linux)
brew install singhpratech/tap/gpuviewer
```

Every channel installs all three programs: `gpuviewer` (CLI + terminal UI),
`gpuviewer-gui` (desktop window app) and `gpuviewer-tray` (background recorder). The
scripts verify the download's SHA256 against the release's checksum file before
installing into your user bin dir, and never need root/admin.

From crates.io, or from source:

```sh
cargo install gpuviewer-tui          # the `gpuviewer` binary
cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui   # all three, from a clone
```

Packaged builds (Linux `tar.gz`/`.deb`/`.rpm`/AppImage, Windows `zip`, macOS `tar.gz` —
with checksums and build-provenance attestations) are produced per release tag. The
AppImage opens the window app by default (`--tui` for the terminal UI). Every
install path, platform note (Windows SmartScreen, macOS quarantine), and verification step
lives in [`docs/packaging/installing.md`](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md).

## Quick start

```sh
gpuviewer                            # live TUI — already recording
gpuviewer demo                       # 8h simulated incident, opens at the throttle onset
gpuviewer report --since 12h         # the digest above, from your real history
gpuviewer export --since 2h oom.gpvr # shareable incident slice
gpuviewer export --since 01:00 --until 03:00 night.gpvr   # just the incident
gpuviewer view oom.gpvr              # replays anywhere — no GPU required
gpuviewer doctor                     # what this build can see here — paste into bug reports
gpuviewer --once                     # nvidia-smi-style plain-text snapshot (records nothing)
gpuviewer config                     # where config.toml lives and each key's effective value
gpuviewer-tray                       # keep recording in the background, from the system tray
gpuviewer-gui                        # the desktop app (dashboard, timeline, replay, process records)
```

Process rows carry the command line (`python train.py --config big.yaml`), so three
`python` processes are told apart; values of secret-looking arguments (`--hf-token=…`,
`--password …`, `*_API_KEY=…`) are redacted at capture. Exports leave command lines out
unless you pass `--keep-cmdline` — a `.gpvr` is made to be shared.

No GPU? No problem — `--mock` (also the automatic fallback) runs the full TUI on simulated
GPUs. Mock data is always labeled "(mock data)" and records to a separate database, never
your real history.

**Boot-time recording.** "Always-on" means by virtue of normal use — there is deliberately
no daemon. If you want the recording running from login instead, run the headless stream
under a systemd user unit; a ready-made example with mild, GPU-safe hardening (and a
comment explaining every directive) ships at
[`docs/packaging/gpuviewer.service`](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/gpuviewer.service) —
`systemctl --user enable --now gpuviewer.service`. The per-database instance lock makes
this safe alongside the interactive TUI: while the unit holds the recording, a TUI you
open by hand runs live-only (and says so), and `report`/replay/`view` read the same
history concurrently.

**Keep recording after you close it — the tray.** `gpuviewer-tray` puts the recorder in
your system tray: closing a gpuviewer window no longer stops the recording; only the
tray's right-click **Quit** does (a clean stop — the recording's tail and its stop mark are
written). The icon's color shows the GPUs' state (idle, busy, throttling, lost, unknown),
the tooltip lists util/VRAM/temperature per GPU ("—" for an unreadable value, never 0),
left-click opens `gpuviewer-gui` when it is installed (else the TUI in a terminal) — where
replay reads the tray's recording — and the menu has Pause/Resume recording and a "Start at
login" checkbox (Linux autostart entry, macOS LaunchAgent, Windows HKCU Run). It supervises
`gpuviewer --json` as a child, so it is the same recorder, lock and clean-shutdown path as
the TUI. While the tray records, a gpuviewer you start does not compete for the history
file: it runs live-only and says "recorded by gpuviewer-tray". If a gpuviewer was recording
before the tray started, the tray takes over within about a second of it exiting. The tray
ships in every release archive and package (Linux needs a StatusNotifierItem host — KDE,
Cinnamon, or GNOME with the AppIndicator extension).

**The desktop app.** `gpuviewer-gui` is the same flight recorder with a window: a live
dashboard (per-GPU cards with a why-badge, the "why it's slow" banner with its FACT/LIKELY
basis, reading tiles, utilization + VRAM over 1m–24h with observed-throttle shading and
event markers, power/temperature/clock mini charts, a process manager and the narrated
feed), an all-GPUs overview, the timeline, replay of the 10s rollups, a per-process record
(whole run, peak VRAM, throttled time, device energy "shared with N processes", Rewind,
Export .gpvr), the report and settings. It reads the recording read-only and gets live data
from a `gpuviewer --json` child; recording is the tray's job, so it starts `gpuviewer-tray`
if it is not running — closing the window never stops the recorder (`--no-tray` makes the
window record instead). Unavailable readings render "—" with the reason on hover. It ships in
every release archive and package — the Linux menu entry, the AppImage's default, and the
Windows Start-menu shortcut all open it (try `gpuviewer-gui --mock`). So far it has run on
Linux only, and only with software rendering; the Windows and macOS builds are compiled and
tested in CI but have not been run on a desktop yet.

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png" width="880" alt="gpuviewer-gui live dashboard over the mock sims: device cards with a thermal-throttle badge, the why-it-is-slow banner marked FACT, reading tiles, the utilization and VRAM chart with throttle shading, and power, temperature and SM-clock mini charts" />
</p>

**Config file.** Flags you retype every launch can live in `config.toml` (Linux
`$XDG_CONFIG_HOME/gpuviewer/` else `~/.config/gpuviewer/`, macOS
`~/Library/Application Support/gpuviewer/`, Windows `%APPDATA%\gpuviewer\`):

```toml
interval_ms = 1000
chart_style = "solid"      # or "braille"
story_filter = "warnings"  # "all" | "warnings" | "facts"
mouse = true
color = "auto"             # "auto" | "always" | "never" (auto honors NO_COLOR)
no_backoff = false
```

Command-line flags win over the file. An unknown key or bad value is a warning, never a
failed start; `gpuviewer config` prints the effective values and where each came from.

**Scripting and agents.** One NDJSON frame per tick plus that tick's narrated events, every
metric nullable, versioned and conformance-tested:

```sh
gpuviewer --json --once              # one frame + its events to stdout, then exit 0
```

The stream contract — frames *and* events in one timestamped stream, JSON Schema, written
compatibility promise — is [`docs/spec/ndjson-v1.md`](https://github.com/singhpratech/gpuviewer/blob/main/docs/spec/ndjson-v1.md). Events can
also drive your own plumbing: `--on-event 'CMD'` runs a command per event with
`GPV_EVENT_*` in the environment (rate-capped), e.g.
`--on-event 'curl -s -d "$GPV_EVENT_TITLE" ntfy.sh/mytopic'`.

## How it compares

The honest version: several good tools own one half of the flight-recorder sentence. The
combination — always-on by virtue of normal use, per-process, scroll-back replay, narrated
causes under a facts-vs-"likely" contract, in one unprivileged binary — is the part that's
ours.

| | gpuviewer | nvtop | all-smi | qmassa | LACT | gpud | netdata |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| Always-on recording, no setup/daemon | ✓ | — | — ¹ | — ¹ | — | ◐ ⁴ | ◐ ³ |
| Scroll-back replay in-tool | ✓ | — | ✓ ¹ | ✓ ¹ | — | — | ✓ ³ |
| Narrated causes, facts vs "likely" | ✓ | — | — | — | ◐ ² | ◐ ⁴ | — |
| Per-process attribution (NVIDIA + AMD + Intel incl. xe) | ✓ | ✓ | ◐ ⁵ | ◐ ⁵ | — | — | — |
| Single unprivileged binary | ✓ | ✓ | ✓ | — ⁶ | — | ◐ ⁴ | — |

¹ all-smi (`record` → `view --replay`) and qmassa (`-t` → `replay`) both ship real TUI
replay — **of recordings you explicitly started beforehand**. Great when you knew the
incident was coming; no help for the one you didn't predict.

² LACT decodes throttle causes on all three vendors and shades them on its charts — in a
live GUI with an in-memory window (ephemeral; no persisted event log, no replay).

³ netdata's history is the real thing (per-second, ~14-day default retention, scrub-back
dashboards) — device-level, as a daemon with per-collector GPU configuration, no per-process
GPU, and threshold alerts rather than causes.

⁴ gpud ships genuine fact-tier events (Xid, kmsg, hw-slowdown) from a single binary — built
as a fleet-health daemon, NVIDIA-focused, no scroll-back timeline, no narration.

⁵ all-smi: multi-vendor including Intel i915 + xe, but no AMD. qmassa: AMD + Intel, no
NVIDIA.

⁶ qmassa's deeper telemetry is sudo-gated.

If one of those fits your problem better, use it — LACT for fan/OC control, netdata for
fleet dashboards, gpud for cluster health verdicts. (Cells reflect our reading of each tool
as of June 2026; corrections welcome.)

## The honesty contract

A flight recorder you can't trust is decoration. Every design decision below exists because
a confidently-wrong number would kill the whole premise:

- **Facts vs inferences.** Every event carries `confidence: fact | likely`. Facts (a
  throttle bit set, a process gone from the list) are asserted plainly. Inferences (stall,
  hang, spillover, OOM ETA) always read as hedged and carry an `evidence` field with the raw
  numbers — visible in the TUI, the digest, and the JSON stream.
- **"Utilization" is duty-cycle, not saturation.** It measures the fraction of time at least
  one kernel was resident — a GPU at "100%" may be nowhere near compute- or bandwidth-bound.
  It is never presented as capacity used.
- **Absence is a normal outcome, not an error.** Every metric is nullable. Driver
  `NOT_SUPPORTED`, missing sysfs/hwmon files, MIG mode, and privilege walls render as
  "unavailable" — never zero, never a crash. Where the reason is knowable it is explained
  in-UI: on WSL2, per-process GPU attribution is unavailable *at the driver level* and the
  process pane says so; without root/`CAP_SYS_PTRACE`, fdinfo can only attribute your own
  processes and the pane shows a "your processes only" hint rather than pretending the list
  is complete.
- **Unrecorded time renders blank.** On the timeline and every chart, a gap in the recording
  is a visible hole — never interpolated, never painted as zero activity.
- **The recorder reports on itself.** A slow driver probe, a missed tick, a pause, or the
  host going to sleep becomes a recorded event ("collection stalled … the data gap is
  recorded", "host likely asleep for 6h 12m") — a hole in the recording never masquerades
  as the GPU having gone quiet. A quarantined-and-recreated history file is narrated as a
  history reset, for the same reason. `systemctl stop`, Ctrl-C and a dropped SSH session
  all end the session cleanly, so its stop mark lands and the next session does not
  misreport it as a crash.
- **Polling must not perturb what it measures.** Idle GPUs are polled on a stretched cadence
  (up to 5× the interval) so monitoring doesn't keep them awake or break GFXOFF; the
  effective cadence is shown in the footer rather than hidden; `--no-backoff` opts out.
- **Self-impact is measured, not assumed.** On the dev machine (RTX 4090 Laptop + Intel
  iGPU, two backends polled at a 1 s interval), 60 s of headless recording costs
  1.6 CPU-seconds — ≈2.7% of one core — at ~25 MiB RSS, and the full TUI measures
  the same ≈2.8%. Numbers vary with GPU count, driver, and kernel; remeasure yours with
  `/usr/bin/time -v gpuviewer --json > /dev/null`.
- **Per-process energy is not measurable — so it is never shown.** No driver meters one
  process's energy. The process detail shows **device energy while it ran**: the whole
  device's power integrated over the time the process was attached, with "(shared with N
  other processes)" when others were on the GPU, "(power unobserved for … of it)" for
  gaps, and "—" when power can't be read. Replay's figure is marked "~… (from 10s power
  averages)".
- **"Seen for" is what was observed, not a lifetime claim.** An exited process shows the
  span gpuviewer saw it for and "gone by" (the first frame it was missing — the exact exit
  time is unknowable). A process already running when gpuviewer started is flagged as such;
  nothing implies data from before gpuviewer was watching.
- **Inferences stay labeled everywhere.** The tab badge reads `VRAM pressure (likely)`;
  a source that cannot report throttling gets no badge at all rather than a reassuring one.
- **Mock data is always labeled.** The footer says "(mock data)" exactly when the data is
  mock — including replays of mock recordings — and mock/demo runs record to separate
  database files, never your real history.
- **No vendor SDK is hard-linked, no vendor CLI is exec'd.** NVML is loaded at runtime; AMD
  and Intel are read straight from the kernel's sysfs/fdinfo interfaces.

## The journey

This project was built research-first, and the research is in the repo:

1. **Study the field before writing code.** [`docs/research/`](https://github.com/singhpratech/gpuviewer/blob/main/docs/research/) holds the
   June-2026 evidence — the market gap, every competitor's actual capabilities (with issue
   numbers), the vendor API minefield, and the stack decision record
   ([`04-synthesis.md`](https://github.com/singhpratech/gpuviewer/blob/main/docs/research/04-synthesis.md)). The architecture wasn't guessed;
   it was argued in writing.
2. **Learn from other people's scars.** No vendor SDK is hard-linked because soname churn
   broke btop on AMD twice. NVML is loaded by its versioned name (`libnvidia-ml.so.1`)
   because the bare `.so` only exists with the CUDA toolkit installed. Polling is adaptive
   because monitoring tools have kept GPUs awake (bottom #1291) and broken GFXOFF. WSL2's
   per-process wall is detected and explained because crashing on it is a known trap
   (nvtop #459).
3. **Mock-first, so everything is testable.** The full suite passes on machines with no
   GPU: a deterministic mock backend implements the same trait as the real ones, sysfs/fdinfo
   collectors read from committed fixture trees, and the NDJSON contract has a conformance
   suite that runs the built binary against the spec.
4. **Ship the recorder, then the narrator, then the time machine.** History rollups came
   first, then the event engine with the facts-vs-likely contract, then scroll-back replay,
   then `.gpvr` export, and most recently the zoomed-out timeline — each layer riding on the
   one before it.

## Status

**v0.3.0.** Install paths: [`docs/packaging/installing.md`](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md).

| Platform | Backends |
|---|---|
| Linux | NVIDIA (NVML, runtime-loaded) · AMD (sysfs/`gpu_metrics`/fdinfo) · Intel (i915 + xe) |
| Windows | NVIDIA (NVML device truth + PDH per-process fill, joined by LUID↔PCI match) · cross-vendor WDDM (PDH: NVIDIA/AMD/Intel device + per-process) |
| macOS Apple Silicon | Device-level only — per-process GPU is OS-prohibited and the UI says so, never fakes it. Metal (memory budget) plus, new in 0.3, utilization / in-use memory (IOKit) and GPU power / clock (IOReport) from private macOS interfaces — labeled "not yet verified on real Apple Silicon hardware" until they are |

Missing drivers degrade rather than fail, so the quickest way to see what you get on your
box is to run it — and `--mock` works with no GPU at all. If something looks wrong,
[open an issue](https://github.com/singhpratech/gpuviewer/issues); reports from real
hardware are the most useful thing you can send.

In the binary today:

- **Backends:** NVIDIA (NVML, runtime-loaded — never hard-linked), AMD (sysfs/hwmon +
  versioned `gpu_metrics` throttle decoders v1.0–v3.0, including the MI300 residency
  counters, + fdinfo with the standardized `drm-resident-*` keys and media engines), Intel
  (fdinfo in both the i915 and xe dialects + sysfs, xe card→pkg power fallback),
  deterministic mock fallback. Devices deduped across
  backends by PCI address.
- **Always-on recording:** SQLite (WAL) 10s/1m rollups + an append-only event log, with
  per-process rollups (memory, util, CPU%, container identity and redacted command line
  when knowable), retention
  sweeps, and corrupt-database quarantine. Raw 1 Hz samples never touch disk — the live
  window rides in RAM rings.
- **Timeline overview:** the whole recording as solid strips, 1h–7d zoom, peak-per-column
  (labeled as such), event lane, time cursor with nearest-event readout, `Enter` drills into
  replay at the cursor. Gaps stay blank.
- **Scroll-back replay:** `r` from the live view, or `Enter` on any event in the story feed
  to jump straight to it; scrub by 10s/5m; works on your real history, the demo, and
  exported recordings.
- **Narrated events:** throttle onset/recovery with clock deltas, process attach/exit with
  freed VRAM, VRAM-pressure ETA, idle gap, suspected hang, CPU spillover, NVIDIA Xid errors
  from the kernel log, uncorrectable ECC errors, power-limit changes, a PCIe link stuck
  below its generation under load, host suspend, collector stall/slow-probe/pause
  self-reports, device lost/returned, recording start/stop/degraded, history reset.
- **Task manager:** sortable, filterable process table with stable selection, a
  recently-exited section, an all-GPUs list, and a per-process detail popup (lifetime,
  peaks, sparklines, device energy while it ran, rewind to first sighting); multi-GPU
  overview; device info panel; the per-GPU "why" badge.
- **Metrics:** util, VRAM, power vs limit, temperatures (edge, plus junction/memory where
  exposed), clocks, fan % and rpm, P-state, memory-controller busy, encoder/decoder,
  PCIe link, ECC, voltage, Intel per-engine split (render/copy/video/compute, when every
  client is visible); per-process user and start time on Linux; host CPU and RAM.
- **Charts:** four panel sets (`v`), live zoom 1m–1h (`[`/`]`) with rollup backfill, a
  throttle strip; braille step-outline (default) or solid fill (`c`); every chart breaks
  honestly at recording gaps and says "n/a on this device" / "live only" instead of
  drawing a zero line.
- **Background tray:** `gpuviewer-tray` keeps recording after every window is closed,
  until its menu's Quit.
- **Desktop app:** `gpuviewer-gui` (iced) — live dashboard, overview, timeline, replay,
  process records, report and settings over the same recording.
- **Subcommands and sinks:** `report` (plain-text digest, or `--json`), `demo` (pre-seeded
  incident), `export`/`view` (shareable `.gpvr` incident files that replay anywhere, no GPU
  required; `--until` bounds the window), `doctor` (what this build can see here),
  `--json` (NDJSON contract v1 with JSON Schema and a conformance test that runs the built
  binary), `--once` (plain-text snapshot), `config` (config file report), `--on-event`
  command sink, adaptive idle backoff.
- **Tests:** the full suite passes on machines with no GPU — everything runs against the
  mock backend and committed sysfs/fdinfo fixture trees.

Not in it yet:

- A real-desktop run of the GUI and tray on Windows and macOS, and of the Apple Silicon
  IOKit/IOReport readings on a real Mac — both are compiled and tested in CI only.
- Soak across the full driver matrix, which is a manual checklist by design: CI stays
  GPU-free so the whole suite runs on any machine, including yours.

## Architecture

```
gpuviewer-core      trait GpuBackend (nvtop's vtable, translated to Rust)
                    ├─ nvidia: nvml-wrapper (runtime dlopen, never hard-linked)
                    │          + on Windows: per-process fill from the shared PDH snapshot
                    ├─ amd:    sysfs/hwmon/gpu_metrics(v1.1–v3.0)/fdinfo (zero library deps)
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

Built in Rust, all-Rust dependency tree. Missing drivers degrade gracefully,
`NOT_SUPPORTED` is a normal per-metric outcome, and the tool never out-consumes what it
monitors (adaptive polling; low-power cadence surfaced in the footer).

### Keybinds

Every navigation key has a letter alias — Mac laptops have no `PgUp`/`PgDn`/`Home`/`End`
and terminals tend to eat the `Fn`+arrow substitutes. One rule across all modes:
`w`/`a`/`s`/`d` mirror the arrows, `A`/`D` (shifted) mirror `PgUp`/`PgDn`, `g`/`G`
mirror `Home`/`End`.

`?` opens the full key map in any mode. Overlays take keys first, in the order help →
process detail → process filter → the mode underneath, and `Esc` closes the top overlay
instead of quitting.

| Live | |
|---|---|
| `q` / `Esc` | quit (`Esc` first closes the info panel / clears a process filter) |
| `←` `→` / `a` `d` / `Tab` / `Shift-Tab` | switch device |
| `0`–`9` | jump to GPU N (the number on its tab) |
| `o` | multi-GPU overview (`↑` `↓` / `j` `k` select, `Enter` opens, `o` / `Esc` close) |
| `i` | device info panel |
| `p` | pause/resume collection |
| `↑` `↓` / `w` `s` then `Enter` | jump to a story-feed event |
| `r` | replay at the newest recorded moment |
| `t` | timeline overview |
| `v` | chart panels: util·VRAM · power·temp · clocks·fan · engines |
| `[` / `]` | live chart window wider / narrower (1m · 5m · 15m · 1h) |
| `c` | chart style: braille ↔ solid |
| `f` | story filter: all · warnings+ · facts only |
| `?` | help overlay |
| `Ctrl-C` | quit (any mode) |

| Processes (live and replay) | |
|---|---|
| `j` / `k` | select a process row |
| `S` | sort: mem · util · cpu · pid · name · runtime |
| `/` | filter (name, command line, user, container, pid); `Enter` keeps it, `Esc` clears it |
| `Space` | process detail; `Enter` there rewinds to its first sighting, `Esc` closes |
| `x` | show/hide recently exited processes (live) |
| `u` | all GPUs' processes in one list |
| mouse wheel | move the selection |

| Replay | |
|---|---|
| `Esc` / `r` | back to live (inert in `view` — a file has no live mode behind it) |
| `←` `→` / `a` `d` | scrub 10s |
| `PgUp` / `PgDn` / `A` / `D` | scrub 5m |
| `Home` / `g` | oldest recorded moment |
| `End` / `G` | newest recorded moment |
| `↑` `↓` / `w` `s` then `Enter` | jump to the selected event |
| `0`–`9` / `i` / `v` | jump to GPU · info panel · chart panels |
| `t` / `c` / `f` | timeline · chart style · story filter |

| Timeline | |
|---|---|
| `t` / `Esc` | back to live (to the pinned replay in `view` — a file has no live mode) |
| `+` / `-` | zoom: 1h · 3h · 6h · 12h · 24h · 48h · 7d |
| `←` `→` / `a` `d` | move the time cursor (footer shows the nearest event) |
| `PgUp` / `PgDn` / `A` / `D` | jump 10 columns |
| `Home` / `End` / `g` / `G` | window edges |
| `Tab` / `Shift-Tab` / `0`–`9` | switch device |
| `Enter` | **drill into replay at the cursor** |
| click / wheel | move the time cursor |

### Retention defaults

| | granularity | kept for |
|---|---|---|
| recent past | 10s rollups | 48 hours |
| long tail | 1m rollups | 30 days |
| event log | every event | 30 days |

History lives in your user data directory, resolved per-OS:

| | default `history.db` location |
|---|---|
| Linux | `$XDG_DATA_HOME/gpuviewer` → `~/.local/share/gpuviewer` |
| macOS | `~/Library/Application Support/gpuviewer` |
| Windows | `%LOCALAPPDATA%\gpuviewer` |

`--db` overrides it, `--no-persist` disables recording (which the replay view and `report`
need). `--mock` records to `history-mock.db` and `demo` to `history-demo.db` — your real
history is never polluted by simulations, and recording the wrong flavour into a database
is refused before a single row lands. One recorder owns a database at a time (an exclusive
lock on `<db>.lock`); a second gpuviewer opened by hand runs live-only and says so.

### Roadmap

- **Windows** reads device truth from NVML and per-process VRAM/util from the Windows GPU
  performance counters — the numbers NVML architecturally cannot see under WDDM, which is
  where Task Manager misleads. The cross-vendor WDDM backend covers AMD and Intel (and
  NVIDIA without NVML) over the same counters plus DXGI and D3DKMT.
- **macOS Apple Silicon** reads device-level telemetry through Metal, IOKit's
  PerformanceStatistics and IOReport (the last two unverified on real hardware until the
  release check passes). Per-process GPU attribution is prohibited by the OS for
  third-party tools, so the UI says so and blames the OS rather than going quiet.
- **Next:** a Prometheus exporter, multi-host views, a signed macOS `.app`, and
  vendor-depth Windows AMD/Intel beyond what the WDDM counters expose.

Deliberately not chasing: fan/OC control (LACT owns it), a daemon/client split ("always-on"
means by virtue of normal use — for boot-time recording, run `gpuviewer --json` under your
own systemd user unit; an example ships at
[`docs/packaging/gpuviewer.service`](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/gpuviewer.service)), cluster views, and
eBPF causal tracing (we hand off to profilers: "idle gap at 02:14:31 — if recurring,
capture a trace").

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/singhpratech/gpuviewer/blob/main/LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](https://github.com/singhpratech/gpuviewer/blob/main/LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.

---

<div align="center">

&copy; [Prateek Singh](https://theaivibe.org/about)

</div>
