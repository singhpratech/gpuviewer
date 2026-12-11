<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/icon/gpuviewer.svg" width="96" alt="gpuviewer icon — a dark GPU-chip plate carrying a cyan utilization waveform, crossed by an orange flight-recorder playhead" />
</p>

<h1 align="center">gpuviewer</h1>

<p align="center"><strong>The GPU task manager that remembers what happened and tells you why.</strong></p>

<p align="center">
Your training run stalled at 2am? Scroll back and see why.<br />
gpuviewer records your GPUs and the processes on them while it is open, and tells you in
plain English what happened — throttling, VRAM running out, a GPU sitting idle while your
job held it, a process that died.
</p>

<p align="center">
  <a href="https://crates.io/crates/gpuviewer-tui"><img alt="crates.io" src="https://img.shields.io/crates/v/gpuviewer-tui?logo=rust&label=crates.io&color=brightgreen" /></a>
  <a href="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="#license"><img alt="license: MIT or Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" /></a>
  <a href="#platform-support"><img alt="platforms: Linux, Windows, macOS" src="https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20macOS-informational" /></a>
</p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png" width="920" alt="gpuviewer-gui live dashboard on simulated GPUs: a device rail with a thermal-throttle badge, one large utilization and VRAM chart headed 'Thermal throttling since 09:24:48' marked FACT with a Rewind to onset link, legend chips showing each live reading, throttle shading and event markers, sparklines for power, temperature, clock and fan, and the Processes and events drawer" />
</p>
<p align="center"><sub><em>The desktop app on simulated GPUs (<code>gpuviewer-gui --mock</code>, labeled "Simulated data").
The chart's heading names the cause, says it is a FACT from the driver's throttle bit, and rewinds to the moment it started.</em></sub></p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#why-gpuviewer">Why</a> ·
  <a href="#tour">Tour</a> ·
  <a href="#how-it-compares">Compare</a> ·
  <a href="#platform-support">Platforms</a> ·
  <a href="https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md">Guide</a> ·
  <a href="https://github.com/singhpratech/gpuviewer/blob/main/docs/manual/README.md">Manual</a> ·
  <a href="https://singhpratech.github.io/gpuviewer/">Website</a>
</p>

## Install

Pick one. Every channel installs all three programs: `gpuviewer` (terminal UI and CLI),
`gpuviewer-gui` (desktop app) and `gpuviewer-tray` (background recorder).

```sh
brew install singhpratech/tap/gpuviewer                         # macOS, Linux
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray         # any platform, Rust 1.95+
curl -fsSL https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.sh | sh   # Linux, macOS
irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex        # Windows (PowerShell)
```

Or download a `.deb`, `.rpm`, AppImage (Linux), `.zip` (Windows) or `.tar.gz` from
[Releases](https://github.com/singhpratech/gpuviewer/releases) — each with SHA256 checksums
and build-provenance attestations. The Homebrew tap's formula is moved to a new release by
the tap's bump workflow, run by hand on release day with a daily schedule as a backstop
(publishing a release does not trigger it yet): it takes the checksums from the release's
SHA256SUMS and runs `brew audit`, `install` and `test` on Linux before committing, then
tests on macOS. No root, no daemon, no kernel module. Details:
[install guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md).

**NVIDIA: `nvidia-smi` is not required**, and neither is the CUDA toolkit. gpuviewer reads
NVML, the library that ships inside every NVIDIA driver (`libnvidia-ml.so.1` on Linux,
`nvml.dll` on Windows), and loads it at run time; AMD and Intel need nothing extra.

**Try it without a GPU:**

```sh
gpuviewer demo
```

That seeds 8 hours of simulated history (labeled as simulated, kept in its own file) and
opens scrolled back to the night's last throttle onset. The first thing you see is the
answer, not a gauge.

## Why gpuviewer

- **It remembers.** History and events are recorded just because gpuviewer is open — no
  daemon to set up, no `record` command you had to run *before* things went wrong. Replay
  any recorded moment of the last 48 hours in 10-second detail; 1-minute history and the
  event log are kept for 30 days.
- **It explains why.** Throttle onset with its cause and the clock drop, VRAM climbing
  toward full with an ETA, an idle gap while your job held the GPU, a suspected hang, a PCIe
  link running below its generation, NVIDIA Xid errors — narrated as sentences, with the
  raw numbers attached.
- **Every process, including the ones that already exited.** Processes that left the GPU
  stay on screen with how long they were seen and their peak VRAM. Any row opens a lifetime
  record and rewinds to the moment it appeared.
- **One tool for NVIDIA, AMD, Intel and Apple.** Linux (NVIDIA, AMD, Intel i915 and xe),
  Windows (NVML plus the WDDM counters for all three vendors) and Apple Silicon at the
  device level. See [what has been verified where](#platform-support).
- **Honest by design.** Facts and inferences are different things: anything inferred says
  "likely" and shows its evidence. A reading the driver won't give is "—", never 0. Time
  that wasn't recorded is a gap, never a flat line.
- **Runs in the tray.** `gpuviewer-tray` keeps recording after you close every window,
  until you choose Quit — and can start at login.

## Tour

### The dashboard tells you why it's slow

The desktop app's live dashboard (above) puts the cause first: a banner with the reason and
its basis (FACT or LIKELY), then the readings, then utilization and VRAM over 1 minute to
24 hours with throttled time shaded and every event marked.

### Every process gets a lifetime record

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-process.png" width="880" alt="gpuviewer-gui process record for 'python train.py --config configs/llama-7b.yaml': seen for 6h 0m, peak VRAM 22.8 GiB, mean util 81%, throttled 2h 41m, device energy ~1.75 kWh shared with 1 process, 25m not recorded shown as a hatched gap, and the events during the run" />
</p>
<p align="center"><sub><em>Simulated data. The whole run, its peaks, how long the GPU was throttled while it ran, and the device energy
while it ran — labeled as whole-GPU, shared with the other process, from 10s averages. The 25 minutes gpuviewer wasn't running stay hatched.</em></sub></p>

### The timeline shows the whole night

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-timeline.png" width="880" alt="gpuviewer-gui timeline over six hours for three simulated GPUs, with an event lane, throttle bands and a hatched gap where nothing was recorded" />
</p>
<p align="center"><sub><em>1 hour to 7 days. Red bands are observed throttling; hatching is time nothing was recorded — gpuviewer off or the
host asleep, never drawn as an idle GPU. Click anywhere to replay that moment.</em></sub></p>

### The same recorder in your terminal

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/replay.svg" width="880" alt="gpuviewer terminal UI in replay: charts, process table, throttle gauges and the narrated story feed, scrolled back to a throttle onset" />
</p>
<p align="center"><sub><em><code>gpuviewer demo</code>: replay, scrolled back to a throttle onset. <code>Enter</code> on any event in the story feed jumps there.</em></sub></p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/timeline.svg" width="880" alt="gpuviewer terminal timeline: hours of utilization and VRAM as solid strips with an event lane and a time cursor" />
</p>
<p align="center"><sub><em>Timeline (<code>t</code>): find the anomaly, press <code>Enter</code> to drill into replay at that column.
The footer says how much of the window is real: "12h (8h recorded)".</em></sub></p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/process.svg" width="880" alt="gpuviewer terminal process detail popup: command line, first recorded time, seen-for span, VRAM and util peaks with sparklines, device energy while it ran" />
</p>
<p align="center"><sub><em>Process detail (<code>Space</code>): command line, peaks, sparklines, device energy while it ran. <code>Enter</code> rewinds to its first sighting.</em></sub></p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/overview.svg" width="880" alt="gpuviewer terminal multi-GPU overview: host CPU and RAM, then one card per GPU with util and VRAM bars, temperature, power against its limit, fan, clock and process count" />
</p>
<p align="center"><sub><em>Overview (<code>o</code>): one card per GPU. The simulated Arc reports no VRAM use, so it shows "—", not 0.</em></sub></p>

### The morning after

```sh
gpuviewer report --since 22:00                        # plain-text digest of the night, paste-able anywhere
gpuviewer export --since 01:00 --until 03:00 night.gpvr   # just the incident, as one file
gpuviewer view night.gpvr                             # replay it on any machine, no GPU needed
gpuviewer --json                                      # NDJSON stream of frames and events, for scripts and agents
```

A `.gpvr` leaves process command lines out unless you pass `--keep-cmdline`, and
arguments matching a documented set of secret patterns (`--hf-token=…`, `*_API_KEY=…`,
URL passwords, bare `hf_…`/`ghp_…`/`sk-…` tokens, `docker login -p` — the full list is in
the guide) are redacted the moment they are read;
anything in an unrecognized shape is not, so review before sharing. Everything else — every key, the config file, boot-time recording, retention — is in
the [user guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md).

## How it compares

nvidia-smi, nvtop, nvitop, btop and Task Manager are good at showing you *right now*, and
several are more mature than gpuviewer. Pick them for that. gpuviewer is for the incident
nobody was watching.

| | gpuviewer | nvidia-smi | nvtop | nvitop | btop | Task Manager | NVIDIA App |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| Keeps GPU history after you close it | ✓ | ◐ ¹ | — | — | — | — | ? |
| Narrates *why* (throttle cause, VRAM trend, stalls) | ✓ | ◐ ² | — | — | — | — | ? |
| Shows processes that already exited | ✓ | — | — | — | — | — | ? |
| NVIDIA + AMD + Intel (+ Apple) | ✓ | — | ✓ | — | ◐ ³ | ✓ ⁴ | — |
| Both a GUI and a TUI | ✓ | — | — | — | — | — | — |
| Keeps recording from the tray | ✓ | — | — | — | — | — | ? |
| Export an incident, replay it elsewhere | ✓ | ◐ ¹ | — | — | — | — | ? |

✓ yes · ◐ partly · — no · ? we don't know

¹ nvidia-smi can log to a CSV file (`--query-gpu … --loop -f`) if you start it
beforehand; there is no replay.
² `nvidia-smi -q -d PERFORMANCE` shows the *current* throttle reasons; nothing is narrated
or kept.
³ GPU support depends on the btop version and platform; device-level, no per-process GPU.
⁴ Windows only.

The NVIDIA App column is marked "?" where we could not confirm the behavior. Cells
reflect our reading of each tool's documentation as of December 2026 —
[corrections welcome](https://github.com/singhpratech/gpuviewer/issues). A longer
comparison, including all-smi, qmassa, LACT, gpud and netdata, is in
[`docs/research/`](https://github.com/singhpratech/gpuviewer/tree/main/docs/research).

## Honest by design

A flight recorder you can't trust is decoration, so gpuviewer keeps a written contract:

- every event is tagged `fact` or `likely`, and every inference shows the numbers behind it;
- "utilization" is labeled duty cycle, not capacity;
- a reading the driver won't give is "—", never 0; time that wasn't recorded is a gap;
- the recorder narrates its own failures — stalls, sleep, a full disk, a reset history;
- per-process energy is never claimed (no driver measures it); the app shows device energy
  while the process ran, and says when it was shared;
- simulated data is always labeled, and never recorded into your real history.

Read the full contract: [`docs/honesty.md`](https://github.com/singhpratech/gpuviewer/blob/main/docs/honesty.md).

## Platform support

| Platform | GPUs | Status |
|---|---|---|
| Linux | NVIDIA (NVML) | **Verified** on real hardware: RTX 4090 Laptop |
| Linux | Intel (i915 and xe) | **Verified** on a real Intel iGPU (i915), where unprivileged it exposes only a few metrics. The xe driver and Intel Arc cards: fixture-tested only |
| Linux | AMD (sysfs, `gpu_metrics`, fdinfo) | **Fixture-tested** against synthetic sysfs trees and binary blobs; not yet run on real AMD hardware |
| Windows | NVIDIA (NVML + PDH), AMD and Intel (WDDM counters) | **Compiles and passes CI** on Windows (mock backend); not yet run on a real Windows GPU |
| macOS, Apple Silicon | Apple GPU, device level | **Live but unverified**: the backend ships and compiles in CI, but has not yet run on a real Mac. Utilization, power and clock come from private macOS interfaces and are labeled unverified in the app until they are tested on real hardware. Per-process GPU is not possible — macOS does not allow it, and the app says so |

The desktop app and the tray have run on Linux; on Windows and macOS they compile and pass
their tests in CI. Missing drivers degrade instead of failing, so the quickest way to find
out what you get is to run it.

### Help wanted: run it on your hardware

If you have an AMD GPU, an Intel Arc card, a Windows machine or an Apple Silicon Mac, you
can move a row of that table from "unverified" to "verified":

```sh
gpuviewer doctor
```

Then [open a hardware report](https://github.com/singhpratech/gpuviewer/issues/new?template=hardware-report.yml)
with its output. It lists what this build can see on your machine — OS and kernel,
backends, GPU models and driver, which metrics read and which don't — plus your history
file's path with your home directory shown as `~`. Whether everything looked right or
something looked wrong, the report is useful.

## Learn more

- [User guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md) — every view, every key, the tray, config, retention
- [Training manual](https://github.com/singhpratech/gpuviewer/blob/main/docs/manual/README.md) — short animated walkthroughs of every feature: desktop app, terminal, tray
- [Architecture](https://github.com/singhpratech/gpuviewer/blob/main/docs/architecture.md) — backends, storage, testing, roadmap, the journey
- [Honesty contract](https://github.com/singhpratech/gpuviewer/blob/main/docs/honesty.md)
- [Performance](https://github.com/singhpratech/gpuviewer/blob/main/docs/performance.md) — measured cost on real GPUs: per-tick percentiles, idle CPU, a 75-minute soak of the whole stack, 16 × 5,000 scale
- [NDJSON stream spec](https://github.com/singhpratech/gpuviewer/blob/main/docs/spec/ndjson-v1.md)
- [Install guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md)
- [Research and decision records](https://github.com/singhpratech/gpuviewer/tree/main/docs/research)

## Credits

gpuviewer stands on open-source work: iced, ratatui, rusqlite and SQLite, nvml-wrapper,
windows-rs, objc2, ksni, tray-icon, the Fira fonts and more. `gpuviewer about` (or the
window's **About** box, F1) lists every project with its license and home, and each
release archive carries `THIRD-PARTY-NOTICES.txt` with their full license texts.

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
