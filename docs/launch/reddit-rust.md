# r/rust draft

**Title:**

> gpuviewer 0.3: a GPU task manager that remembers — ratatui TUI, iced desktop app, tray recorder

**Flair:** project

**Body:**

---

I've been building gpuviewer, a GPU monitor that records history and narrates events, so
you can scroll back to the moment a training run stalled and see why. 0.3.0 adds an iced
desktop app and a tray recorder next to the ratatui TUI.

Screenshot (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png

Try it with no GPU:

```sh
cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray
gpuviewer demo
```

Rust bits that might be interesting:

- **Workspace of six crates**: `gpuviewer-core` (a `GpuBackend` trait with NVML, AMD
  sysfs/fdinfo, Intel i915+xe fdinfo, Windows DXGI/PDH/D3DKMT and macOS Metal/IOKit
  backends), `gpuviewer-history` (RAM rings + rusqlite with WAL, 10s/1m rollups),
  `gpuviewer-ipc` (the shared tray⇄GUI contract: socket/pipe naming, private state
  directory, the handshake) and three front-ends.
- **No vendor SDK linked.** NVML goes through `nvml-wrapper` loaded at runtime, so the
  binary runs on machines without an NVIDIA driver. AMD's `gpu_metrics` is a versioned
  packed binary struct; each revision has its own decoder and its own test blobs.
- **Every metric is `Option<T>`.** "Not supported" is a normal outcome, rendered as "—",
  never 0.
- **Tested without GPUs.** A deterministic mock backend drives every history, event and UI
  test; the sysfs parsers run against committed fixture trees; the NDJSON output has a
  conformance suite that runs the built binary. Before this release I did a break-it pass:
  fixed-seed fuzz tests over every parser plus `cargo-fuzz` (libFuzzer) targets for each
  of them, Miri and AddressSanitizer jobs (green on the release PR:
  <DEEP-CHECKS RUN URL — fill in from the release PR before posting>), torture tests that render every TUI and GUI
  screen from 1×1 up, CLI tests for signal storms, `ulimit -f` disk-full, a terminal
  hanging up, and an automated test that `kill -9`s the recorder at random points and
  checks the database and the next start. Each defect found got a regression test.
- **iced GUI** reads the SQLite recording read-only and takes live data from the tray's
  local re-broadcast of its recorder's NDJSON (one collector, many viewers), falling back
  to its own `gpuviewer --json` child; its screenshots are rendered headlessly with
  `iced_test` from the same fixtures as its tests.
- MSRV 1.95 (forced by `libsqlite3-sys` using `cfg_select!`).

Status, honestly: verified on an RTX 4090 laptop and an Intel iGPU on Linux; AMD is
fixture-tested only. The test suite passes in CI on Linux, Windows and macOS, but the
Windows and macOS backends haven't run on real hardware yet. Hardware reports
(`gpuviewer doctor`) are very welcome.

Repo: https://github.com/singhpratech/gpuviewer — MIT or Apache-2.0. Feedback on the code
is welcome too.
