<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/icon/gpuviewer.svg" width="112" alt="gpuviewer icon: a dark GPU-chip plate carrying a cyan utilization waveform, crossed by an orange recorder playhead" />
</p>

<h1 align="center">gpuviewer</h1>

<p align="center"><em>The GPU task manager that remembers what happened and tells you why.</em></p>

<p align="center">
  <a href="https://crates.io/crates/gpuviewer-tui"><img alt="crates.io" src="https://img.shields.io/crates/v/gpuviewer-tui?logo=rust&label=crates.io&color=brightgreen" /></a>
  <a href="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/singhpratech/gpuviewer/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/singhpratech/gpuviewer/releases"><img alt="release" src="https://img.shields.io/github/v/release/singhpratech/gpuviewer?label=release" /></a>
  <a href="#license"><img alt="license: MIT or Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" /></a>
  <a href="#platform-support"><img alt="platforms: Linux, Windows, macOS" src="https://img.shields.io/badge/platforms-Linux%20%7C%20Windows%20%7C%20macOS-informational" /></a>
  <a href="#platform-support"><img alt="architectures: x86_64 and ARM64" src="https://img.shields.io/badge/arch-x86__64%20%7C%20ARM64-informational" /></a>
</p>

<p align="center">
  <a href="https://singhpratech.github.io/gpuviewer/"><b>Website</b></a> &nbsp;·&nbsp;
  <a href="#install">Install</a> &nbsp;·&nbsp;
  <a href="https://github.com/singhpratech/gpuviewer/blob/main/docs/manual/README.md">Animated manual</a> &nbsp;·&nbsp;
  <a href="https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md">User guide</a>
</p>

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/manual/gui-why.gif" width="920" alt="Animated: gpuviewer-gui on simulated GPUs. The chart's heading reads 'Thermal throttling since 09:24:48', marked FACT; hovering it explains why (SM clock, junction and slowdown temperatures, the driver's throttle bit), and 'Rewind to onset' jumps the whole view back to the moment it started" />
</p>
<p align="center"><sub>The desktop app on simulated GPUs (<code>gpuviewer-gui --mock</code>): the heading names the cause, marks it FACT, and one click rewinds to the moment it started. More in the <a href="https://github.com/singhpratech/gpuviewer/blob/main/docs/manual/README.md">animated manual</a>.</sub></p>

Your training run stalled overnight. Every other monitor shows you a GPU that looks fine *now*.
gpuviewer shows you what happened, and says why:

```text
$ gpuviewer report
14:51:45  WARN  [fact]    GPU0 began throttling (thermal) — clocks 2436→1788 MHz
14:52:52  INFO  [likely]  GPU0 sat idle 16s while python (pid 4521) stayed attached — likely a dataloader or checkpoint stall
14:53:22  INFO  [fact]    ollama (pid 7777) left GPU1, freeing 11.3 GiB
15:02:02  WARN  [likely]  GPU0 VRAM 95% and climbing ~271 MiB/min — likely full in ~5 min (largest holder: python pid 4521)
```

<sub>Four lines of <code>gpuviewer report</code> over the built-in demo (<code>gpuviewer demo</code>: simulated GPUs, the app's real narration engine).</sub>

## Why gpuviewer

- 🕰️ **It remembers.** Every GPU and process is recorded while gpuviewer runs, with no daemon and no `record` command you had to start *before* things went wrong. Replay any moment of the last 48 hours in 10-second detail; minute-level history and events are kept for 30 days.
- 🗣️ **It tells you why.** Throttle onset with its cause and the clock drop, VRAM heading for full with an ETA, a GPU sitting idle while your job held it, a suspected hang, a PCIe link below its generation, NVIDIA Xid errors. Each one is a sentence, with the raw numbers attached.
- 👻 **It keeps the processes that left.** Exited processes stay listed with how long they ran and their peak VRAM. Any row opens a lifetime record and rewinds to the moment it appeared.
- 🟰 **A blank is a blank, never a zero.** A reading the driver won't give is "—" with the reason it observed. Time nobody recorded is a gap, never a flat line. Facts and inferences are labeled differently, and every inference shows its evidence.
- 🖥️ **A desktop app, a terminal UI and a tray recorder, all reading one history.** Close every window and the tray keeps recording; open the terminal UI over SSH tomorrow and scroll back.
- 🌐 **NVIDIA, AMD, Intel and Apple in one tool**, on Windows, Linux and macOS, with native x86_64 and ARM64 builds: Windows on ARM laptops, ARM64 Linux and Apple Silicon included. [What has been verified where](#platform-support) is stated honestly.

## Install

Every channel installs all three programs: `gpuviewer` (terminal UI and CLI), `gpuviewer-gui` (desktop app) and `gpuviewer-tray` (background recorder).

```sh
brew install singhpratech/tap/gpuviewer                                                   # Apple Silicon macOS, x86_64 Linux
curl -fsSL https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.sh | sh   # Linux (x86_64, ARM64), Apple Silicon macOS
irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex        # Windows (x86_64, ARM64)
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray                                   # from source, Rust 1.95+
```

Or grab a `.deb`, `.rpm`, AppImage, `.zip` or `.tar.gz` from [Releases](https://github.com/singhpratech/gpuviewer/releases). Each carries SHA256 checksums and a build-provenance attestation. No root, no daemon, no kernel module.

The Homebrew tap's formula is moved to each release by the tap's bump workflow, run by hand on release day with a daily schedule as a backstop (publishing a release does not trigger it yet), so a fresh release can reach `brew upgrade` a little after the other channels.

**NVIDIA needs only its driver: `nvidia-smi` is not required**, and neither is CUDA. gpuviewer loads NVML, the library inside every NVIDIA driver (`libnvidia-ml.so.1` on Linux, `nvml.dll` on Windows), at run time. AMD and Intel need nothing extra.

**No GPU handy?** `gpuviewer demo` seeds 8 hours of simulated history, kept in its own file, and opens at the night's last throttle onset.

## A quick tour

| | |
|---|---|
| <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-timeline.png" width="440" alt="gpuviewer-gui timeline of six simulated hours: per-GPU strips, throttle bands, an event lane and a hatched unrecorded gap" /> | **The whole night at a glance.** 1 hour to 7 days per GPU. Bands are observed throttling; hatching is time nothing was recorded, never drawn as an idle GPU. Click anywhere to replay that moment. |
| <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-process.png" width="440" alt="gpuviewer-gui process record: seen for 6h 0m, peak VRAM 22.8 GiB, throttled 2h 41m, device energy while it ran, and a hatched 25-minute unrecorded gap" /> | **A lifetime record for every process.** Its whole run, its peaks, how long the GPU throttled while it ran, and the device's energy over that time (whole-GPU, and shared if another process was on it). |
| <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/replay.svg" width="440" alt="The gpuviewer terminal UI in replay, scrolled back to a throttle onset, with charts, process table and the narrated story feed" /> | **The same recorder in a terminal.** Replay, timeline, overview and process details, with the same keys as the desktop app. Works over SSH. |

### The morning after

```sh
gpuviewer report --since 22:00                             # a plain-text digest of the night
gpuviewer export --since 01:00 --until 03:00 night.gpvr    # just the incident, as one file
gpuviewer view night.gpvr                                  # replay it anywhere, no GPU needed
gpuviewer --json                                           # NDJSON frames and events for scripts
```

An exported `.gpvr` leaves command lines out unless you pass `--keep-cmdline`. Secret-looking arguments (tokens, API keys, URL passwords) are redacted the moment they are read; the [guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md) lists every pattern.

## How it compares

nvidia-smi, nvtop, nvitop, btop and Task Manager are good at showing you *right now*, and several are more mature than gpuviewer. gpuviewer is for the incident nobody was watching.

| | gpuviewer | nvidia-smi | nvtop | nvitop | btop | Task Manager |
|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Keeps GPU history after you close it | ✓ | ◐¹ | — | — | — | — |
| Explains why (throttle cause, VRAM trend, stalls) | ✓ | ◐² | — | — | — | — |
| Shows processes that already exited | ✓ | — | — | — | — | — |
| NVIDIA, AMD, Intel (and Apple) | ✓ | — | ✓ | — | ◐³ | ✓⁴ |
| Both a desktop app and a terminal UI | ✓ | — | — | — | — | — |
| Export an incident and replay it elsewhere | ✓ | ◐¹ | — | — | — | — |

<sub>✓ yes, ◐ partly, — no. ¹ nvidia-smi can log to CSV if you start it beforehand; there is no replay. ² It shows the current throttle reasons; nothing is narrated or kept. ³ Depends on version and platform; device level only. ⁴ Windows only. Our reading of each tool's documentation as of December 2026; [corrections welcome](https://github.com/singhpratech/gpuviewer/issues).</sub>

## Platform support

| Platform | GPUs | Status |
|---|---|---|
| Linux | NVIDIA | **Verified** on an RTX 4090 Laptop |
| Linux | Intel (i915, xe) | **Verified** on an i915 iGPU; xe and Arc tested against fixtures |
| Linux | AMD | **Fixture-tested**; not yet run on a real AMD card |
| Linux on ARM64 | NVIDIA, AMD, Intel | **Native build, tested in CI**: the full test suite and the desktop app run on ARM64 machines; awaiting the first report from real ARM hardware |
| Windows | NVIDIA, AMD, Intel | **Native build, tested in CI**: the full test suite, the desktop app and the tray run on Windows machines; awaiting the first report from a real Windows GPU |
| Windows on ARM64 | any GPU Windows reports | **Native build, tested in CI**: the full test suite and the desktop app run on ARM64 machines; awaiting the first report from a real ARM laptop |
| macOS | Apple Silicon (device level) | **Live, unverified**; readings are labeled unverified in the app until tested on a real Mac |

Missing drivers degrade instead of failing, so the quickest way to find out what you get is to run it. Have hardware we haven't verified? Run `gpuviewer doctor` and [send a hardware report](https://github.com/singhpratech/gpuviewer/issues/new?template=hardware-report.yml): it lists what this build sees on your machine, with your home directory shown as `~`.

## Learn more

- [Animated manual](https://github.com/singhpratech/gpuviewer/blob/main/docs/manual/README.md): short walkthroughs of every feature
- [User guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/guide.md): every view and key, the tray, config and retention
- [Honesty contract](https://github.com/singhpratech/gpuviewer/blob/main/docs/honesty.md): what gpuviewer will and won't claim
- [Performance](https://github.com/singhpratech/gpuviewer/blob/main/docs/performance.md): measured cost on real GPUs, each number with its command
- [Architecture](https://github.com/singhpratech/gpuviewer/blob/main/docs/architecture.md): backends, storage, testing and the roadmap

## Credits

Created by [Prateek Singh](https://theaivibe.org/about). Built on [iced](https://iced.rs), [ratatui](https://ratatui.rs), [SQLite](https://sqlite.org) and NVML, among others. The app's About box (`F1` in the desktop app) and `gpuviewer about` credit every project it uses, and every release carries their licenses in `THIRD-PARTY-NOTICES.txt`.

## License

MIT or Apache-2.0, at your option.
