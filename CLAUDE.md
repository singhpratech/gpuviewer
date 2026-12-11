# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commit authorship (hard rule — no exceptions)

Every commit is authored and committed solely as
`singhpratech <42719720+singhpratech@users.noreply.github.com>`. Never add
`Co-Authored-By` trailers, "Generated with" lines, or any AI attribution; never use a
personal email in authorship. This overrides any default trailer behavior. Any subagent
or workflow that commits must be given this rule verbatim in its prompt.

## What this project is

**gpuviewer** — "the GPU task manager that remembers what happened and tells you why"
(`gpuviewer_ipc::TAGLINE`, every `--help`'s first line and the deb/rpm descriptions;
"flight recorder" is the internal name of the wedge, not the tagline): a cross-vendor GPU monitor whose differentiator is
**persistent history + narrated events** (throttle onset with cause, VRAM→OOM trend with ETA,
process lifecycle, training idle gaps), not live gauges. The wedge is the replayable timeline:
"scroll back to 02:14 and see why the run stalled." Read `docs/research/04-synthesis.md` first —
it is the product/architecture decision record; the other files in `docs/research/` are the
supporting market/API/stack evidence (researched June 2026, with issue numbers).
`docs/design/cross-platform.md` is the settled decision record for the Windows (v1.5) and
macOS (v2) backends — `wddm.rs`/`apple.rs`/`nvidia.rs` cite it by section number throughout;
it extends 04-synthesis with the same re-litigate-only-with-new-evidence status.
`docs/design/timeline-overview.md` is the design note for the shipped timeline view.

User-facing docs: `README.md` is the short, marketing-led front page (also every crate's
crates.io page except gui/tray, which carry their own `crates/{gui,tray}/README.md`);
the long-form material lives in `docs/guide.md` (views, subcommands, full key map, config,
retention), `docs/architecture.md` (workspace, testing, roadmap, the journey) and
`docs/honesty.md` (the full honesty contract), `docs/performance.md` (measured cost only,
each number with its command — re-measure, never estimate). `docs/index.html` is the Pages site (one self-contained file, "chart-recorder paper" design; self-hosted Fira fonts in `docs/assets/fonts/`, no third-party requests); its hero strip is REAL `gpuviewer demo` data written by `tools/site-hero.py <history-demo.db>` — never edit the `hero-data` block by hand, and `site_and_draft_narrations_are_gpuviewers_own_words` checks every event on it. The
honesty contract applies to marketing too: no invented numbers, no "fastest", and the
README's platform table states hardware-verification status per platform (verified:
RTX 4090 Laptop + an i915 Intel iGPU; AMD/xe/Arc fixture-only; Windows compile+CI;
Apple live-but-unverified) — update it when a hardware report lands
(`.github/ISSUE_TEMPLATE/hardware-report.yml` asks for `gpuviewer doctor` output).
`docs/launch/` holds launch-post drafts that have NOT been posted.

## Commands

```sh
cargo build                 # build core/history/tui (the default members — not tray/gui)
cargo test --workspace      # all tests (tray included) run against the mock backend — no GPU needed
cargo test -p gpuviewer-core --lib          # single-crate tests
cargo test -p gpuviewer-core --test intel_fixtures          # one integration-test target
cargo test -p gpuviewer-tui --test ndjson_contract <name>   # one test by name filter
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings   # what CI gates on
cargo run --release -- --mock               # TUI with simulated GPUs
cargo run --release -- --json --once --mock # one NDJSON frame + events to stdout (CI/scripting)
cargo run --release -- --json --mock --interval 100   # fast-forward sim, NDJSON stream
cargo run --release -- demo                 # seed 8h of simulated history, open scrolled back
cargo run --release -- demo --seed-only     # just build history-demo.db (no tty needed)
cargo run --release -- report --since 12h   # plain-text digest of recorded history
cargo run --release -- export --since 12h out.gpvr    # shareable incident slice
cargo run --release -- view out.gpvr        # replay a .gpvr read-only, no GPU required
cargo run --release -- doctor               # what this build sees here (backends, metrics, xid, db)
cargo run --release -- --once               # human plain-text snapshot (two ticks, records nothing)
cargo run --release -- config               # config.toml path + each key's effective value/source
cargo run --release -p gpuviewer-tray -- --mock   # tray icon supervising `gpuviewer --json`
cargo run --release -p gpuviewer-gui -- --mock    # desktop GUI (iced); starts the tray unless --no-tray
cargo build --release --workspace           # all three binaries (what every release asset carries)
```

Flags: `--json`, `--once`, `--mock`, `--interval <ms>` (default 1000, clamped to min 100 with
a stderr warning), `--db <path>`, `--no-persist` (disable recording; the TUI still replays an existing default/`--db` file
read-only when its data-source stamp matches — `EngineConfig::replay_existing`; `report` needs
it), `--no-backoff` (disable the adaptive idle cadence), `--pcie-throughput` (opt-in NVML
PCIe TX/RX: each read blocks ~20 ms per direction per GPU per tick, so it is off by default;
`gpuviewer_core::set_pcie_throughput`), `--on-event 'CMD'` (per event, with
`GPV_EVENT_*` env vars, capped 60 spawns/min; `sh -c` on Unix, `cmd /C` on Windows),
`--no-mouse`, `--color auto|always|never` (auto honors a non-empty `NO_COLOR`; an explicit
flag/config beats it), `-V`/`-h`. `--once` WITHOUT `--json` is the human snapshot
(`snapshot.rs`): two ticks ≤1s apart, `persist: false` — it never records (no session marks
from a `watch` loop, no fight for the recording lock).
`report` takes `--since`/`--until`/`--db`/`--mock`/`--json` (one `"type":"report"` object);
`export` takes `--since`/`--until`/`--db`/`--mock`/`--keep-cmdline` plus one output path (an
inverted window is refused); `doctor` takes `--db`/`--mock`/`--json` (one
`"type":"doctor"` object) and never opens the db for writing; it prints the home
directory as `~` (`doctor/home.rs`, text and JSON — output is pasted into public hardware
reports) and names NVIDIA boards NVML counts but cannot open (`doctor/xid.rs`); every absent metric it lists
carries its reason from `gpuviewer_core::absence` (shared with the TUI info panel
and the GUI's "—" tooltips): the OBSERVED cause the backend recorded on that sample
(`DynamicSample::note_absent` → `sample.absence`, e.g. `gt_asleep`, `needs_privilege`,
`kernel_too_old` only when the kernel really is older) via `why_absent_in`, else the
structural `why_absent` text — which must never name a cause it cannot know. The TUI
chart legends use the short form, `absence::short_why_absent` (observed cause first; a
structural reason only when it names ONE cause; else "unavailable (i: why)"; replay says
"not recorded", never today's cause AS the past's — `ui/recorded.rs` adds today's labeled
"now", or "n/a on this device" for an integrated GPU, and the timeline strips of recorded
rows without util/VRAM say so in words with a dim "·" baseline, never a blank that reads
as a hole); the GUI's replay hero/readings and the Timeline strip share
`view::dashboard::recorded_why`. TUI single-line text goes through `ui/clip.rs` (cut
between whole words with "…", never mid-number or between a number and its unit). Time specs:
`30s`/`45m`/`12h`/`7d` or `HH:MM` (today, else yesterday); default window 24h. **Subcommands
must be the first argument** (`gpuviewer --mock report` fails with "unknown flag: report").

`config.toml` (`config.rs`, hand-parsed flat `key = value` — no toml crate, so no MSRV/lock
risk): keys `interval_ms`, `chart_style`, `story_filter`, `mouse`, `color`, `no_backoff`,
`pcie_throughput`, `process_columns`, `chart_panels` (the last two written by the F2/`C` setup screen,
`setup.rs` + `ui/setup.rs`); precedence CLI flag > config > `NO_COLOR` env > default. The
file is SHARED with the GUI, whose keys are `gui_*` (the TUI skips them silently): the
location, lexical layer and comment-preserving editor (`Doc`, `update_file` — temp file +
rename) live ONCE in `gpuviewer_ipc::config`; the GUI's pre-0.3 `gui.conf` is migrated
into it on first load and renamed `gui.conf.migrated`. Path is env-var-only like the data
dir (empty var = unset): Linux `$XDG_CONFIG_HOME/gpuviewer/` else `~/.config/gpuviewer/`;
macOS `~/Library/Application Support/gpuviewer/`; Windows `%APPDATA%\gpuviewer\` else
`%USERPROFILE%\AppData\Roaming\gpuviewer\`. A config file can NEVER stop startup:
unknown key / bad value / unparseable file = stderr warning, defaults kept.

History-db default resolves per-OS through ONE resolver
(`gpuviewer_history::store::default_data_dir`, env-var-only by design — the `dirs`/`directories`
crates were rejected so tests and CI can redirect; an empty env var counts as unset):
Linux `$XDG_DATA_HOME/gpuviewer` else `~/.local/share/gpuviewer` (this chain is frozen
byte-identical to shipped v1 — users' `history.db` must not move); macOS
`~/Library/Application Support/gpuviewer` (XDG deliberately ignored); Windows
`%LOCALAPPDATA%\gpuviewer` else `%USERPROFILE%\AppData\Local\gpuviewer`.

Binary is `gpuviewer` (crate `gpuviewer-tui`); the tray is `gpuviewer-tray` (crate
`crates/tray`, publishable like the rest so `cargo install gpuviewer-tui gpuviewer-gui
gpuviewer-tray` works) and the GUI `gpuviewer-gui` (crate `crates/gui`) — all
three ship inside every release asset (see Packaging & release). With no real
backend available the mock is the automatic fallback, so the TUI always renders. The mock
simulates **three** devices (NVIDIA, AMD, and an Intel Arc A770 at `mock:0000:05:00.0` that
carries the per-engine split); the demo db therefore holds 3 devices. Recording is always-on by default;
`--mock` records to a separate `history-mock.db` and `demo` to `history-demo.db`, so
simulations never pollute real history.

Recording DBs are **stamped** real or mock on first write; recording the other flavor into one
is a fatal `DataSourceMismatch` before any row lands. One recorder per DB file (kernel lock on
`<db>.lock`) — the lock loser keeps running live-only with a stderr note. The winner writes a
holder note `<db>.lock.holder` (`$GPUVIEWER_RECORDER`, else "gpuviewer"; a separate file because
Windows `LockFileEx` locks the lock file's whole range): a loser whose holder is
`gpuviewer-tray` says "recording is handled by gpuviewer-tray" and its live footer reads
"recorded by gpuviewer-tray" (`Shared::recorded_by`). Persist + no real GPU
+ an explicit `--db` is a fatal startup error: a mock session must never record into a real DB.
A `.gpvr` **is** a standalone SQLite db with the identical schema (meta/devices whole; sample,
process, and event rows window-filtered; `export_from_ms`/`export_to_ms` stamped in meta), so
`view` just `open_readonly`s it — there is no separate import format. Retention (public
constants): 10s detail and per-process rows 48h; 1m rollups and events 30d; the Recorder
auto-prunes roughly hourly against the CURRENT frame's ts bounded by monotonic progress (never
a sticky max — one fast-clock frame must not prune all history). Re-written buckets MERGE
(upsert: n/throttle tallies add, min/max fold, n-weighted avgs) — a restart inside a bucket
must never replace the earlier session's samples; a wall clock stepped back >10s re-buckets at
the new time. Only SQLITE_CORRUPT/NOTADB or a failed quick_check quarantine a db: read-only,
disk-full and I/O errors leave it untouched. `--json` treats a closed stdout (`| head`) as a
clean shutdown with the recording tail persisted, and a `--once` run ends with the
`recording_stopped` stop-mark as its final NDJSON line. SIGTERM/SIGINT/SIGHUP (`signals.rs`,
live modes only) set a cooperative flag the loops poll — same clean exit as `q`, stop mark
included; signals within `ESCALATE_AFTER` (2s) of the first are the same request (a burst from
a supervisor + systemd's cgroup kill must not lose the tail), a later one exits at once. SIGXFSZ
is caught in every mode, so a write past `ulimit -f` degrades the recording instead of killing
the process. In raw mode Ctrl-C arrives as a key, and the event loop quits on it before dispatch.

Process command lines (`core::redact::parse_cmdline`, re-exported by `proc_meta`, every OS)
have argv0 reduced to its basename and secret-looking argument values redacted to `***`
**at capture** — a value that is ONE argv element with spaces is redacted whole (words keep
their element index through `redact_args`); process NAMES go through `redact_process_name`
too, which also basenames an absolute first word and turns a home path's user segment into
`***` (`redact::names`; NVML's 127-byte cut name is replaced by `/proc`'s argv[0]), and
`export` re-applies it to old recordings' names and home-scrubs event titles/evidence
(`store/scrub.rs`); the TUI's environment view (`core::proc_env`) uses the same rules
per value (`redact_value_word`). Every pattern must be listed in `docs/guide.md` (pinned by
`every_redaction_pattern_is_documented_in_the_guide`). `export` writes command lines NULL
unless `--keep-cmdline` — a `.gpvr` is made to be shared, so redaction is never relied on.

MSRV is **1.95**, pinned once at the workspace root (`[workspace.package] rust-version`) and
inherited by every crate — forced by libsqlite3-sys 0.39 (rusqlite 0.41, bundled — the
SQLite 3.54 fix for RUSTSEC-2026-0459) using `cfg_select!`, stable since 1.95. The CI test matrix builds on stable; a separate `msrv` job
runs `cargo +1.95.0 check --workspace --all-targets --locked` (still check locally before
dep bumps or new syntax). Every crate root carries `#![deny(clippy::undocumented_unsafe_blocks)]`
(history and gui `forbid(unsafe_code)` outside tests) — every `unsafe` needs `// SAFETY:`.

## Workspace layout

File-size rule (0.3.0 refactor): no PRODUCTION source file over ~1200 lines (test suites
such as `collector/tests.rs` may be longer — one file per suite). A big module is a
directory module — `foo.rs` keeps the types and the core loop, `foo/<concern>.rs` holds
the rest (`use super::*;`, items `pub(super)`, re-exported by `pub use <concern>::*`), and
its unit tests live in `foo/tests.rs` (`#[cfg(test)] mod tests;`). So: tui
`collector/{narrate,sink,backoff,lifecycle,tests,scale}.rs`, `app/{run,term,replay,procs,
tests}.rs`, `main.rs` + `cli.rs`/`ndjson.rs`/`report.rs`/`subcommands.rs`,
`ui/charts/{panes,fit}.rs`, `ui/procs/title.rs`; history `store/{open,migrate,rows,lock,
scrub,retention,tests}.rs`; core `redact/names.rs`, `amd/{gpu_metrics,board,fdinfo}.rs`, `intel/fdinfo.rs`, `apple/{parse,metal,cf,iokit,
ioreport,backend_impl}.rs`, `wddm/{pdh,adapters,backend_impl}.rs`; gui
`app/{keys,shortcuts,feed,update,loaders}.rs`, `view/dashboard/{render,readings,tracks}.rs`,
`chart/program.rs`. Module PATHS did not change (`apple::parse`, `collector::scale`, …).

- `crates/core` — model (`model.rs`), `GpuBackend` trait + registry (`backend.rs`; a
  vendor that simply is not here is `BackendError::NoDevices` and stays silent at launch
  — only real failures print, via `launch_warnings` — while `doctor` lists both; a
  board the backend enumerated but cannot open is NEVER silent: NVML count>0 with every
  handle failing is `Unavailable` naming the error, a partial failure is
  `GpuBackend::unserved` — launch warning (TUI footer, GUI toast) + doctor line),
  `text.rs` (`printable`/`printable_text`: every human text sink — report, doctor,
  `--once` — strips C0/C1 controls and bidi overrides from recorded strings, since a
  `.gpvr` is untrusted), event
  derivation (`events.rs` = the engine and per-device state; one file per detector in
  `events/` — throttle, process, hang, idle, spillover, vram, device), mock simulation (`mock.rs`), host CPU/RAM (`host.rs` —
  `HostSampler` takes a root dir; Linux `/proc/stat` CPU% (None on the first sample) and
  MemTotal−MemAvailable; other OSes None — note a `--mock` session still reads the REAL
  host), shared Linux `/proc` metadata
  (`proc_meta.rs` — `CpuTracker` cumulative-ticks→rate, `parse_cgroup`/`container_of`
  docker/k8s/podman/lxc labels (never a fabricated id), and `cmdline_of`; used by all three
  Linux backends), `readings.rs` (the vendor readings — clocks, PCIe traffic, BAR1, GTT,
  ECC, retired pages, remapped rows, media, RC6, MIG, NVLink — as label/value/note rows
  filtered by `absence::applies`; ONE source for the TUI info panel and the GUI details
  row; `scope_backend` maps a mock device to the vendor it plays), `session.rs` (session logic BOTH
  frontends share, no UI deps: the per-process "device energy while it ran" primitives —
  `PowerPoint`, `interval_energy`, `EnergyTally`, the ledger caps, the generic
  `Ledger<K>` both UIs' process ledgers are, `throttle_badge`, and `session::why::verdict`
  — ONE ranked "why" (throttle, hang suspected, CPU-bound, …) the TUI badge and the GUI
  banner both wrap; `session::premise` holds the series rules themselves — `PcieRun`
  (≥50% busy at a below-max link generation, unbroken), `VramTrend` (180 s window, reset
  by a sharp drop, ≥60 s span) and `low_power_cadence`/`backoff_cadence_ms` — run by the
  event engine AND by the GUI banner over its own series, never re-derived; the TUI `proc_ledger.rs` and GUI `ledger.rs` keep only their own
  bookkeeping on top. In core, not a new crate: both
  frontends already depend on core for the types it is written over, and it adds no dep), the NVIDIA Xid kernel-log reader (`kmsg.rs` — pure `parse_xid` on every OS,
  a non-blocking `/dev/kmsg` `XidWatcher` on Linux that starts at the buffer END; needs
  CAP_SYSLOG under `dmesg_restrict=1`, otherwise off and reported by `doctor`), and
  the vendor backends: `nvidia.rs` (NVML, Linux+Windows; `nvidia/extras.rs` = the raw-symbol
  calls nvml-wrapper lacks — thermal margin, JPEG/OFA util; `nvidia/hints.rs` the
  interface hints), `amd.rs`/`intel.rs` (Linux sysfs/fdinfo; `intel/freq.rs` the RPn/RP1/
  min/max/boost table for i915 and xe; boards libdrm/the Arc table do not name are named
  from the system `pci.ids` through `pci_ids.rs` (root-dir, vendor-scoped, the
  `[vvvv:dddd]` id always kept beside the name; `doctor --capture` copies the matching
  lines through `pci_ids::excerpt`, which classifies lines by `lookup`'s own rules)), `os_capture.rs` (`doctor --capture` on macOS/Windows: IOReport/PerformanceStatistics
  and raw PDH items in the fixture formats the tests parse), `wddm.rs` (Windows cross-vendor DXGI/PDH/D3DKMT), `apple.rs` (macOS: Tier A
  public Metal, Tier B IOKit `PerformanceStatistics`, Tier C IOReport via `dlopen2` — B/C
  live but labeled hardware-unverified). `wire.rs` is the NDJSON v1 decoder the GUI
  reads the stream with (a skipping router + typed frames; in core so the fuzz target
  and Miri reach it — the GUI binary cannot start under Miri). serde + serde_json are the
  only unconditional deps (`libc` is linux-only, for `kmsg.rs`); features `nvidia`/`wddm`/`apple`
  (all default-on) pull target-gated deps — `nvml-wrapper` 0.12 (linux/windows,
  `legacy-functions`), `windows` 0.62 minor-pinned (windows), the objc2 family + `dlopen2` +
  `core-foundation` (macos; objc2's `exception` feature is **banned** — it compiles a C shim,
  see the Cargo.toml decision comment).
- `crates/ipc` — the tray⇄GUI contract both sides compile from ONE source (it used to be
  mirrored, pinned by text-comparing tests): `TAGLINE` (every `--help`'s first line),
  `ALREADY_RUNNING_EXIT`, endpoint/lock/pid/launch-log naming, `state_dir`
  (`$XDG_RUNTIME_DIR/gpuviewer` else `<tmp>/gpuviewer-<uid>`; a squatted tmp path →
  `<data dir>/gpuviewer/run`, `resolve_state_dir`), `prepare_private_dir` (0700;
  refuses a foreign-owned or non-directory path, tightens our own), `open_private_file`
  (`Access::{Lock,Replace,Read}` — O_NOFOLLOW, 0600, owner check, truncate only after the
  check), `euid`/`peer_uid` (unix), the Windows SID owner check, the `Hello` handshake,
  and `signals` — the private note (`<state_dir>/signals/`, 10 min TTL) that the TUI/GUI
  write after delivering a signal, so the collector's `EventEngine::note_signal` can say
  "process exited — after you sent SIGTERM from gpuviewer" (start time must match);
  also `status` (the tray's NDJSON status fold — it skips the process arrays) and
  `gui_settings` (the GUI's `gui_*` settings keys, units and formatting; the GUI
  re-exports them), and the tray's `--autostart` answer (`autostart_answer` /
  `parse_autostart_answer`) — parsers live in libraries so fuzz targets and Miri use
  the real code, never a `#[path]` include.
- `crates/history` — `DeviceHistory` ring + `HistoryStore` (events log), plus the shipped
  SQLite tier: `SqliteStore` (`store.rs` — 10s/1m rollups, event log, WAL, retention, `.gpvr`
  export) and `Recorder` (folds frames into buckets; deliberately swallows store errors so a
  persistence failure never kills collection). The collector records through
  `BackgroundRecorder` (`writer.rs`, via `Recorder::into_background`): same fold on the
  tick, writes on a dedicated thread behind a bounded queue that NEVER blocks the producer —
  past `WriterLimits` it sheds the OLDEST pending per-process rows first (then oldest
  writes of any kind), reported as `WriteTransition::Behind`/`CaughtUp` edges the collector
  narrates as `recording_degraded` (Warning). `Engine::finish` flushes, `sync`s (bounded by
  `WRITER_DRAIN_GRACE`), then composes the stop mark (tail written / failed / writer still
  busy). The start mark is written synchronously before the writer exists. `is_recording()`
  — never `db_path().is_some()`, which a lock loser also has — means "this session records". Write opens run in **load-bearing order**:
  exclusive `<db>.lock` kernel lock (one recorder per file) → refuse newer-schema files
  byte-untouched (`SchemaTooNew`) → refuse an existing file this user cannot WRITE
  (`StoreError::Io`, "cannot record into …") → only then `quick_check`, quarantining
  corruption to `*.corrupt-<secs>`. A busy, merely-newer or read-only db must never reach
  quarantine; mkdir/quarantine-rename failures are `StoreError::Io` naming the path (never
  `NoDataDir`). `open_readonly` falls back to SQLite's `immutable=1` URI when a WAL file sits
  in a directory the reader cannot write (no `-shm` possible); `open_readonly_waiting` takes a
  caller busy timeout (the GUI uses 250 ms — its queries run on the UI thread). Window bounds
  bind through `sql_ms` (clamped at `i64::MAX`: `as i64` wrapped `u64::MAX` negative and
  every open-ended query returned nothing). Events dedupe via
  `UNIQUE(ts_ms, device_id, kind, title)` created **only** by `migrate_event_dedupe`, never in
  `SCHEMA_SQL`: a CREATE UNIQUE there would fail on pre-v2 duplicates, read as corruption, and
  quarantine a healthy file. Schema changes = bump `SCHEMA_VERSION` + add a migration; never
  add constraints to `SCHEMA_SQL` that can fail on existing data. Current `SCHEMA_VERSION` 5:
  v2 dedupe index, v3 `throttle_observed_n`, v4 `processes_10s.cmdline`, v5 per-bucket
  vendor maxima on both sample tiers (`ecc_uncorr_max`, `ecc_corr_max`, `retired_pages_max`,
  `remapped_rows_max`, `bar1_used_max`, `gtt_used_max` → `SampleRollup::extra`
  (`SampleExtras`), merged by max; `report` prints ECC first→max and BAR1/GTT peaks, the
  TUI info panel and the GUI details row show them in replay) — the v3–v5 columns exist
  ONLY via ADD COLUMN migrations (not in `SCHEMA_SQL`), so `cmdline` is last in
  `PROC_COLS` and read paths go through `proc_select_cols`/`sample_select_cols` (NULL for
  a pre-v4/v5 file opened read-only — old recordings and `.gpvr`s must still replay). Rows are decoded through
  `decode.rs` (checked `ValueRef` reads with documented bounds: a bad key/timestamp skips
  the row, a bad metric cell is `None`, never a wrapped or guessed number) — a `.gpvr` is
  untrusted input; `tests/hostile_gpvr.rs` is the seeded mutation suite and
  `tests/real_enospc.rs` (ignored; CI mounts a 4 MiB tmpfs) the real full-disk run.
  Recording files are owner-only: the db (+`-wal`/`-shm`), locks and holder notes 0600 in
  a data dir whose last component is created 0700.
- `crates/tray` — `gpuviewer-tray`. Supervises `gpuviewer --json` as a CHILD and folds
  its NDJSON (the v1 contract is its only interface: no path dep on core/history, so it
  cross-checks without a C toolchain). Quit = SIGTERM (unix) / closing the child's stdout
  (Windows) — the child's tested clean-shutdown paths, stop mark included. SIGHUP is
  swallowed (it must outlive its terminal); single instance via a lock. Its child runs with
  `GPUVIEWER_RECORDER=gpuviewer-tray` (it is THE recorder while the tray runs). A child that
  lost the history lock (`status::locked_out_by` — the `Locked` message only; `LockIo`
  permission/IO failures are their own reason and never retried) probes the held lock every
  1s (`LOCK_PROBE`) and is restarted the moment it frees — never while held; an unparseable
  refusal retries on a 2s→30s backoff. Staleness scales with the child's observed cadence:
  `max(3×max(cadence, 10s), 5s)`. `--db`/`--gpuviewer` are made absolute at startup (child,
  TUI, and autostart must name the same files). "Open gpuviewer" prefers `gpuviewer-gui`
  (next to the tray, then PATH) and falls back to the TUI in a terminal. Pause = respawn
  with `--no-persist`; autostart = XDG .desktop / LaunchAgent / HKCU Run. Linux frontend `ksni` (pure-Rust D-Bus SNI, no GTK); Windows/macOS
  `tray-icon` + `tao` (cfg-gated off Linux), all exact-pinned; no WebKit anywhere.
  `--autostart on|off|status` edits/prints the login entry and exits (the GUI's "Start at
  login" setting delegates here); it writes the same entry as the menu toggle
  (`app::autostart_command`). The tray passes the viewer it opens only the source flags
  (`--mock`/`--db`), which the GUI and TUI both accept. **One collector, many viewers**:
  `broadcast.rs` re-broadcasts the child's NDJSON v1 lines byte for byte (junk never) to
  local subscribers — a `hello` handshake line first (source/pid/mock/db/interval; `null`
  = gpuviewer's default), then the latest frame, then everything after; per-subscriber
  writer thread + bounded queue (64 lines, 5 s write timeout, ≤16 viewers): a full queue
  DROPS that viewer, publishing never blocks the reader (and so never the recorder child).
  `endpoint.rs`: Unix socket `live.sock`/`live-mock.sock` in `$XDG_RUNTIME_DIR/gpuviewer/`
  (Linux) else `<temp>/gpuviewer-<uid>/` — session state beside the instance lock, NOT the
  data dir (no history-resolver dependency); dir 0700 + ours (symlink/foreign refused), socket
  0600, peer uid checked, a stale socket removed only when it is ours and refuses a connect.
  Windows: `\\.\pipe\gpuviewer-live-<SID>[-mock]` with an explicit owner+DACL = the user
  SID (the default pipe DACL grants Everyone read), `FILE_FLAG_FIRST_PIPE_INSTANCE`,
  `PIPE_REJECT_REMOTE_CLIENTS`, overlapped writes. Threat model: `docs/architecture.md`.
- `crates/gui` — `gpuviewer-gui` (iced `=0.14.0`, not a default member). Same split as the
  tray: live data = NDJSON v1 (`gpuviewer_core::wire`; static facts come from the additive per-device
  `info` object) from `livesource.rs` — the tray's re-broadcast when its `hello` matches
  (same mock flavor, same db, tray interval ≤ ours; endpoint verified ours from this end
  too: private dir, our-uid socket + peer uid / pipe owner SID, Identification QoS), else a
  `gpuviewer --json --no-persist` CHILD; while on the child it probes every 5 s (30 s after
  a mismatch) and hands over (kills the no-persist child, no restart banner); a tray stream
  that ends reconnects at once, else falls back. Header pill: "live via tray" / "live, own
  collector" + reason (`Feed::Source`). Endpoint naming mirrors the tray's (mirrored pinned
  tests). Recording = the tray, started detached at boot (`--no-tray` or the setting → the
  child records instead, and the tray stream is never used).
  History screens open the db READ-ONLY via `gpuviewer_history` (`history.rs`) and load
  into `App` in `update` — views never query. Report/export shell out to `gpuviewer
  report --json` / `gpuviewer export`. Pure modules (`why.rs` banner logic — its thresholds
  and the card's ranked throttle badge come from `core::session`, `ledger.rs`,
  `chart.rs` geometry, `live.rs` folding) carry the unit tests; `snapshots.rs` renders every
  screen with iced_test over the seeded mock sims (CI pins `ICED_TEST_BACKEND=tiny-skia`);
  `ux_tests.rs` pins the round-4 contract (keyboard/focus model shared with the TUI —
  Ctrl+1–4 screens, bare digits = GPU; chart zoom/pan; the end-process confirm through
  `gpuviewer_core::proc_signal::send`; 320×240 usable; every "+N more"; auto DPI).
  `pace.rs` batches quiet live frames (≥3 s apart while every device is <5% util with an
  unchanged process set, or always off the dashboards; on the CPU renderer busy frames
  too, 2–5 s by window size — `App::cpu_hold_ms` — and on wgpu for a ≥4 Mpx window,
  2–4 s — `App::busy_hold_ms`; both captioned) and doubles as the heartbeat —
  every frame is still folded, only redraws are coalesced (idle CPU). On tiny-skia the
  partial redraw is slower than a whole one and lossy at its edges, so
  `App::window_style` nudges the background by a sub-pixel amount per live delivery
  (`renderer::full_redraw_background` = a whole redraw, same 8-bit color); and a
  tiny-skia window casts no shadows (`theme::SHADOWS`, off when
  `renderer::draws_with_tiny_skia` and in the test binary — tiny-skia blends shadows
  unclipped), while wgpu keeps them. The chart caches
  its static layer in a `canvas::Cache` keyed by `TimeChart::content_key`. Fonts: bundled Fira Sans SemiBold + Fira Mono (OFL, `crates/gui/fonts/`).
  The header's recording pill derives from the db itself (fresh 10s rows within ~90s) plus
  the lock holder note: it credits `gpuviewer-tray` only when the note says so (a TUI that
  won the lock first is named, and the tray's child waits on the held lock); with
  `--no-tray`, a child that lost the lock shows the holder as the recorder. Fresh rows never
  outvote the tray's own stop: its `recording_stopped` on our stream (`App::tray_stop`), or
  its instance lock probed FREE with a tray holder note, is "Not recording" at once (rows
  that look fresh for ~90 s after a stop once kept "Recording · 1m kept"). The rail note
  (`view::dashboard::recording_note`) promises "keeps recording in the tray" only on both
  halves of the evidence: the tray LAUNCH (NotFound/Failed = "Not recording…"; before it
  answers, "Starting gpuviewer-tray…") and the db's `RecStatus` (a non-tray holder is
  named; a tray recording ANOTHER db = "Nothing is recording this database"). On Live only
  a click IN the event lane on a dot rewinds (`TimeChart::marker_hit`); a plot click
  engages the chart. Every NDJSON frame carries `unmonitored` (GPUs present but not
  opened, with cause): the rail and overview name them. Window id
  (X11 WM_CLASS / Wayland app_id) is `gpuviewer-gui` (`main.rs APP_ID`) — iced would
  otherwise set an EMPTY one — and must equal `StartupWMClass` in
  `docs/packaging/gpuviewer.desktop` (pinned by a test). Release builds on Windows are
  `windows_subsystem = "windows"`; children spawn with `CREATE_NO_WINDOW`. The iced stack
  needs no build-time system packages (X11/Wayland/xkbcommon are dlopen'd). `renderer.rs`
  probes wgpu's adapters before the window opens: software-only (llvmpipe/WARP) →
  `ICED_BACKEND=tiny-skia` (about half the idle CPU; an explicit `ICED_BACKEND` wins).
  ONE window per user, flavor AND database (`gpuviewer_ipc::gui_instance`: `gui[-mock].lock`
  in the state dir for the default database, `lock_path_for_db` a stable per-path lock for
  any other `--db`; claimed BEFORE the display check; "already open" names the database it
  answered for): a second launch — a menu click, the
  tray's "Open gpuviewer", which always just spawns the GUI — writes `gui*.raise`, prints
  "already open" and exits 0; the window polls for it (`procs::RAISE_POLL`, 500 ms) and
  un-minimizes + `gain_focus` + `request_user_attention` (Wayland compositors may refuse
  the focus and only flag it). An unusable lock opens anyway, with a stderr note. The
  request carries `about` (`gui_instance::Raise`): the tray's "About gpuviewer" runs
  `gpuviewer-gui --about`, and with a window already open that launch must open the About
  box THERE (`Message::Raise(true)`), not just raise it.
  Live/replay layout (`view/dashboard.rs`): a device rail (collapsible, persisted as
  `device_rail`; auto-collapses below 900 px), ONE hero chart whose legend chips are the
  readings and the series toggles (each series on its own scale; a second distinct scale
  gets the right axis), a sparkline strip that promotes a metric to the sole series, and a
  "Processes & events" drawer (persisted as `drawer`). The hero gets ≥42% of the window
  height (capped so the drawer stays reachable); the static-fact chips sit behind a
  "Details · N more readings" toggle, closed by default. A plain wheel scrolls the PAGE;
  Ctrl+wheel (⌘ on macOS) or a wheel after clicking the chart zooms (a hint appears when a
  plain wheel lands on a chart). The hover/tooltip is a second canvas on its own layer
  (axis text never shows through) and a resize clears it. Charts with more samples than
  pixels draw a per-column mean over a min–max band; nearby event dots fold into counted
  pills. The recording pill reads "Recording · starting" for up to 90 s
  (`REC_STARTING_GRACE_MS`) after the tray's `recording_started` or a fresh holder note
  (`gpuviewer_history::lock_holder_since`), before its first bucket lands. Every string
  from the stream or a recording is cleaned at the load boundary. No display = a clear error, exit 1
  (env precheck + catching iced's `expect("Create event loop")` panic only). The tray
  exits **3** for "already running" (`instance::ALREADY_RUNNING_EXIT`, mirrored and
  pinned in `trayctl.rs`); any other tray exit is a visible failure quoting the tray's
  log line. `trayctl` probes the tray's instance lock + `.pid` note so Settings tells the
  truth when the tray records although "Keep recording in the tray" is Off (unix offers
  Quit = SIGTERM after a `/proc` comm check; Windows points at the tray menu). The window
  icon is rasterized from the mark's geometry (`icon.rs`); gui and tray `build.rs` embed
  the .exe icon like `crates/tui/build.rs`.
- `crates/tui` — `collector.rs` (Engine = tick loop shared by TUI thread and `--json` mode,
  adaptive backoff, collector self-honesty events incl. device-lost/returned and recording
  start/stop session marks), `app.rs` (**three** modes: live, scroll-back replay with
  event-anchored seek, and the `t` timeline overview — 7-rung zoom ladder 1h–7d, 10s tier at
  1h else 1m tier, `Enter` drills into replay; `gpuviewer view` pins the app to replay over a
  threadless `Collector::stationary`, where `Esc`/`r` stay inert; all rendering must read
  through the mode-gated `replay_window()`/`timeline_window()` accessors or a stale cache leaks
  into live), `ui.rs` (tabs/charts/gauges/process table/story feed + timeline strips and event
  lane; STALE/LOST staleness affordances; `f` story filter — Live indexes the FILTERED feed,
  Replay keeps a real window index and skips hidden rows), `main.rs` (CLI:
  `report`/`demo`/`export`/`view`/`doctor` subcommands, NDJSON emission; value flags go
  through `flag_value`/`flag_path`, which refuse a missing, empty or `--`-shaped value —
  `--db --json` once recorded into a file named `--json`), `doctor.rs`,
  `signals.rs` (also writes the mouse-off/alt-screen-leave sequence on the second-signal
  immediate exit; the TUI event loop `poll(2)`s stdin itself and leaves on POLLHUP —
  crossterm 0.29 spins at 100% CPU forever on a hung-up tty — and restores with
  `try_restore` + forgetting the Terminal, since `ratatui::restore`/Terminal Drop
  `eprintln!` to the dead tty, double-panic and abort before the stop mark lands), `config.rs`, `snapshot.rs` (human `--once`), `proc_ledger.rs` (the
  session's per-process memory — series, first/last seen, peak VRAM, `before_session`,
  device energy while attached, recently-exited list capped at 50 — fed by the collector
  beside `Shared::processes`), `proc_view.rs` (process pane state: identity-keyed
  selection, sort + `R` reverse (None still last), `T` ppid tree (`tree_order`, live only),
  filter, exited/all-GPUs toggles, popup, row building), `K` → confirm → `i` SIGINT
  (unix) / `y` SIGTERM / `K` SIGKILL — refused for `--mock` rows (nothing real to end) —
  through `gpuviewer_core::proc_signal::send(pid, expected_start_ms, Sig)` (shared with the
  GUI; refuses pid ≤1/self, a recycled pid (start time no longer matches the row) and any
  process whose REAL owner is not us — even as root/admin; Linux pins the target with a
  pidfd (`pidfd_open` → read `/proc` → null-signal proof → `pidfd_send_signal`), Windows
  with the process HANDLE (creation time + token SID, `TerminateProcess` — no SIGTERM
  there, the notice says so), macOS and pidfd-less kernels check then `kill(2)` and the
  notice states the remaining reuse window). The `e`
  event popup (`App::event_popup`, a COPY of the event) shows kind, fact-vs-likely and raw
  evidence; story and process rows are mouse-clickable through `hit_test`, which shares
  `replay_story_rows`/`live_story_skip`/`split_exited`/`proc_row_at` with the renderer so a
  click lands on the row drawn there. `ui/` modules:
  `mod.rs` (render entry, `dashboard_layout` size policy, `hit_test` for the mouse, the
  `strip_color` no-color pass over the finished frame), `tabs` (overflow: shorten → scroll
  with ‹N/N› markers; `tab_at` hit-tests the SAME plan), `charts` (panel sets, live zoom +
  rollup backfill, throttle strip, `GAP_BRIDGE_S`; `charts/fit.rs`: the title owns the top
  border — REPLAY/STALE tag whole, reasons cut at a word with '…' — and the `v:` hint
  steps down to the columns left, its rollup note moving to the bottom border), `gauges`, `procs` (table + detail popup),
  `story`, `timeline`, `footer`, `overview` ('o' cards + `why_badge`), `info` ('i' panel),
  `help` ('?' overlay; renders `gpuviewer_ipc::tui_keys::SECTIONS`, which must list exactly
  the bound keys — pinned by a test; the GUI's parity test derives the TUI keys from it).
  A TUI that loses the recording lock still replays the holder's db read-only
  (`EngineConfig::replay_db_path`) — that is how a TUI opened beside the tray replays.

## Process seams (0.3 — tray ⇄ GUI ⇄ collector; change together)

- **Exit codes.** `gpuviewer-tray`: 0 clean quit (also `--autostart`/`-h`/`-V`), **3 =
  already running** (`instance::ALREADY_RUNNING_EXIT` via `LockError::exit_code`; the
  holder's pid is in a `.pid` note beside its lock), 2 = usage/bad path, 1 = any other
  failure (incl. a lock IO error). The GUI's `procs::launch_tray` treats ONLY 3 as
  `AlreadyRunning` (`trayctl::TRAY_ALREADY_RUNNING_EXIT`, pinned against the tray source);
  every other early exit is `Failed` and toasted with the tray log's last line.
  `gpuviewer-gui`: 1 = cannot open a window (no/unreachable display), 2 = usage. TUI with no
  terminal: 1. Never reuse 3 for anything else in the tray.
- **Who polls.** While the tray runs and owns recording, its child is the ONLY collector:
  a GUI whose tray launch came back `Started` *or* `AlreadyRunning` keeps `tray_owns_recording`
  and `livesource` subscribes once the `hello` matches (flavor, db, interval). A tray that
  `Failed`/`NotFound` leaves the GUI on its own `--no-persist` child — nothing records, and
  the toast + recording pill say so; it keeps probing every 5 s. `--no-tray` or the setting
  Off → own child that persists, never the stream (and `trayctl` tells the truth if a tray
  still holds the lock). Known limits, documented not fixed: `db: null` is matched against
  the GUI's own default-path resolution (a tray started with another `XDG_DATA_HOME` would
  wrongly match); a tray child without `--interval` is assumed 1000 ms (a config-file
  interval can make the match wrong); a viewer dropped as slow misses the live events until
  it reconnects (they are in the db for timeline/replay).
- **IPC threat model** (`docs/architecture.md` "One collector, many viewers"): same-user
  only. Unix: private 0700 dir we own (symlink/foreign refused), 0600 socket, peer uid
  checked on BOTH ends, a stale socket removed only if ours and dead. Windows: per-SID pipe
  name, explicit owner+DACL (the default DACL lets every local user read), first-instance
  flag, remote clients rejected; the GUI checks the pipe owner SID at Identification QoS.
  The stream carries process names and (redacted) command lines — never widen access.
- **Stop marks and the writer thread.** The tray stops the endpoint AFTER its child exits,
  so `recording_stopped` is the last line every viewer sees; over-long (>256 MiB,
  `gpuviewer_ipc::NDJSON_MAX_LINE_BYTES`) and non-v1 lines are never forwarded. `Engine::finish` flushes then `sync`s the writer for up to
  `WRITER_DRAIN_GRACE` (30 s) ONCE; if that times out the mark says "writer still busy",
  finish does not wait again, and `BackgroundRecorder::drop` waits only
  `WRITER_DRAIN_AFTER_TIMEOUT` (1 s) — stacked graces once made a hung disk a 90 s exit. The
  tray's `STOP_GRACE` (5 s unix / 25 s Windows) is deliberately SHORTER: a child whose writer
  cannot drain in that time is killed, its stop mark is lost, and the next session's
  unclean-start narration covers the gap. Do not raise `STOP_GRACE` to match the writer —
  quitting the tray must stay prompt. The handoff is unaffected: the instance lock lives
  with the store on the writer thread and is released when it drains (or at process exit).

## Key map (0.3 — keep `ui/help.rs` SECTIONS, `docs/guide.md`, and this in sync)

Live: `q`/`Esc` quit · ←→/`a``d`/`[``]` GPU · `0`-`9` GPU by tab index (chips count from 0,
so NOT 1-9) · **focus model**: Tab/⇧Tab cycle `App::focus` (`Focus::cycled`) through the
process list (default), the story feed and — while open — the `i` info panel (title "▸",
cyan border); ↑↓ and Enter act on the focused pane
(procs: select / detail popup; story: select / replay at event), `j``k` are ALWAYS processes
and `w``s` ALWAYS story; a click/wheel on a pane focuses it, `e` focuses the story · `o`
overview (live-only; its own ↑↓/`w``s`/`j``k`, Enter opens, `o`/Esc close — Esc never quits
there) · `i` info panel (opens focused, ↑↓ or the wheel over it scroll every reading and
"—" reason, `App::scroll_info` clamped to `info_max_scroll`; Esc closes it before quitting,
in replay too) · `p` pause · `r` replay · `t`
timeline · `c` chart style · `v` chart panel set (the shown ones) · `F2`/`C` setup screen (columns + panels, modal, saves on close) · `+`/`-` live zoom 1m/5m/15m/1h · `f` story
filter · `?` help. Processes (live+replay, never timeline): `S` sort (every one of the 14
columns has a key — pinned by `every_table_column_has_a_sort_key`; skips columns the
width hides; the exited section stays newest-first and says so) · `/` filter input · `Space` detail popup (Enter = replay at first sighting,
`e` = its environment: live, own uid, redacted via `core::proc_env`) · `x` exited section ·
`u` all GPUs · `z` table full width (charts' column too; an enabled column the width drops
is counted in the title) · `m` mark (live; one `K` signals every mark) · `K` confirm (ending signals ONLY: `i`/`y`/`K`) · `!` the other
signals, a separate prompt (HUP/USR1/USR2/STOP/CONT); `gpuviewer about` prints the credits (also the end of
`?`);
Esc with an active filter clears it before quitting/leaving replay. Replay: ←→ scrub, adds
`A`/`D`/`g`/`G`, Tab focus, `[``]`/`0`-`9` GPU, `i`, `v`; timeline `+`/`-`, Tab/`[``]`/`0`-`9`
GPU (no panes to focus). **Overlay precedence** (top of
`App::handle_key`): help > process popup > filter input > mode handlers; `?` opens help from
anywhere except inside the filter input (literal '?'); the overview disables the process keys
(it owns j/k). Mouse: tab click, wheel over story/process list, click/wheel on timeline
strips; the help overlay and process popup are modal to it.

GUI (`crates/gui/src/app.rs` `on_key` + `SHORTCUTS`, the `?` list — pinned by
`the_shortcut_list_names_the_new_keys`): the same GPU keys (`0`-`9`, `[``]`, ←→ on Live;
←→ step 10 s in Replay), Tab focus processes ↔ events, ↑↓ in the focused pane, `j``k`
processes and `w``s` events in any focus, Enter opens, `K` end process, `+`/`-`/Ctrl+0
chart zoom (on Live while following now `+`/`-` stay anchored at now, like the TUI; the range presets are buttons, no key), `t`/`r`/`o`, Ctrl+1-4 screens, Ctrl+,
settings (Cmd on macOS), Esc, `?`; Shift+←→ pans the chart a quarter window (the
timeline half a rung); a process pane narrower than `view::procs::TABLE_MIN_W` scrolls the table
sideways (Shift+wheel; the plain wheel still scrolls the page); TUI-parity keys `/ S R x u Space a d f e i p q` (`i` GPU facts dialog, `e` the
event in full, `p` freezes the live chart — the caption says "held at"); the `?` list
names the TUI-only keys (`T`, `m`, `!`, `c`/`v`, `F2`/`C`, `z`, Ctrl-C) with a reason
— the parity test derives the TUI's keys from `gpuviewer_ipc::tui_keys` (the table the
TUI's `?` renders), so a new TUI key fails it until bound or named. Characters match on
iced's `modified_key` (`shortcuts::typed_key`: Shift+/ is `?`, Shift+s is `S`) unless the
command modifier is held; a header `?` button opens the list. Timeline: a keyboard cursor
(←→/`a``d` one step, PgUp/PgDn/`A``D` ten, Home/End/`g``G` the edges, Enter replays there);
Replay: PgUp/PgDn/`A``D` 5 min, Home/End/`g``G` oldest/newest, `r` back to live; process
record: Enter = "Rewind to", `e` = its environment (`core::proc_env`, same rules as the
TUI). Tests send modifiers as `Modifiers::COMMAND`.

## Roadmap sequencing (do not reorder casually)

v1 = Linux only (NVIDIA/AMD/Intel), TUI + `--json`, history + events. v1.5 = Windows (NVML+PDH
dual-source in `nvidia.rs` plus cross-vendor OS-surface `wddm.rs` for AMD/Intel and NVML-less
NVIDIA). v2 = macOS Apple Silicon (device-level only) + iced GUI. **The Windows and macOS
backends and the iced GUI (`crates/gui`, shipped in every 0.3 asset) are already in-tree and
CI-compiled** — `apple.rs` ships Tier A (public Metal) plus
live Tier B (IOKit PerformanceStatistics) and Tier C (IOReport via dlopen2) since the §4.6
gate addendum (2026-12-08); B/C readings are labeled "not yet verified on real hardware"
(caveat + `doctor`) until the owner confirms on an Apple Silicon Mac. The v-numbers gate
*release and hardware validation* (`docs/release-checklist.md`), not code presence. Punted
entirely from v1: control features (fan/OC — LACT owns it), daemon/client split, Prometheus
exporter, cluster views, macOS per-process GPU (OS-prohibited — see below).

## Architecture decisions (settled — re-litigate only with new evidence)

- **Workspace of three crates + two process frontends**: `gpuviewer-core` (collection),
  `gpuviewer-history` (rings + SQLite), frontend (`gpuviewer-tui`, ratatui 0.30), plus
  `gpuviewer-tray` and `gpuviewer-gui` — separate processes that get LIVE data from a
  `gpuviewer --json` child over NDJSON v1 (the GUI preferably from the TRAY's child via its
  local re-broadcast — one collector, many viewers), never a library link to the collector (keeps GUI
  deps out of the TUI and the collector in one place). **The tray is THE recorder** while it
  runs (its child persists; the GUI's child runs `--no-persist`, so closing the window never
  stops recording); the GUI reads history READ-ONLY through `gpuviewer-history` and never
  writes it. GUI = **iced** (Sniffnet's playbook); **Tauri was rejected** (WebKitGTK blank-window bug on proprietary
  NVIDIA — tauri#9394 — hits exactly our users), Slint rejected (no chart widget),
  Electron rejected.
- **`trait GpuBackend`** mirrors nvtop's vtable split: `static_info` (once) /
  `refresh_dynamic` (per tick) / `refresh_processes` (per tick); per-field `Option<T>`,
  never validity bitmasks. Explicit registry (`all_backends(force_mock)`), no inventory/ctor
  magic; **registration order nvidia → amd → intel → wddm → apple is load-bearing** — the tui
  collector dedupes devices first-backend-wins on `normalize_pci_id`, so NVML claims NVIDIA
  boards ahead of wddm. Synthetic ids (`mock:`/`wddm:`/`apple:`) never dedupe by design
  (double listing beats a wrong merge). Mock registers only as a fallback when zero real
  backends init, or exclusively under `force_mock`. The loop is
  `gpuviewer_core::discover_devices` (backend.rs), called by `Engine::with_backends` and
  driven directly by `crates/core/tests/registry_dedupe.rs` — production code, not a copy.
- **Never hard-link a vendor SDK.** NVIDIA via `nvml-wrapper` (must init with
  `Nvml::builder().lib_path("libnvidia-ml.so.1")` — the `.so` symlink only exists with CUDA
  toolkit installed). AMD Linux via direct sysfs/hwmon/`gpu_metrics`/fdinfo parsing — do NOT
  link librocm_smi64 (soname churn broke btop twice). Intel Linux via fdinfo + sysfs with
  **both i915 and xe dialects** (different fdinfo keys: `drm-engine-*` ns vs `drm-cycles-*`).
  Future dynamic loads via `dlopen2` with `Option<fn>` fields, signatures bindgen'd from
  official headers. **OS system libraries are not vendor SDKs** — linking the `windows` crate
  (Pdh/DXGI/D3DKMT) and Metal/CoreFoundation is allowed; the ban targets vendor SDKs.
- **History**: RAM ring buffers for the live window; downsampled 10s/1m aggregates
  batch-inserted into SQLite (`rusqlite`, bundled, WAL) + append-only event log. Never write
  raw 1Hz samples to SQLite. One timestamp per collection frame, not per metric.
- **Events are two-tier**: facts (throttle bit set, process exited) asserted plainly;
  inferences (dataloader stall) always labeled "likely" and expandable to raw evidence.
  A confidently-wrong narration kills the product's trust thesis. Concretely: **20 kinds**.
  `EventEngine` derives throttle start/end, process attach/exit, `power_limit_changed` (≥1 W
  move; a blind tick is never a change) and `ecc_error` (volatile uncorrected counter rose, or
  non-zero at first sight) as Facts, plus five hedged
  Likely inferences with hard-coded thresholds (consts in `events.rs`): VramPressure (≥85% of
  total climbing ≥16 MiB/min over a 180s window), IdleGap (util <10% for ≥10s after ≥30s of
  ≥50%, with a ≥256 MiB holder attached throughout — and, where per-process util is
  attributed, a holder whose OWN util reached ≥10% before the gap: a ~0% bystander never
  anchors it; narrated at recovery, or at that holder's exit), HangSuspected
  (device ≤2% + an idle ≥1 GiB holder unbroken for 600s), CpuSpillover (new ≥2 GiB holder, 90s
  window, mean util <15% + mean CPU ≥150% of a core) — all three never count a
  `ProcessKind::Graphics` holder (a compositor holding VRAM is not a stalled job), PcieLinkDegraded (≥50% util unbroken
  for 60s with the link GENERATION below NVML's max — width is shown, never judged: a laptop
  RTX 4090 measured x8 under load against a reported x16 max). The other eight kinds
  (`collector_stall`, `history_reset`, `device_lost`/`_returned`,
  `recording_started`/`_stopped`/`_degraded`, `host_suspended` [Likely: wall−monotonic ≥30s
  across one gap], `xid_error` [Fact, from `kmsg.rs`, repeats folded per minute]) are
  collector-emitted, never `EventEngine` output. Derivation order inside `observe()` is
  load-bearing: throttle → spillover → process → hang → idle_gap → vram, then the
  device-only power-limit/ecc/pcie checks. `throttle: None` means **unobservable**, never "not throttling" — an open throttle
  episode is dropped silently on None, with no fabricated `ThrottleEnd`.
- **Backoff policy** (tested constants — change together with `ui/footer.rs`): idle = <5% util, with a
  util-less fallback for Intel (encoder/decoder ≥5%, an asserted throttle bit, ≥4 MiB VRAM
  delta, or >25 MHz clock jitter); 60 consecutive all-idle ticks stretch cadence to 5×
  interval capped at 10s, and any activity snaps back instantly — except a LIGHT blip
  (<25% util, probe answered, no throttle) while the last 30 ticks hold <3 busy ones,
  which neither adds to nor resets the streak (`BLIP_*` consts); **a failed probe is not idle**
  — faults are watched at full rate. Stall threshold = `max(3×cadence, 5s)` where cadence is
  the sleep the collector actually takes (`Engine::set_cadence`) — judging a backed-off 5s
  sleep against the 1s interval narrated a false stall every low-power tick; 3 consecutive
  tick panics = Critical event + collection stops. Charts never bridge gaps >15s
  (`ui/charts.rs GAP_BRIDGE_S`, derived from the 10s backoff cap — unrecorded time must render as a
  hole, never as zero).

## Domain rules that look like bugs but aren't

- **Per-process energy is not measurable.** The popup shows only "device energy while it
  ran": DEVICE power integrated over the intervals the process was attached
  (`proc_ledger::interval_energy`), with "(shared with N other processes)", "(power
  unobserved for … of it)", "—" when unreadable, and in replay "~… (from 10s power
  averages)". Source is deliberately **power_mw first** (same as the chart and replay), the
  cumulative `energy_mj` counter only where power is unread (labeled) — on the dev RTX 4090
  Laptop the NVML counter ran at ~31 W while power read ~7 W at idle.
- Exited processes show "seen for" (first→last observation) and "gone by" (first frame
  missing), never an exit time or a lifetime; `before_session` flags processes already
  attached at the first observation. Replay process rows omit user/runtime (never recorded —
  a schema change would be needed).
- Intel `engines` / busiest-engine `util_pct` are None unless EVERY client's fdinfo is
  readable and no client came or went in the interval — a partial sum would understate.

- `NVML_ERROR_NOT_SUPPORTED` is a **normal per-metric outcome** — render "unavailable",
  never fail. Same for absent sysfs files, missing hwmon (Intel iGPU has none), MIG-enabled
  GPUs (device-level utilization queries legitimately return NOT_SUPPORTED).
- WSL2: per-process GPU info is N/A **at the driver level** — detect WSL2 and explain the
  absence in-UI; never crash on it. Two distinct nvtop cautionary tales, both real — #432
  ("shows incorrect GPU memory and may abort when per-process memory is N/A", cited here and
  in `docs/release-checklist.md`) and #459 ("core dump on wsl", cited in `docs/architecture.md`'s
  "The journey"). They are different issues; neither citation is a typo for the other.
- Polling has side effects: NVML PCIe-throughput calls block ~20ms each; AMD GRBM register
  polling breaks GFXOFF; NVIDIA temp polling keeps GPUs awake (bottom #1291). Adaptive
  cadence and opt-in perf-counter polling are requirements. But the docs claim only what
  was measured: idle backoff means FEWER READS (5× less often, every 5 s at the default
  interval) to cut polling wakeups — never that the GPU sleeps or power is saved
  (`docs/performance.md` "GPU sleep (not measured)"; pinned by packaging.rs
  `no_page_claims_the_idle_backoff_lets_the_gpu_sleep`).
- NVML "utilization" is duty-cycle (time ≥1 kernel resident), not capacity — label it
  honestly in the UI; never present it as saturation.
- fdinfo per-process for **other users'** processes needs root/CAP_SYS_PTRACE — show
  "your processes only" hint when unprivileged, don't pretend the list is complete.
- AMD `gpu_metrics` is a versioned packed binary struct (v1.0–v3.0) with per-version field
  offsets AND units (C vs centi-C, W vs mW); decoders are per-version, fixtures required.
- Kernel-version gates (degrade gracefully): AMD fdinfo 5.14+/5.19+; Intel i915 engine 5.19+,
  per-process memory 6.8+, xe engine cycles 6.11+, xe PMU 6.15+.
- **Windows**: under WDDM, NVML per-process `usedGpuMemory` is architecturally *always*
  Unavailable → `None`, never 0 (PDH fills the column). PDH reads **require**
  `PDH_FMT_NOCAP100`, restated locally because windows-rs 0.62.2 lacks the const — without it
  PDH silently caps at 100 and summed multi-engine numbers go quietly wrong. Never use DXGI
  `QueryVideoMemoryInfo` for device memory (it reports the *calling process's* own budget).
  wddm temp/fan RPM/mem clock come from D3DKMT ADAPTERPERFDATA (no admin; a 0 is
  "unreported" → `None` with cause `perfdata_zero`) since the 2026-12-09 §3.6 addendum;
  power (PERFDATA `Power` is a percent of an unstated max — never watts), fan %, SM clock
  and throttle stay `None` by design.
  LUIDs are session-scoped and never persisted: persistent identity is the D3DKMT PCI BDF, and
  the non-PCI fallback id deliberately refuses dedupe.
- **macOS**: guard every Metal selector with `respondsToSelector:` (objc2's `exception` feature
  is banned — compiled-C shim). `refresh_processes` returns empty **by OS prohibition**, with a
  hint that blames the OS, not the app. `mem_total` is Metal's `recommendedMaxWorkingSetSize` —
  a unified-memory working-set budget, **not** VRAM; `mem_used` is IOAccelerator `In use
  system memory` (GPU in-use unified memory, also not VRAM). Tier C power/clock are interval
  readings: the first tick is `None` by construction. temp/fan/throttle stay `None` (no
  public sudo-free source; SMC keys are out). All B/C decisions live in the any-OS-tested
  `apple::parse`; the FFI modules only extract. `apple_backend_real_readings_are_honest`
  (macOS-only) runs the real backend on the CI leg and prints what it read.

## Testing strategy (CI has no GPUs)

- `MockBackend` implements `GpuBackend` with scripted streams — all history/event/UI tests
  run against it.
- sysfs/fdinfo collectors take a **root-dir parameter**; tests run against committed fixture
  trees (`crates/core/tests/fixtures/`). Current trees are **synthetic** (hand-written,
  with decoy values a wrong code path would read — see the fixtures README); replace/augment
  with captures from real hardware per kernel/driver release. AMD `gpu_metrics` tests build
  decoy-laden binary blobs per struct revision — a new kernel header revision needs a new
  builder *and* layout entry together.
- The NDJSON contract has a conformance suite (`crates/tui/tests/ndjson_contract.rs`) that runs
  the built binary and **hand-asserts** the wire format documented in `docs/spec/ndjson-v1.md`
  (hardcoded 20-kind event list; `recording_stopped` must be the final line of a `--once` run).
  `ndjson-v1.schema.json` is validated against EVERY emitted line by the suite (and by
  launch_artifacts for `report --json`) through a minimal in-repo validator
  (`crates/tui/tests/common/schema.rs` — type/const/enum/required/properties/items/oneOf/
  $ref/minimum/maximum; it PANICS on any other keyword, so the schema cannot quietly use an
  unchecked one). Stream changes still update spec, schema and suite together.
- CLI behavior is pinned by `crates/tui/tests/launch_artifacts.rs` — tests running the real
  built binary hermetically (`XDG_DATA_HOME`/`HOME`/`LOCALAPPDATA`/`USERPROFILE` all redirected
  to a scratch dir): `demo --seed-only` without a tty, export window math + overwrite refusal,
  `view` junk-file rejection, EPIPE clean exit, the mock/real DB contamination guard in both
  directions, the single-recorder instance lock (incl. a bounded post-kill retry for Windows
  `LockFileEx` release delay), `--help` coverage, `export --until`/`--keep-cmdline`,
  `report --json`, `doctor` (writes no db), and (unix) SIGTERM ending a `--json` session with
  the stop mark as its last line; plus `--help` coverage of the 0.3 flags, human
  `--once --mock`, `config` with a hermetic config dir, and a malformed config never
  crashing; and the tray handoff (a session beside a `GPUVIEWER_RECORDER=gpuviewer-tray`
  holder says the tray records); the break-it regressions — a corrupt explicit `--db`
  narrates `history_reset`, a 100-signal storm still ends with exactly one stop mark (unix),
  and `ulimit -f` degrades the recording without killing the collector (Linux); hostile
  value flags, an inverted `report` window, a TUI with no terminal (clear error, exit 1),
  and (linux) a TUI whose pty hangs up exiting 0 with its stop mark; and (unix) a recorder
  SIGKILLed at seeded random points 6× (`GPV_KILL_SEED` replays a run): `quick_check` ok,
  no row outside the sessions' time span, every unclean start narrated. Keep new CLI surfaces
  covered there. `src/torture.rs` (cfg(test)) renders every surface at 1×1…220×70 with
  0/1/3/16 devices and mashes 100k seeded keys and mouse events against mode invariants.
- The tray (`crates/tray`; per-OS counts in ci.yml's floor table; the child's stdout/stderr
  lines are capped at `gpuviewer_ipc::NDJSON_MAX_LINE_BYTES` = 256 MiB — a 16 GPU × 5,000
  process frame is ~44 MB ASCII, ~82 MB CJK, ≤ ~199 MB with every string at its core
  byte cap (`CMDLINE_MAX_BYTES`/`LABEL_MAX_BYTES`); longer ones are discarded with a note and
  never forwarded to viewers): tooltip honesty,
  terminal order, autostart files + the AppImage `--tray` entry, single-instance lock,
  NDJSON folding, icon pixels, broadcast fan-out (0/1/3 viewers, slow viewer dropped,
  reconnect), (unix) the socket endpoint (0700/0600, stale-socket cleanup, live endpoint
  never stolen, end-to-end over a real socket), and (unix) the supervisor against a fake gpuviewer script
  (those tests are serialized: write-a-script-then-exec beside parallel forks is an ETXTBSY
  flake — any new test that execs a file it just wrote needs the same care).
- The GUI (`crates/gui`; per-OS counts in ci.yml's floor table — `--list` counts
  the ignored screenshot dump and the ignored golden child; `tests/no_display.rs` runs the real binary with no/an
  unreachable display): NDJSON folding, live source (hello match rules, foreign/loose
  endpoints refused, flavor-mismatch fallback, own-child→tray handover and back), ledger,
  chart geometry, banner logic,
  settings/CLI, recording-pill holder wording, the window id vs the launcher entry, an
  iced_test snapshot of every screen, and `torture.rs` (every screen at 1×1/320×240/
  1440×980/3840×2160 with 0/1/16 hostile devices over seeded/missing/corrupt/foreign dbs;
  the dead/unstartable-child banners), the header unclipped at 320×240/640×480/4K
  (`fully_visible` checks text bounds, not mere presence), no text's ink past its own box
  at any width 320–1440 px plus 1920/2880 (`layout_tests::overflowing_texts` re-lays each
  text at its box width — iced shrinks a box to fit its button, so bounds alone lied; the
  narrow-layout switches `RECORD_HEAD_WIDE_W`, `REPLAY_BAR_ONE_LINE_W`,
  `SETTINGS_LINE_WIDE_W`, `TABLE_MIN_W` are label-width estimates the sweep pins on both
  sides), the hero chart's reference labels laid out together (`chart/refs.rs
  layout_ref_labels`: never overlapping each other or a line, hidden when no room — the
  dashed line still draws), the hover crosshair repainting exactly under partial redraws
  on tiny-skia, keyboard shortcuts + the `?`
  list (`app::SHORTCUTS`), and the honesty affordances ("—", "+N more", STALE,
  "LOST · frozen"). Every test simulator is built through
  `snapshots::simulator`, which serializes renderer construction: locally (no
  `ICED_TEST_BACKEND`) iced_test uses wgpu, and two threads creating Vulkan instances at
  once SIGSEGV'd the test binary inside the Vulkan loader — never call
  `Simulator::with_size` directly in a test. A dead live child is restarted on a 1 s→60 s doubling
  backoff (`ChildRestart`; a healthy minute resets it; `ChildSpec.generation` keys the
  subscription) and named above the frozen panes. Its
  screenshots `docs/assets/gui-*.png` come from the same fixture:
  `ICED_TEST_BACKEND=tiny-skia cargo test -p gpuviewer-gui -- --ignored gui_screenshot_dump`.
- NVML loader plumbing tested against a stub `.so` exporting a subset of NVML symbols:
  `crates/core/tests/nvml_stub_loader.rs` (Linux-only **and** gated on the default `nvidia`
  feature — a `--no-default-features` run silently drops it to zero tests) compiles
  `tests/nvml_stub/stub.rs` with bare `rustc` at test time and asserts `lib_path` init plus
  both degradation modes (`NOT_SUPPORTED` return and missing symbol → `None`, never failure),
  and (via `NvidiaBackend::init_from_lib_path`) runs the real `refresh_dynamic` against it.
  A second build (`--cfg geforce`) flips the cycle-3 readings (JPEG/OFA, thermal margin,
  PCIe replays, FBC, memory_info_v2 reserved) and is the variant that exports a process
  list + utilization sample (four distinct values, so a slot mix-up in the per-process
  SM/memory-bandwidth/enc/dec read fails).
- Apple IOReport parsing runs cross-OS against `crates/core/tests/fixtures/ioreport/` in the
  `channel|...` line format shared with `examples/macos_probe.rs` (the manual `macos-probe` CI
  job; probe output commits verbatim as fixtures); Tier B parsing against the
  `perfstats-*.txt` `stat|` fixtures there (m1/m2/m3 synthetic, paravirt-macos15 real — the
  fixtures README says which).
- Packaging is pinned by `crates/tui/tests/packaging.rs`: deb/rpm asset lists,
  launchers, release.yml, docs and drafts on every OS; on unix it also runs
  `package-archive.sh`, `verify-release-assets.sh` and `AppRun` against stub binaries
  (serialized — a parallel fork + exec races to ETXTBSY), and on Linux proves AppRun holds
  the AppImage mount while a detached child still runs from it.
- Parser fuzzing is hand-rolled and fixed-seed (no proptest dep): `gpuviewer_core::fuzz::Rng`
  (`#[cfg(test)]` in `lib.rs`) drives a `mod fuzz` in proc_meta/host/kmsg/amd/intel/apple/
  events; ipc `status.rs`/`gui_settings.rs`, core `wire.rs` and tui `config.rs` carry their own
  inline xorshift. Invariants: never panic; utilizations `None` or finite 0..=100; garbage
  reads as `None`, never a wrapped/saturated number. Add a case when adding a parser.
  Coverage-guided on top: `fuzz/` is a cargo-fuzz crate OUTSIDE the workspace (root
  `exclude`; own lockfile) with 22 targets (`gpvr_rows` = hostile rows in a valid store; crash
  inputs are committed under `fuzz/regressions/<target>/`, which `run-all.sh` replays); core exposes private parsers to it only under
  `cfg(fuzzing)` (`amd::fuzzing`/`intel::fuzzing`, declared in core's `check-cfg`); every
  other target links a library (no `#[path]` includes): core `wire`, ipc `status`/
  `gui_settings`/`signals`, and the `gpuviewer_tui` LIBRARY target (`crates/tui/src/lib.rs`:
  `config`, `prefs`, `setup`, `timespec`, `doctor_parse` — the binary uses them from it).
  `fuzz/seed-corpora.sh [gpuviewer]` then `fuzz/run-all.sh [secs]` (nightly + cargo-fuzz);
  a crash fails the run with its input in `fuzz/artifacts/<t>/`.
- Goldens: `crates/tui/src/goldens.rs` (cell text + FNV style digest, `tests/goldens/*.txt`
  — every surface at BOTH 80×24 and 220×70 (live, zoom 1m/1h, the `v` panel sets,
  overview, info panel, story selection, event popup, replay, timeline, help, process
  popup; `goldens_child` fails if a size is missing) plus the original 144-wide set; every renderer clock
  read goes through `App::now()` and a render 1.1 s later must be identical) and
  `crates/gui/src/goldens.rs` (tiny-skia hashes keyed `<screen>-<os>-<arch>` for dashboard
  (dark/light), overview, process record, replay, timeline, settings, report; once a
  platform has ANY hash, a screen without one fails — all or nothing per platform; only
  linux-x86_64 is recorded so far; every other platform compares each screen against the
  platform-independent `tests/goldens/<screen>.fingerprint` — a 48×30 luminance grid
  recorded on Linux — within a tolerance, so every CI leg checks every screen). Both re-exec the test binary as a child with `TZ=UTC` (chrono
  Local) — the GUI also with `FONTCONFIG_FILE` → an empty font dir on Linux so system fonts
  cannot leak in. `UPDATE_GOLDENS=1` re-records; review the diff like code.
- Per push (ci.yml): `fuzz-smoke` (every target 4 s, the deep
  gpvr/gpvr_rows/proc_meta 32 s and required to add coverage — ~2.9 min), `miri` (the parser subset below plus
  ipc status/gui_settings, core wire, the tui lib's config/timespec/doctor_parse), `tsan` (history writer + tray broadcast), `deny`.
- Deep checks (`.github/workflows/deep-checks.yml`, daily + manual): fuzz (~20 s/target),
  Miri over core's pure parser tests + the ipc hello (sysconf-backed tests are
  `cfg_attr(miri, ignore)`, `page_size`/`clk_tck` return None under Miri), ASan over
  core+history with SQLite built `-fsanitize=address`, and a 75-min mock soak
  (`tools/soak.sh 75 --mock`, fails on a dead process or RSS growth > `GPV_SOAK_MAX_GROWTH_PCT`
  measured from minute `GPV_SOAK_GROWTH_FROM`=62 — the live rings fill until then by design).
  What each covers is tabled in `docs/architecture.md`; real-hardware numbers in
  `docs/performance.md` (bench: `cargo test --release -p gpuviewer-tui --bin gpuviewer --
  --ignored bench_ --nocapture`; soak: `tools/soak.sh 75` was the published run;
  `tools/soak.sh N --retention-divisor D` sets the TEST-ONLY `GPV_TEST_RETENTION_DIVISOR`
  (history `store/retention.rs`: every retention window and the prune cadence ÷D, announced
  on stderr) so a soak of an hour crosses a prune that really deletes rows).
- Scale: `collector::scale` (16 GPUs × 5,000 processes, synthetic 1 s clock) is ignored in
  debug builds only and runs in CI's Linux leg as `cargo test --release -p gpuviewer-tui
  --bin gpuviewer scale_ -- --nocapture` (`GPV_SCALE_TICKS`/`GPV_SCALE_DB`/
  `GPV_SCALE_NO_PERSIST`); its 1 s per-tick bound is wall-clock, so an oversubscribed
  machine can fail it — judge locally only on an idle box. Disk growth per day is measured
  by `crates/history/tests/db_growth.rs` (`#[ignore]`, `--release -- --ignored`) and quoted in
  `docs/guide.md` (~180 B per process row; decision: no compact process encoding at
  typical counts — interning name/container/cmdline is the documented next step).
- Source guards (`crates/tui/tests/code_quality.rs`): every file with `unsafe` must have a
  row in `docs/architecture.md`'s "Unsafe" inventory (and no row may name a file without
  any); no source file past 1,200 lines without an entry + reason in `LONG_FILES` (a file
  over its entry, or back under 1,200 while listed, fails — split rather than raise); no
  networking API (`std::net`, HTTP client crates) anywhere. `tools/trace-no-inet.sh`
  (launch-smoke, Linux) `strace -f`s the collector, doctor, the interactive TUI (pty via
  `script`, keys through timeline/replay), the GUI + child and the tray + child and fails on
  any AF_INET/INET6/PACKET syscall, with a `/dev/tcp` control run.
- Real-hardware smoke tests are a manual pre-release checklist (`docs/release-checklist.md`),
  not CI.

## CI

`.github/workflows/ci.yml` runs one test job over a 3-OS matrix — ubuntu-latest,
windows-latest, macos-15 (pinned: `macos-latest` re-points to macos-26 from 2026-06-15).
`cargo fmt --check` runs on ubuntu only; `cargo clippy --workspace --all-targets -- -D warnings` runs on
**every** leg — ubuntu alone would never compile the cfg(windows)/cfg(macos) paths; `cargo test --workspace`
on every leg (mock backend, no GPU). `--workspace` is load-bearing: the tray is a member but
not a `default-members` entry (so bare `cargo run -- …` still means `gpuviewer` and release
builds don't compile it) — a bare `cargo test` silently skips the tray's and GUI's tests (the
GUI likewise is a member, not a default member). The workflow sets
`ICED_TEST_BACKEND=tiny-skia` and installs no apt packages. Lying-green guard: EVERY test
target has a per-OS floor on EVERY leg — the `floor <linux> <windows> <macos> …` table in
ci.yml's "Test-count floors" step is the single source of the numbers (do not copy them
here; Windows/macOS columns are COPIED from the `<target> enumerates N tests` lines of a
named CI run — never derived; the one arithmetic allowed is moving a count with tests that
moved between targets, and `ci_floors_name_the_ci_run_they_were_copied_from` pins the
comment), plus the Linux fixture suites
(`check_floor amd_fixtures …`); the Linux leg mounts a 4 MiB tmpfs and runs
the ignored `real_enospc` test (a REAL full disk: Degraded → Recovered, file intact); the macOS leg also runs `apple_backend_real` as its own
`--nocapture` step (exactly one test must match) so the log carries the real Apple readings — **raise** the floors when adding tests; never lower them
without a recorded reason. Three more jobs: `msrv` (`cargo +1.95.0 check --workspace
--all-targets --locked`), `package` (`cargo package --workspace --locked`, verification ON —
every crate, ipc included, must package AND build from its package as committed; publish
order core → history → ipc → tui/gui/tray; on all three OSes, so `cargo install` from
crates.io is built on Windows and macOS too; what each tarball may hold is a per-crate
`cargo package --list` allowlist in packaging.rs, and tui excludes the repo-wide
`tests/packaging.rs` + its `tests/packaging/` submodules (`doc_claims.rs`) and `code_quality.rs`), and `launch-smoke` (3 OSes: GUI and tray exit 0
via `--smoke-exit-after <secs>`, a test-only flag never forwarded to children; the GUI's
last line must read "smoke OK: window opened: yes" (else exit 1), the tray must log "tray
icon created" (a failed icon exits 1 under the flag), the recording must carry its stop
mark, and the DEFAULT path (no `--no-tray`) must end "live via tray" with the tray still
running after the window closed, then quitting cleanly on its own via the GUI's test-only
`--smoke-tray-exit-after` with one more stop mark — Windows included; RELEASE builds, since
the Windows GUI/tray are GUI-subsystem only there; on Linux `tools/smoke-launch.sh` also
proves the window is mapped under Xvfb and the tray's SNI name is on a private D-Bus
session, and dumps the REAL window (xwd) with the About box and the shortcut list open on
tiny-skia — iced_tiny_skia 0.14.1 blends drop shadows unclipped, so the GUI turns them off
there (`theme::SHADOWS`), else partial redraws bury a dialog in black; elsewhere `tools/smoke-launch-native.sh`; release.yml runs both over the
unpacked assets, plus the AppImage's GUI and `--tray` routes).
`deep-checks.yml` runs daily, by hand AND on pull requests touching code (schedule/dispatch
alone never run before a file reaches `main`). `release.yml` also takes `workflow_dispatch` with a `version` input: a DRY
RUN that builds, packages and verifies every asset but creates no release, uploads and
attests nothing. The manual-only `macos-probe` job lives in
its **own** workflow, `.github/workflows/macos-probe.yml` (workflow_dispatch) — it was moved
out of ci.yml because a conditional job reports as a SKIPPED check on every push. It dumps
`ioreg` and runs `crates/core/examples/macos_probe.rs` for ground-truth fixture capture.

Local cross-target checks (fast feedback, core crate only — `-history`/`-tui` cannot cross-check
here because libsqlite3-sys's bundled C build needs a target C toolchain):
`cargo check -p gpuviewer-core --target aarch64-apple-darwin` and
`--target x86_64-pc-windows-gnu`. Note CI/release use `-msvc`, so the matrix is authoritative.

## Packaging & release

Release = push tag `v<ver>` (must equal the workspace version — the draft job fails fast on
mismatch) → `.github/workflows/release.yml` builds a **draft** release (tar.gz/deb/rpm/AppImage/
zip + per-target `SHA256SUMS` + build-provenance attestations); `verify-assets` downloads the
draft and runs `tools/verify-release-assets.sh`: the 16 asset names (a stable contract — Linux and Windows each for x86_64 AND ARM64,
built natively on `ubuntu-22.04-arm`/`windows-11-arm`, macOS for Apple Silicon;
install scripts, the Homebrew tap's formula and the `packaging/` AUR/winget drafts
resolve them) AND their contents. **Every asset carries all three binaries**
(`gpuviewer`, `gpuviewer-tray`, `gpuviewer-gui`), built with explicit
`-p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui` (a bare build skips the non-default
members). `tools/package-archive.sh` (Linux/macOS tar.gz; Linux adds a `share/` tree of
`.desktop` + hicolor icons) and `tools/make-appimage.sh` skip a missing tray/GUI with a loud
warning locally but FAIL under `CI=true`; the deb/rpm asset lists name all three (a missing
one fails cargo-deb). Launchers: `docs/packaging/gpuviewer.desktop` = the GUI (menu
default), `gpuviewer-tui.desktop` (Terminal=true), `gpuviewer-tray.desktop`. The AppImage's
`tools/appimage/AppRun` routes: no args → GUI (TUI when DISPLAY and WAYLAND_DISPLAY are
unset), `--tui`/`--tray`/`--gui`, any other args → the CLI. The GUI and tray paths do NOT
`exec`: the AppImage runtime unmounts the image when AppRun exits, and the GUI starts the
tray detached, so AppRun runs them and then holds while any `/proc/*/exe` still points into
the image. The tray's autostart from an AppImage is `$APPIMAGE --tray …`, minus any
`--gpuviewer` that names the transient mount (`crates/tray/src/app.rs
autostart_command_from`). Contract pinned by
`crates/tui/tests/packaging.rs`. The Homebrew tap is a separate repo
(`singhpratech/homebrew-tap`) whose formula is bumped by its `bump.yml`, run by hand on
release day with a daily schedule as a backstop GitHub may delay or skip (latest release →
per-target `SHA256SUMS-<target>` → Linux `brew audit`/`install`/`test` → commit → macOS
`test.yml`; first successful run 2026-12-09, by hand — the cron had never fired as of
2026-12-10, so the release checklist dispatches it and the docs promise no "within a
day"). The bump is NOT automatic on release until the staged workflows below are live. `packaging/homebrew-tap/` stages
the tap's NEXT workflows (SHA-pinned actions, `repository_dispatch` `gpuviewer-release`
fired by this repo's `tap-dispatch.yml` on publish, a `bump-path` re-bump job) until the
owner copies them over (its README says how; needs secret `HOMEBREW_TAP_DISPATCH_TOKEN`).
Every asset carries `THIRD-PARTY-NOTICES.txt` (written per target by
`tools/third-party-notices.py` beside the binaries; packaging fails under CI without it)
and the fonts' `OFL.txt`. Before checksumming, each release job RUNS what it ships
(`tools/smoke-release-assets.sh` / the pwsh twin): unpacked binaries, and
`install.sh`/`install.ps1` against a local mirror via `GPUVIEWER_BASE_URL`/`-BaseUrl`.
cargo-dist was rejected.

Local repro: `cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p
gpuviewer-gui`; `tools/package-archive.sh <target>`; `cargo deb -p gpuviewer-tui --no-build`
(cargo-deb 3.7.0 — `-p` takes the package **name**); `cargo generate-rpm -p crates/tui` **from
the workspace root** (cargo-generate-rpm 0.21.0 — `-p` takes the package **directory** and asset
paths resolve against CWD); `tools/make-appimage.sh` (appimagetool SHA-pinned at 1.9.1);
`tools/verify-release-assets.sh --only-present dist <ver>` (`tools/rpm-ls.py` lists an rpm
without `rpm`). The
AppImage bundles neither glibc (Linux builds on ubuntu-22.04 to hold the glibc 2.35 floor) nor
`libnvidia-ml.so.1`; the target is **gnu, never musl** — musl cannot dlopen libnvidia-ml.
Icons: `python3 tools/make-icons.py` (stdlib-only, but requires a locally installed headless
Chrome/Chromium). README/site screenshots (`docs/assets/{replay,timeline,process,overview}.svg`; the GUI's
`gui-*.png` come from `gui_screenshot_dump`, see the GUI test bullet) are rendered from the real
`ui::render` over the seeded demo, never drawn by hand: `GPV_SHOTS_DIR=/tmp/shots cargo test -p
gpuviewer-tui --bin gpuviewer -- --ignored screenshot_dump`, then `python3
tools/make-screenshots.py /tmp/shots docs/assets` (stdlib-only; block glyphs become rects).
The training manual (`docs/manual/*.gif` + `README.md`) is generated the same way, mock data
only: ignored `manual::manual_frames` tests in gui (iced_test, `ICED_TEST_BACKEND=tiny-skia`),
tui (`--bin gpuviewer`) and tray (needs a built `gpuviewer`) write `target/manual-frames/`,
then `python3 tools/make-manual.py target/manual-frames docs/manual` (Pillow + ffmpeg) adds
pointer/captions/key caps. Exact commands: `docs/manual/README.md` "Regenerating". The frame
dumpers refuse any frame containing this user/home/hostname; GIFs are capped at 2.5 MB.

deb/rpm asset lists live in `crates/tui/Cargo.toml` metadata and deliberately declare **no**
NVIDIA package dependency — the dlopen'd `libnvidia-ml.so.1` is invisible to DT_NEEDED scanners
and degrading is the designed behavior; never add one. `crates/tui/build.rs` embeds the Windows
`.exe` icon via winresource, gated on env `CARGO_CFG_TARGET_OS` (build scripts compile for the
HOST); Linux→Windows cross-builds skip the embed by design. User-facing install docs:
`docs/packaging/installing.md`.
