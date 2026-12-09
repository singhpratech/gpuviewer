# gpuviewer-gui

**The GPU task manager that remembers — as a desktop app.**

`gpuviewer-gui` is the window for [gpuviewer](https://github.com/singhpratech/gpuviewer):
a live dashboard with a "why it's slow" banner, an all-GPUs overview, a timeline of the
whole recording, replay of any recorded moment, and a per-process record that outlives the
process.

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png" width="880" alt="gpuviewer-gui live dashboard on simulated GPUs: device cards, the why-it-is-slow banner marked FACT, reading tiles, the utilization and VRAM chart with throttle shading, and power, temperature and clock charts" />
</p>

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer-gui --mock    # simulated GPUs, no hardware needed
```

The window needs the other two programs:

- live data comes from a `gpuviewer --json` child (crate `gpuviewer-tui`);
- recording is the job of `gpuviewer-tray`, which the window starts if it is not already
  running, so closing the window never stops the recording (`--no-tray` makes the window
  record instead).

History is read only. A reading that the driver does not report shows "—" with the reason
on hover, never 0. Inferences are labeled LIKELY, observed facts FACT.

Status: so far the GUI has been run on Linux only. The Windows and macOS builds compile
and pass their tests in CI but have not been run on a real desktop yet.

Prebuilt packages (deb, rpm, AppImage, Windows zip, macOS tar.gz, Homebrew) ship all three
programs: see the [install guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md).

Licensed under MIT or Apache-2.0, at your option.
