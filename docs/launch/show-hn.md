# Show HN draft

**Title** (80 chars max):

> Show HN: gpuviewer – a GPU task manager that remembers what happened

**URL:** https://github.com/singhpratech/gpuviewer

**Text** (first comment, posted by the author):

---

Hi HN, I'm the author. gpuviewer is a GPU monitor for the case where nobody was watching:
your training run or render stalled overnight, and by morning nvidia-smi or nvtop can only
show you the GPU as it is *now*.

While it is open, gpuviewer records the GPUs and the processes on them to a local SQLite
file (10-second rollups for 48 hours, 1-minute rollups and events for 30 days), and turns
what it sees into events in plain English: "GPU0 began throttling (thermal) — clocks
2520→1815 MHz", "GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min",
"GPU0 sat idle 47s while python (pid 4521) stayed attached — likely a dataloader or
checkpoint stall". Then you scroll back to the moment and see the charts, the processes
and the story as they were.

Some choices that might interest people here:

- Facts and inferences are separate. Anything inferred says "likely" in the sentence and
  carries the raw numbers it was derived from. A reading the driver won't give is shown as
  "—", never 0, and time that wasn't recorded is a gap, never a flat line.
- Processes that exited stay visible, and each one has a lifetime record: peak VRAM, how
  long it was seen, and device energy while it ran (labeled as whole-GPU energy — no
  driver can measure one process's energy).
- No vendor SDK is linked: NVML is loaded at runtime (nvidia-smi and CUDA are not needed),
  AMD and Intel are read from sysfs and fdinfo, and on Windows every vendor is also read
  through the OS's own GPU counters. Rust, one unprivileged binary per program, no daemon,
  and it never opens a network connection (on Linux, CI traces every program to check).
- Native builds for Linux and Windows on x86_64 and ARM64, and for Apple Silicon Macs.
- There is a terminal UI, an iced desktop app, and a tray that keeps recording after you
  close the windows. `--json` gives an NDJSON stream of frames and events.

Honest status: I've run it on an RTX 4090 laptop and an Intel iGPU on Linux. AMD is tested
against synthetic sysfs fixtures only. Windows and the ARM64 builds pass the full test
suite in CI, including the desktop app opening a window, but haven't run on real GPU
hardware yet; the Apple Silicon backend is unverified until I test it on a Mac. If you
have one of those, `gpuviewer doctor` output in a hardware-report issue would help a lot.

Try it without a GPU: `gpuviewer demo` seeds 8 hours of simulated history and opens at a
throttle event.

Website (with a draggable strip of the demo's real narration):
https://singhpratech.github.io/gpuviewer/

Install: `curl -fsSL https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.sh | sh`
(Linux, macOS), `irm https://raw.githubusercontent.com/singhpratech/gpuviewer/main/install.ps1 | iex`
(Windows), `brew install singhpratech/tap/gpuviewer`, or `cargo install gpuviewer-tui
gpuviewer-gui gpuviewer-tray`; .deb, .rpm, AppImage and .zip on the releases page.

I'd especially like to hear where a narration is wrong or misleading — that's the thing I
care most about getting right.
