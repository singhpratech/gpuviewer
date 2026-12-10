# gpuviewer-gui

**The GPU task manager that remembers — as a desktop app.**

`gpuviewer-gui` is the window for [gpuviewer](https://github.com/singhpratech/gpuviewer):
a live dashboard built around one chart that says why the GPU is slow, an all-GPUs overview, a timeline of the
whole recording, replay of any recorded moment, and a per-process record that outlives the
process.

<p align="center">
  <img src="https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png" width="880" alt="gpuviewer-gui live dashboard on simulated GPUs: a collapsible device rail, one large utilization and VRAM chart headed 'Thermal throttling since 09:24:48' marked FACT with Rewind to onset, legend chips that show each reading and toggle its series, throttle shading and event dots, sparklines for power, temperature, clock and fan, and the Processes and events drawer" />
</p>

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer-gui --mock    # simulated GPUs, no hardware needed
```

The window needs the other two programs:

- live data comes from the tray's local stream when `gpuviewer-tray` runs (one collector
  for every window); otherwise, and with `--no-tray`, from the window's own
  `gpuviewer --json` child (crate `gpuviewer-tui`, `--no-persist` unless `--no-tray`);
- recording is the job of `gpuviewer-tray`, which the window starts if it is not already
  running, so closing the window never stops the recording (`--no-tray` makes the window
  record instead).

Without a graphical session (no X11 or Wayland display) the window exits 1 with a clear
message; use the terminal UI, `gpuviewer`, there.

History is read only. A reading that the driver does not report shows "—" with the reason
on hover, never 0. Inferences are labeled LIKELY, observed facts FACT.

Status: so far the GUI has been run on Linux only. The Windows and macOS builds compile
and pass their tests in CI but have not been run on a real desktop yet.

Prebuilt packages (deb, rpm, AppImage, Windows zip, macOS tar.gz, Homebrew) ship all three
programs: see the [install guide](https://github.com/singhpratech/gpuviewer/blob/main/docs/packaging/installing.md).

Licensed under MIT or Apache-2.0, at your option.
