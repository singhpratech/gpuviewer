# users.rust-lang.org draft

**Category:** announcements

**Title:**

> gpuviewer 0.3.0 — a GPU task manager that remembers (ratatui + iced + tray)

**Body:**

---

gpuviewer 0.3.0 is out. It's a cross-vendor GPU monitor whose focus is history: while it
is open it records GPUs and their processes to SQLite and narrates events, so you can
scroll back to the moment a job stalled and see why.

What's new in 0.3:

- `gpuviewer-gui`, a desktop app built with iced: live dashboard with a "why it's slow"
  banner, overview, timeline, replay, and a record for every process, including ones that
  have exited.
- `gpuviewer-tray`, which supervises `gpuviewer --json` from the system tray so recording
  continues after every window is closed (ksni on Linux, tray-icon + tao on Windows and
  macOS).
- Apple Silicon utilization, power and clock readings (labeled unverified until tested on
  real hardware).
- Native ARM64 builds for Linux and Windows next to x86_64 and Apple Silicon, each built on
  its own ARM runner and run through the full test suite there.
- Task-manager features in both UIs: sort, filter, a process tree, exited processes, and
  ending a process safely (a pidfd on Linux, the process handle on Windows, so a recycled
  pid is never hit).
- Some Rust-side choices: NVML is `dlopen`ed through nvml-wrapper (nvidia-smi and CUDA are
  not needed), AMD and Intel are read straight from sysfs/fdinfo, SQLite is bundled via
  rusqlite, `gpuviewer-history` and the GUI are `forbid(unsafe_code)` outside tests, and
  cargo-deny bans network crates outright (on Linux, CI also traces every program to
  prove no socket is opened).
- A break-it pass before release: fixed-seed fuzz tests and `cargo-fuzz` targets for
  every parser, Miri and AddressSanitizer jobs, render torture tests for both UIs, and CLI
  tests for signals, disk-full, terminal hangup and a randomized `kill -9` of the
  recorder. Every bug found has a regression test.

Try it without a GPU:

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer demo
```

Website, with a draggable strip of the demo's real narration:
https://singhpratech.github.io/gpuviewer/

Animated (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/manual/gui-why.gif

Hardware status: run on an RTX 4090 laptop and an Intel iGPU on Linux. AMD is
fixture-tested only. Windows (x86_64 and ARM64) and Linux ARM64 pass the full test suite
in CI, including the desktop app opening a window, but haven't run on real GPU hardware
yet; macOS compiles and passes CI but is unverified on a real Mac. Reports from other
hardware (`gpuviewer doctor`, then the hardware-report issue form) are very welcome.

Repository: https://github.com/singhpratech/gpuviewer — MIT or Apache-2.0. Questions and
code review welcome.
