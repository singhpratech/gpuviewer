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
- A break-it pass before release: fixed-seed fuzz tests and `cargo-fuzz` targets for
  every parser, Miri and AddressSanitizer jobs (green on the release PR:
  <DEEP-CHECKS RUN URL — fill in from the release PR before posting>), render torture tests for both UIs, and CLI
  tests for signals, disk-full, terminal hangup and a randomized `kill -9` of the
  recorder. Every bug found has a regression test.

Try it without a GPU:

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer demo
```

Screenshot (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png

Hardware status: run on an RTX 4090 laptop and an Intel iGPU on Linux. AMD is
fixture-tested only, and Windows and macOS compile and pass CI but haven't run on real
machines. Reports from other hardware (`gpuviewer doctor`) are very welcome.

Repository: https://github.com/singhpratech/gpuviewer — MIT or Apache-2.0. Questions and
code review welcome.
