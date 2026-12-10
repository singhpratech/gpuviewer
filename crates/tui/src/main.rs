//! gpuviewer — the GPU task manager that remembers what happened and tells you why
//! (`gpuviewer_ipc::TAGLINE`): terminal UI, `--json` stream and the history subcommands.
//!
//! Modes:
//!   gpuviewer                 interactive TUI (always-on persistence + narrated events)
//!   gpuviewer --json          stream NDJSON v1 lines per tick to stdout
//!   gpuviewer --json --once   print one frame line plus its event lines, then exit
//!   gpuviewer report          print a plain-text digest of the recorded history
//!   gpuviewer demo            seed 8h of simulated history, open scrolled back to the story
//!   gpuviewer export OUT      copy a window of history into a standalone .gpvr file
//!   gpuviewer view FILE       replay a .gpvr file read-only (no GPU, no recording)
//!   gpuviewer --once          print a plain-text snapshot (nvidia-smi style) and exit
//!   gpuviewer config          print the config file path and the effective settings
//!
//! Persistence is on by default in the live modes: 10s/1m rollups + an event log go to the
//! history database (separate `-mock` file under `--mock`). `report` reads it back.

// Every unsafe block states why it is sound (`// SAFETY:`), enforced here.
#![deny(clippy::undocumented_unsafe_blocks)]

mod app;
mod collector;
mod config;
mod doctor;
mod proc_ledger;
mod proc_view;
mod setup;
mod signals;
mod snapshot;
#[cfg(test)]
mod torture;
mod ui;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use collector::{
    Backoff, Collector, Engine, EngineConfig, FrameDevice, TickOutcome, MAX_CONSECUTIVE_PANICS,
};
use gpuviewer_core::mock::MockBackend;
use gpuviewer_core::{
    now_ms, Confidence, DeviceId, Event, EventEngine, EventKind, GpuBackend, Severity, StaticInfo,
};
use gpuviewer_history::{
    DataSource, DeviceRow, Recorder, SqliteStore, StoreError, Tier, RETAIN_10S_MS, RETAIN_1M_MS,
    RETAIN_EVENTS_MS,
};
use serde::Serialize;

struct Args {
    json: bool,
    once: bool,
    mock: bool,
    interval: Duration,
    /// Adaptive idle backoff on (default); `--no-backoff` turns it off.
    backoff: bool,
    /// Opt-in NVML PCIe throughput (`--pcie-throughput` / `pcie_throughput = true`):
    /// each read blocks ~20 ms per direction per NVIDIA GPU, so it is off by default.
    pcie_throughput: bool,
    /// Persistence on (default); `--no-persist` turns it off (and with it, replay/report).
    persist: bool,
    /// Override history database path (else the per-OS default).
    db: Option<PathBuf>,
    /// `--on-event 'CMD'`: shell command fired for every emitted event.
    on_event: Option<String>,
    /// Mouse capture in the TUI (default on; `--no-mouse` / config `mouse = false`).
    mouse: bool,
    /// Resolved color mode (`--color`, else config, else auto).
    color: config::ColorMode,
    /// Initial chart style / story filter (config only).
    chart_style: Option<app::ChartStyle>,
    story_filter: Option<app::StoryFilter>,
    /// Process columns / chart panels from the setup screen's keys (config only).
    process_columns: Option<Vec<(setup::ProcCol, bool)>>,
    chart_panels: Option<Vec<(app::ChartPanel, bool)>>,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            json: false,
            once: false,
            mock: false,
            interval: Duration::from_millis(DEFAULT_INTERVAL_MS),
            backoff: true,
            pcie_throughput: false,
            persist: true,
            db: None,
            on_event: None,
            mouse: true,
            color: config::ColorMode::Auto,
            chart_style: None,
            story_filter: None,
            process_columns: None,
            chart_panels: None,
        }
    }
}

const DEFAULT_INTERVAL_MS: u64 = 1000;

/// Seed the flag defaults from the config file; flags parsed afterwards override.
fn args_from_config(cfg: &config::Config) -> Args {
    let mut a = Args::default();
    if let Some(ms) = cfg.interval_ms {
        a.interval = Duration::from_millis(ms.max(100));
    }
    if cfg.no_backoff == Some(true) {
        a.backoff = false;
    }
    if cfg.pcie_throughput == Some(true) {
        a.pcie_throughput = true;
    }
    if let Some(m) = cfg.mouse {
        a.mouse = m;
    }
    if let Some(c) = cfg.color {
        a.color = c;
    }
    a.chart_style = cfg.chart_style;
    a.story_filter = cfg.story_filter;
    a.process_columns = cfg.process_columns.clone();
    a.chart_panels = cfg.chart_panels.clone();
    a
}

/// Parsed `report` subcommand options.
struct ReportArgs {
    since: Option<String>,
    until: Option<String>,
    db: Option<PathBuf>,
    mock: bool,
    /// One JSON object instead of the text digest (`report --json`).
    json: bool,
}

/// Per-OS default location of the history database — the HELP-text mirror of
/// `gpuviewer_history::store::default_data_dir` (the single resolver). The help must tell
/// each OS's users the truth about where history actually lands, not the Linux story.
#[cfg(target_os = "windows")]
const DB_DEFAULT_HELP: &str = "%LOCALAPPDATA%\\gpuviewer\\history.db";
#[cfg(target_os = "macos")]
const DB_DEFAULT_HELP: &str = "~/Library/Application Support/gpuviewer/history.db";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const DB_DEFAULT_HELP: &str = "$XDG_DATA_HOME/gpuviewer/history.db";

/// Per-OS config file location — the HELP-text mirror of `config::config_dir_from`.
#[cfg(target_os = "windows")]
const CONFIG_DEFAULT_HELP: &str = "%APPDATA%\\gpuviewer\\config.toml";
#[cfg(target_os = "macos")]
const CONFIG_DEFAULT_HELP: &str = "~/Library/Application Support/gpuviewer/config.toml";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const CONFIG_DEFAULT_HELP: &str = "$XDG_CONFIG_HOME/gpuviewer/config.toml (else ~/.config/...)";

/// How `--on-event` dispatches on this OS, with an example in this OS's variable syntax.
/// The hook runs through the native shell (`collector::EventSink`), so on Windows the
/// help shows `cmd /C` + `%VAR%` — a `sh` incantation may not exist there at all.
#[cfg(windows)]
const ON_EVENT_SHELL_HELP: &str = "cmd /C";
// NOT `%GPV_EVENT_TITLE%`: cmd expands a %VAR% into the command line before parsing it,
// so text from a process name could chain commands. The values are stripped of cmd
// metacharacters anyway (`collector::cmd_safe`); the example reads the variable inside
// PowerShell, where it is never re-parsed as code.
#[cfg(windows)]
const ON_EVENT_EXAMPLE_HELP: &str = "--on-event \"powershell -NoProfile -Command curl.exe -s -d $env:GPV_EVENT_TITLE ntfy.sh/mytopic\"";
#[cfg(not(windows))]
const ON_EVENT_SHELL_HELP: &str = "sh -c";
#[cfg(not(windows))]
const ON_EVENT_EXAMPLE_HELP: &str = "--on-event 'curl -s -d \"$GPV_EVENT_TITLE\" ntfy.sh/mytopic'";

/// The `--help` text. A function (not a const) only because the per-OS fragments above
/// are interpolated; the wording is otherwise fixed.
fn help_text() -> String {
    format!("gpuviewer {} — {}\n\n\
    USAGE:\n  \
      gpuviewer [--json] [--once] [--mock] [--interval <ms>] [--no-backoff]\n            \
                [--db <path>] [--on-event <cmd>] [--no-mouse] [--color <when>]\n            \
                [--pcie-throughput]\n  \
      gpuviewer report [--since <spec>] [--until <spec>] [--db <path>] [--mock] [--json]\n  \
      gpuviewer demo [--seed-only]\n  \
      gpuviewer export [--since <spec>] [--until <spec>] [--keep-cmdline] [--db <path>]\n                   \
                       [--mock] <out.gpvr>\n  \
      gpuviewer view <file.gpvr>\n  \
      gpuviewer doctor [--db <path>] [--mock] [--json]\n  \
      gpuviewer config\n\n\
    LIVE OPTIONS:\n  \
      --json          stream one NDJSON frame per tick to stdout\n  \
      --once          with --json: print a single frame and exit. Without --json: print a\n                  \
                      plain-text snapshot (per GPU: util, VRAM, temp, power/limit, clocks,\n                  \
                      throttle state, processes; then host CPU/RAM) from a two-tick probe,\n                  \
                      and exit. The snapshot records nothing; \"—\" marks an unavailable metric\n  \
      --mock          use ONLY the simulated GPUs (deterministic; also the fallback when no\n                  \
                      GPU is found). Records to a SEPARATE history-mock.db, never real history\n  \
      --interval <ms> sampling interval, default 1000, minimum 100\n  \
      --no-backoff    disable the adaptive low-power cadence (idle GPUs are normally polled\n                  \
                      slower so polling does not keep them awake)\n  \
      --pcie-throughput  sample NVIDIA PCIe TX/RX throughput (off by default: NVML blocks\n                  \
                      ~20 ms per direction per GPU per tick to measure it)\n  \
      --no-persist    do not record history (the replay view and `report` need the recording)\n  \
      --db <path>     history database path (default: {DB_DEFAULT_HELP}).\n                  \
                      A database is stamped real or mock on first recording; recording the\n                  \
                      other kind into it is refused so simulations never pollute real history.\n                  \
                      Only ONE instance records to a database at a time — a second instance\n                  \
                      runs live-only (read-only modes like report/view are unrestricted)\n  \
      --on-event <c>  run `{ON_EVENT_SHELL_HELP} <c>` for every emitted event, with GPV_EVENT_KIND,\n                  \
                      GPV_EVENT_SEVERITY, GPV_EVENT_CONFIDENCE, GPV_EVENT_TITLE,\n                  \
                      GPV_EVENT_EVIDENCE, GPV_EVENT_DEVICE, GPV_EVENT_TS_MS (and, off\n                  \
                      Windows, GPV_EVENT_JSON) in the environment and the event as one\n                  \
                      JSON line on stdin (capped at 60 spawns/min). Titles contain process\n                  \
                      names: quote variables; on Windows cmd metacharacters are stripped\n                  \
                      from the values. Example:\n                  \
                      {ON_EVENT_EXAMPLE_HELP}\n  \
      --no-mouse      do not capture the mouse in the TUI (keeps the terminal's own text\n                  \
                      selection; with capture on: click a tab, wheel the story/process panes,\n                  \
                      click the timeline strips)\n  \
      --color <when>  auto (default: color unless NO_COLOR is set non-empty), always, never.\n                  \
                      Without color the TUI marks severity/throttle/LOST with bold/reverse\n\n\
    In the TUI, press ? for every key by mode.\n\n\
    config — print the config file path and the effective value of every key. The file is\n    \
    {CONFIG_DEFAULT_HELP}, flat `key = value` lines:\n  \
      interval_ms = 1000        sampling interval (like --interval)\n  \
      chart_style = \"braille\"   or \"solid\" (the c key)\n  \
      story_filter = \"all\"      or \"warnings\" / \"facts\" (the f key)\n  \
      mouse = true              false = --no-mouse\n  \
      color = \"auto\"            or \"always\" / \"never\" (like --color)\n  \
      no_backoff = false        true = --no-backoff\n  \
      pcie_throughput = false   true = --pcie-throughput\n  \
      process_columns = \"pid,gpu,name,…\"  shown process columns, in order (F2 / C)\n  \
      chart_panels = \"util_vram,…\"       the chart panels v cycles (F2 / C)\n    \
    The same file holds the window app's settings as gui_* keys.\n    \
    Command-line flags override the file. Unknown keys and bad values warn on stderr and\n    \
    are ignored; a malformed file warns and falls back to the defaults (never fatal)\n\n\
    report — print a plain-text digest of recorded history (no ANSI):\n  \
      --since <spec>  window start; default 24h\n  \
      --until <spec>  window end; default now\n  \
      --db <path>     history database to read (read-only)\n  \
      --mock          read the history-mock.db instead of real history\n  \
      --json          print one JSON object (\"type\":\"report\") instead of the text digest\n\n  \
      <spec> is a relative duration (12h, 45m, 7d) or a clock time (HH:MM, today; yesterday\n      \
      if that time is still in the future)\n\n\
    demo — seed 8h of simulated history into its own history-demo.db (history.db is never\n    \
    touched), then open the TUI already scrolled back to the last throttle onset:\n  \
      --seed-only     build the database and print the summary, then exit (no tty needed)\n\n\
    export — copy a window of recorded history into a standalone, shareable .gpvr file\n    \
    (opens anywhere with `gpuviewer view` — no GPU required). Prints per-table row counts;\n    \
    refuses to overwrite an existing output file:\n  \
      --since <spec>  window start; default 24h\n  \
      --until <spec>  window end; default now\n  \
      --keep-cmdline  include process command lines (omitted by default: a .gpvr is made\n                  \
                      to be shared, and argv can name private paths)\n  \
      --db <path>     source history database (default: the recorded default)\n  \
      --mock          read history-mock.db as the source\n\n\
    doctor — report what this build can see here: each backend (or why it was skipped),\n    \
    each device's available/unavailable metrics from a real two-tick probe, the Xid\n    \
    kernel-log status, and the history database, each absent metric with its reason.\n    \
    Records nothing; paste it into bug reports. --json prints one JSON object instead\n\n\
    view — replay a .gpvr file read-only: no backends, no recording, no live mode.\n    \
    q quits; ←→ or a/d scrub (A/D pages, g/G ends); Tab hands ↑↓ to the story, where\n    \
    enter jumps to the selected event\n\n\
    GENERAL:\n  \
      --version, -V   print version and exit\n  \
      --help, -h      show this help",
    env!("CARGO_PKG_VERSION"),
    gpuviewer_ipc::TAGLINE)
}

/// Write `text` to stdout, treating a broken pipe as the consumer hanging up — these
/// streams are built to be piped (`gpuviewer report | head`, `--json | jq`), and a Unix
/// tool ends quietly when its reader goes away, it does not panic (Rust ignores SIGPIPE,
/// so without this every `println!` aborts mid-stream). Returns `false` once stdout is
/// gone so streaming callers can stop ticking and flush their recording tail.
fn emit(text: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .is_ok()
}

/// [`emit`] with a trailing newline — one NDJSON line, one summary line.
fn emit_line(text: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").and_then(|()| out.flush()).is_ok()
}

/// The value after a value-taking `flag`. Refuses a missing value AND the next flag
/// swallowed as the value: `--db --json` used to record history into a file named
/// "--json" in the working directory, and `--on-event --json` set the hook to "--json"
/// while dropping the stream. A value that really starts with `--` is still reachable
/// (`./--name` for a path).
fn flag_value(it: &mut impl Iterator<Item = String>, flag: &str, need: &str) -> Result<String> {
    match it.next() {
        None => bail!("{flag} needs {need}"),
        Some(v) if v.starts_with("--") => {
            bail!("{flag} needs {need} (got the flag {v:?} instead)")
        }
        Some(v) => Ok(v),
    }
}

/// [`flag_value`] for a path: an empty path is refused too (`--db ""` recorded into
/// SQLite's anonymous temp database and dropped `.lock` files into the cwd).
fn flag_path(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<PathBuf> {
    let v = flag_value(it, flag, "a path")?;
    if v.is_empty() {
        bail!("{flag} needs a path (got an empty one)");
    }
    Ok(PathBuf::from(v))
}

fn parse_args(mut args: Args, it: impl Iterator<Item = String>) -> Result<Args> {
    let mut it = it;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => args.json = true,
            "--once" => args.once = true,
            "--mock" => args.mock = true,
            "--no-backoff" => args.backoff = false,
            "--pcie-throughput" => args.pcie_throughput = true,
            "--no-persist" => args.persist = false,
            "--no-mouse" => args.mouse = false,
            "--color" => {
                let v = flag_value(&mut it, "--color", "auto, always or never")?;
                args.color = config::ColorMode::parse(&v).ok_or_else(|| {
                    anyhow::anyhow!("--color: invalid value {v:?} (auto, always or never)")
                })?;
            }
            "--interval" => {
                let v = flag_value(&mut it, "--interval", "a value (ms)")?;
                let ms: u64 = v
                    .parse()
                    .map_err(|e| anyhow::anyhow!("--interval: invalid value {v:?}: {e}"))?;
                if ms < 100 {
                    eprintln!("gpuviewer: --interval {ms} clamped to 100ms");
                }
                args.interval = Duration::from_millis(ms.max(100));
            }
            "--db" => args.db = Some(flag_path(&mut it, "--db")?),
            "--on-event" => {
                args.on_event = Some(flag_value(&mut it, "--on-event", "a command")?);
            }
            "--version" | "-V" => {
                emit_line(concat!("gpuviewer ", env!("CARGO_PKG_VERSION")));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other => bail!("unknown flag: {other} (see --help)"),
        }
    }
    Ok(args)
}

/// Parse the `report` subcommand's args (already past the `report` token).
fn parse_report_args(mut it: impl Iterator<Item = String>) -> Result<ReportArgs> {
    let mut r = ReportArgs {
        since: None,
        until: None,
        db: None,
        mock: false,
        json: false,
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--since" => r.since = Some(flag_value(&mut it, "--since", "a spec")?),
            "--until" => r.until = Some(flag_value(&mut it, "--until", "a spec")?),
            "--db" => r.db = Some(flag_path(&mut it, "--db")?),
            "--mock" => r.mock = true,
            "--json" => r.json = true,
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other => bail!("unknown report flag: {other} (see --help)"),
        }
    }
    Ok(r)
}

/// Parsed `demo` subcommand options.
struct DemoArgs {
    /// Build the database and print the summary, then exit — CI and smoke scripts need the
    /// seeding without the TUI (which wants a tty).
    seed_only: bool,
}

fn parse_demo_args(it: impl Iterator<Item = String>) -> Result<DemoArgs> {
    let mut d = DemoArgs { seed_only: false };
    for a in it {
        match a.as_str() {
            "--seed-only" => d.seed_only = true,
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other => bail!("unknown demo flag: {other} (see --help)"),
        }
    }
    Ok(d)
}

/// Parsed `export` subcommand options.
struct ExportArgs {
    since: Option<String>,
    /// Window end; default now. "Send me last night's incident" should not drag in
    /// everything recorded since.
    until: Option<String>,
    /// Keep process command lines in the shareable file (dropped by default).
    keep_cmdline: bool,
    db: Option<PathBuf>,
    mock: bool,
    /// The output `.gpvr` path (positional).
    out: PathBuf,
}

fn parse_export_args(mut it: impl Iterator<Item = String>) -> Result<ExportArgs> {
    let mut since = None;
    let mut until = None;
    let mut keep_cmdline = false;
    let mut db = None;
    let mut mock = false;
    let mut out: Option<PathBuf> = None;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--since" => since = Some(flag_value(&mut it, "--since", "a spec")?),
            "--db" => db = Some(flag_path(&mut it, "--db")?),
            "--until" => until = Some(flag_value(&mut it, "--until", "a spec")?),
            "--keep-cmdline" => keep_cmdline = true,
            "--mock" => mock = true,
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other if other.starts_with('-') => bail!("unknown export flag: {other} (see --help)"),
            _ => {
                if out.is_some() {
                    bail!("export takes exactly one output path (got {a:?} too)");
                }
                out = Some(PathBuf::from(a));
            }
        }
    }
    Ok(ExportArgs {
        since,
        until,
        keep_cmdline,
        db,
        mock,
        out: out
            .ok_or_else(|| anyhow::anyhow!("export needs an output path, e.g. incident.gpvr"))?,
    })
}

/// Parse the `view` subcommand's single positional file argument.
fn parse_view_args(it: impl Iterator<Item = String>) -> Result<PathBuf> {
    let mut file: Option<PathBuf> = None;
    for a in it {
        match a.as_str() {
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other if other.starts_with('-') => bail!("unknown view flag: {other} (see --help)"),
            _ => {
                if file.is_some() {
                    bail!("view takes exactly one file (got {a:?} too)");
                }
                file = Some(PathBuf::from(a));
            }
        }
    }
    file.ok_or_else(|| anyhow::anyhow!("view needs a file, e.g. gpuviewer view incident.gpvr"))
}

fn main() -> Result<()> {
    // Before anything writes a file: a write past RLIMIT_FSIZE must fail with EFBIG (and
    // be narrated as recording_degraded), never kill the process with SIGXFSZ.
    signals::survive_file_size_limit();
    // Subcommands dispatch before the flag parser so their own options (which overlap names
    // like --db/--mock) are parsed in the right context.
    let mut raw = std::env::args().skip(1).peekable();
    match raw.peek().map(String::as_str) {
        Some("report") => {
            let _ = raw.next();
            return run_report(parse_report_args(raw)?);
        }
        Some("demo") => {
            let _ = raw.next();
            return run_demo(parse_demo_args(raw)?);
        }
        Some("export") => {
            let _ = raw.next();
            return run_export(parse_export_args(raw)?);
        }
        Some("view") => {
            let _ = raw.next();
            return run_view(parse_view_args(raw)?);
        }
        Some("doctor") => {
            let _ = raw.next();
            return run_doctor(raw);
        }
        Some("config") => {
            let _ = raw.next();
            return run_config(raw);
        }
        _ => {}
    }

    // Config file first (warnings to stderr, never fatal), then flags on top of it.
    let (cfg, _) = config::load_default_reporting();
    let args = parse_args(args_from_config(&cfg), raw)?;
    gpuviewer_core::set_pcie_throughput(args.pcie_throughput);

    // `--once` without `--json`: the human snapshot. It records nothing, so none of the
    // recording preflight below applies.
    if args.once && !args.json {
        emit(&snapshot::run(args.mock, args.interval)?);
        return Ok(());
    }

    // Contamination guard (the mock/--db hole): recording is always-on, and --db can point
    // a --mock session at ANY database — including a user's real history.db. Every recording
    // database carries a real/mock stamp; preflight the explicit --db here so a cross-mode
    // open is refused with one clean error before any backend is even probed. The engine's
    // own recording open claims the session's ACTUAL source again (it knows whether the
    // backends are mock, including the no-GPU fallback the flags cannot see), so a
    // mismatched database never receives a single row either way; this preflight exists
    // for the clean error message and the deterministic lock decision below. The default
    // paths need no preflight: the engine resolves them per mode through `open_default`,
    // which applies the same stamp rule itself (and mock already gets its own file there).
    let session_source = if args.mock {
        DataSource::Mock
    } else {
        DataSource::Real
    };
    let mut persist = args.persist;
    // Set when the preflight below loses the instance lock: this session records nothing,
    // but its replay/timeline still read the holder's file (read-only, lock-free).
    let mut replay_db_path = None;
    // Set when the preflight itself quarantined a corrupt --db: the engine's reopen finds
    // the fresh file healthy, so the reset must be handed over or it is never narrated.
    let mut preflight_reset = false;
    if persist {
        if let Some(db) = &args.db {
            match SqliteStore::open_recording(db, session_source) {
                // Stamped/verified; drop the handle — the engine reopens it for the session.
                Ok((_, was_reset)) => preflight_reset = was_reset,
                // The mismatch is the one error that MUST stop the run: recording would
                // corrupt the file. Anything else (permissions, disk full) keeps the
                // engine's existing best-effort behavior — it retries the open itself and
                // degrades to live-only with a stderr note rather than killing the view.
                Err(e @ StoreError::DataSourceMismatch { .. }) => bail!("{e}"),
                // The duplicate-narration blocker: a second instance recording into the
                // SAME database would double-count every rollup bucket and narrate every
                // event twice. The lock loser keeps WORKING — a monitor that refuses to
                // monitor is worse than one that does not record — so it runs live-only
                // with the reason on stderr (and the footer's "replay needs persistence"
                // hint, the same plumbing --no-persist uses). Deciding here, rather than
                // letting the engine race the holder for its own reopen, keeps the
                // session deterministic even if the other instance exits a moment later.
                // (The default, no---db paths get the same outcome inside the engine: its
                // open fails with the Locked error and it degrades to live-only with the
                // error printed.)
                Err(e @ StoreError::Locked { .. }) => {
                    eprintln!("gpuviewer: {e}");
                    // The tray's recorder holds it: the clean handoff, not a conflict.
                    if let Some(note) = collector::tray_handoff_note(db) {
                        eprintln!("gpuviewer: {note}");
                    }
                    eprintln!(
                        "gpuviewer: continuing live-only — history persistence disabled \
                         for this session (replay still reads the recording)"
                    );
                    persist = false;
                    replay_db_path = Some(db.clone());
                }
                Err(_) => {}
            }
        }
    }

    let config = EngineConfig {
        force_mock: args.mock,
        // Persistence is on by default in the live modes (the wedge feature; --no-persist
        // opts out, and losing the instance-lock race above turns it off too). --mock
        // records to a separate file so the demo/CI never pollute real flight history.
        persist,
        db_path: args.db.clone(),
        interval: args.interval,
        on_event: args.on_event.clone(),
        replay_db_path,
        preflight_reset,
    };
    let engine = Engine::new(config);

    // The preflight assumed --mock tells the whole story, but the mock backend is also the
    // automatic fallback when no real GPU is found — that session records simulated data
    // too. The engine's own recording open claims the data source the backends ACTUALLY
    // are, so with an explicit --db just verified/stamped "real" that claim was refused
    // and the database got ZERO writes (not even device-identity rows). What remains here
    // is the verdict: the user asked to record real history into their --db and there is
    // no real GPU to record — that deserves a loud startup error, not a session that
    // silently runs live-only. `persist`, not `args.persist`: a lock loser records
    // nothing, so there is nothing to refuse — bailing would wrongly kill its live-only
    // session.
    if persist && !args.mock && engine.mock_in_use() {
        if let Some(db) = &args.db {
            bail!(
                "no real GPU found — this session would record mock (simulated) data into {} \
                 (pass --mock with a separate --db, or --no-persist)",
                db.display()
            );
        }
    }

    // Live modes only: these hold a recording whose tail and stop mark a signal must not
    // throw away (see signals.rs).
    signals::install();
    if args.json {
        run_json(engine, args.interval, args.once, args.backoff)
    } else {
        let collector = Collector::start(engine, args.interval, args.backoff);
        let mut app = app::App::new(collector);
        apply_ui_prefs(&mut app, &args);
        app.run()
    }
}

/// Carry the resolved UI preferences (flags over config over environment) into the app.
fn apply_ui_prefs(app: &mut app::App, args: &Args) {
    app.mouse = args.mouse;
    app.color = args.color.enabled(std::env::var_os("NO_COLOR").as_ref());
    if let Some(s) = args.chart_style {
        app.chart_style = s;
    }
    if let Some(f) = args.story_filter {
        app.story_filter = f;
    }
    if let Some(c) = &args.process_columns {
        app.layout.cols = c.clone();
    }
    if let Some(p) = &args.chart_panels {
        app.layout.panels = p.clone();
    }
    app.chart_panel = app.layout.valid_panel(app.chart_panel);
    // Where the setup screen (F2/C) saves the layout.
    app.config_path = config::config_path();
}

/// `gpuviewer config`: where the config file lives and what every key resolves to. The
/// body is itself a valid config file (values, with their source as a comment), so it
/// can be redirected into place as a starting point.
fn run_config(mut it: impl Iterator<Item = String>) -> Result<()> {
    if let Some(a) = it.next() {
        if a == "--help" || a == "-h" {
            emit_line(&help_text());
            return Ok(());
        }
        bail!("unknown config flag: {a} (see --help)");
    }
    let (cfg, path) = config::load_default_reporting();
    let no_color = std::env::var_os("NO_COLOR");
    emit(&config_report(&cfg, path.as_deref(), no_color.as_ref()));
    Ok(())
}

fn config_report(
    cfg: &config::Config,
    path: Option<&Path>,
    no_color: Option<&std::ffi::OsString>,
) -> String {
    let mut out = String::new();
    match path {
        Some(p) => {
            let state = if p.exists() {
                "found"
            } else {
                "not found — built-in defaults apply"
            };
            out.push_str(&format!("# config file: {} ({state})\n", p.display()));
        }
        None => out.push_str(
            "# config file: none — no config directory could be resolved from the environment\n",
        ),
    }
    out.push_str("# effective values (command-line flags override these per run)\n");
    let src = |set: bool| if set { "config" } else { "default" };
    let eff = args_from_config(cfg);
    out.push_str(&format!(
        "interval_ms = {}    # {}\n",
        eff.interval.as_millis(),
        src(cfg.interval_ms.is_some())
    ));
    let style = match eff.chart_style.unwrap_or(app::ChartStyle::Braille) {
        app::ChartStyle::Braille => "braille",
        app::ChartStyle::Solid => "solid",
    };
    out.push_str(&format!(
        "chart_style = \"{style}\"    # {}\n",
        src(cfg.chart_style.is_some())
    ));
    let filter = match eff.story_filter.unwrap_or(app::StoryFilter::All) {
        app::StoryFilter::All => "all",
        app::StoryFilter::Warnings => "warnings",
        app::StoryFilter::Facts => "facts",
    };
    out.push_str(&format!(
        "story_filter = \"{filter}\"    # {}\n",
        src(cfg.story_filter.is_some())
    ));
    out.push_str(&format!(
        "mouse = {}    # {}\n",
        eff.mouse,
        src(cfg.mouse.is_some())
    ));
    let painted = if eff.color.enabled(no_color) {
        "colors on"
    } else if eff.color == config::ColorMode::Auto {
        "colors off: NO_COLOR is set"
    } else {
        "colors off"
    };
    out.push_str(&format!(
        "color = \"{}\"    # {} — {painted}\n",
        eff.color.name(),
        src(cfg.color.is_some())
    ));
    out.push_str(&format!(
        "no_backoff = {}    # {}\n",
        !eff.backoff,
        src(cfg.no_backoff.is_some())
    ));
    out.push_str(&format!(
        "pcie_throughput = {}    # {}\n",
        eff.pcie_throughput,
        src(cfg.pcie_throughput.is_some())
    ));
    let defaults = setup::ViewLayout::default();
    let layout = setup::ViewLayout {
        cols: eff.process_columns.clone().unwrap_or(defaults.cols),
        panels: eff.chart_panels.clone().unwrap_or(defaults.panels),
    };
    out.push_str(&format!(
        "process_columns = \"{}\"    # {} — the setup screen (F2 / C) writes it\n",
        layout.columns_value(),
        src(cfg.process_columns.is_some())
    ));
    out.push_str(&format!(
        "chart_panels = \"{}\"    # {}\n",
        layout.panels_value(),
        src(cfg.chart_panels.is_some())
    ));
    out.push_str(
        "# gui_* keys in this file belong to gpuviewer-gui (its Settings screen writes them)\n",
    );
    out
}

/// NDJSON v1 envelopes (docs/spec/ndjson-v1.md; conformance: tests/ndjson_contract.rs).
/// Each stdout line carries `"v":1` and a `"type"` discriminator so consumers can route
/// lines without guessing from field shapes. `"v"` bumps only on breaking change.
#[derive(Serialize)]
struct FrameLine<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    ts_ms: u64,
    devices: Vec<WireDevice<'a>>,
    /// Whole-host CPU/RAM this tick (additive): always present as a key, `null` when the
    /// host could not be read. Never part of the device array — the host is not a GPU.
    host: Option<&'a gpuviewer_core::HostSample>,
    /// The sleep the collector takes before the NEXT frame, ms (additive, 0.3). Equal to
    /// `--interval` normally; up to 5× (≤ 10 s) once every device has idled 60 ticks
    /// (adaptive backoff). A consumer's staleness rule must read this rather than assume
    /// the configured interval, or a deliberate backed-off gap reads as a stall.
    cadence_ms: u64,
}

/// A frame device on the wire: the collector's [`FrameDevice`] plus the additive `info`
/// object (the device's once-queried static facts — vendor, slowdown temperature, PCIe
/// maximum, and the honesty labels `source_caveat`/`process_hint`). A consumer needs
/// these to judge a reading (PCIe "below max", temperature "vs slowdown") or to say WHY
/// a metric is absent; the GUI reads them here because NDJSON is its only interface.
#[derive(Serialize)]
struct WireDevice<'a> {
    #[serde(flatten)]
    dev: &'a FrameDevice,
    /// `null` only if the device has no static info (never the case for a registered
    /// device today; kept nullable so a future source may omit it).
    info: Option<&'a WireInfo>,
}

/// The `info` object (docs/spec/ndjson-v1.md "Device info object"). Every field nullable
/// except `vendor`/`backend`; absence means the source does not expose it.
#[derive(Serialize)]
struct WireInfo {
    vendor: gpuviewer_core::Vendor,
    backend: String,
    driver_version: Option<String>,
    power_limit_mw: Option<u32>,
    max_sm_clock_mhz: Option<u32>,
    temp_slowdown_c: Option<f32>,
    pcie_max_gen: Option<u32>,
    pcie_max_width: Option<u32>,
    process_hint: Option<String>,
    source_caveat: Option<String>,
}

impl WireInfo {
    fn of(i: &StaticInfo) -> Self {
        Self {
            vendor: i.vendor,
            backend: i.backend.clone(),
            driver_version: i.driver_version.clone(),
            power_limit_mw: i.power_limit_mw,
            max_sm_clock_mhz: i.max_sm_clock_mhz,
            temp_slowdown_c: i.temp_slowdown_c,
            pcie_max_gen: i.pcie_max_gen,
            pcie_max_width: i.pcie_max_width,
            process_hint: i.process_hint.clone(),
            source_caveat: i.source_caveat.clone(),
        }
    }
}

/// One line per event, emitted immediately after the frame line of the tick that produced
/// it — events are not embedded in the frame, so `tail`-style consumers can filter by
/// `"type"` alone.
#[derive(Serialize)]
struct EventLine<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    event: &'a Event,
}

fn run_json(mut engine: Engine, interval: Duration, once: bool, backoff: bool) -> Result<()> {
    // Static facts are queried once at startup; serialize them once per device id.
    let infos: std::collections::HashMap<DeviceId, WireInfo> = engine
        .static_infos()
        .iter()
        .map(|i| (i.id.clone(), WireInfo::of(i)))
        .collect();
    // The same adaptive backoff the TUI collector runs (`--no-backoff` turns it off): the
    // GUI's and the tray's live data come from THIS loop, so without it every desktop
    // session polled an idle GPU at full rate — the bottom #1291 harm, and ~4.7% of a core
    // on an idle laptop. Frame `ts_ms` stays the real sample time; the stretched sleep is
    // announced per frame as `cadence_ms` so consumers judge staleness honestly.
    let mut cadence = Backoff::new(backoff, interval, infos.len());
    loop {
        // The same panic firewall the TUI's collector thread runs behind: a panicked tick
        // emits its CollectorStall event line (an existing kind — the NDJSON contract is
        // untouched; the fact was already persisted/`--on-event`-fired inside the guard)
        // and the stream retries; a fatal panic ends the stream loudly — final stderr
        // line, nonzero exit — never by silently emitting nothing forever. A `--once` run
        // retries within the budget or dies loudly.
        let frame = match engine.tick_guarded() {
            TickOutcome::Frame(frame) => frame,
            TickOutcome::Panicked { event, fatal, .. } => {
                let line = serde_json::to_string(&EventLine {
                    v: 1,
                    kind: "event",
                    event: &event,
                })?;
                if !emit_line(&line) {
                    // Consumer gone: end the session (stop mark + tail), recording-only.
                    engine.finish();
                    return Ok(());
                }
                if fatal {
                    // The stream is still open on this path, so the session's stop mark
                    // goes out as the final line before the loud exit.
                    emit_stop_mark(&mut engine);
                    bail!(
                        "collector stopped: {MAX_CONSECUTIVE_PANICS} consecutive tick \
                         panics — stream ended (panic details on stderr above)"
                    );
                }
                if signals::sleep_or_shutdown(interval) {
                    emit_stop_mark(&mut engine);
                    return Ok(());
                }
                continue;
            }
        };
        let sleep = cadence.observe(&frame);
        engine.set_cadence(sleep);
        let mut lines = vec![serde_json::to_string(&FrameLine {
            v: 1,
            kind: "frame",
            ts_ms: frame.ts_ms,
            cadence_ms: sleep.as_millis() as u64,
            devices: frame
                .devices
                .iter()
                .map(|dev| WireDevice {
                    dev,
                    info: infos.get(&dev.id),
                })
                .collect(),
            host: frame.host.as_ref(),
        })?];
        for event in &frame.events {
            lines.push(serde_json::to_string(&EventLine {
                v: 1,
                kind: "event",
                event,
            })?);
        }
        for line in &lines {
            if !emit_line(line) {
                // The consumer hung up (`--json | head` is a normal way to grab a frame).
                // End the run cleanly, persisting the tail (and the session's stop mark —
                // recording-only here: stdout is already gone) like any other exit.
                engine.finish();
                return Ok(());
            }
        }
        if once {
            // The session ends here, and stdout is still open: the stop mark is the
            // stream's final line (the spec documents this emission choice), then the
            // partial tail persists like any other exit.
            emit_stop_mark(&mut engine);
            return Ok(());
        }
        // SIGTERM (`systemctl stop`), SIGINT, SIGHUP: the same clean end as `--once` — the
        // stream is still open, so the stop mark goes out as the final line.
        if signals::sleep_or_shutdown(sleep) {
            emit_stop_mark(&mut engine);
            return Ok(());
        }
    }
}

/// End the recording session and, when a stop mark was written, put it on the NDJSON
/// stream as the final event line. Emission is best-effort — `finish` already persisted
/// the mark, and a consumer that vanished between the last frame and this line loses
/// nothing from the recording.
fn emit_stop_mark(engine: &mut Engine) {
    if let Some(event) = engine.finish() {
        if let Ok(line) = serde_json::to_string(&EventLine {
            v: 1,
            kind: "event",
            event: &event,
        }) {
            let _ = emit_line(&line);
        }
    }
}

// ===========================================================================================
// report subcommand — a plain-text (no ANSI) digest of recorded history.
// ===========================================================================================

/// Resolve a `--since`/`--until` SPEC against `now_ms`:
/// - `12h` / `45m` / `7d` → that long before `now`.
/// - `HH:MM` → that clock time *today*; if today's instant is still in the future relative to
///   `now`, it means yesterday (you cannot have recorded a future event).
///
/// `now_ms` is passed in (not read from the clock) so the parser is deterministic in tests.
/// Returns `None` for an unparseable spec so the caller can report a clear error.
fn parse_spec(spec: &str, now_ms: u64) -> Option<u64> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    // Relative duration: <digits><unit> where unit ∈ {s, m, h, d}.
    if let Some(unit) = spec.chars().last() {
        if matches!(unit, 's' | 'm' | 'h' | 'd') {
            let num: u64 = spec[..spec.len() - 1].parse().ok()?;
            let secs = match unit {
                's' => num,
                'm' => num.checked_mul(60)?,
                'h' => num.checked_mul(3600)?,
                'd' => num.checked_mul(86_400)?,
                _ => unreachable!(),
            };
            let ms = secs.checked_mul(1000)?;
            return Some(now_ms.saturating_sub(ms));
        }
    }

    // Clock time HH:MM (today, or yesterday if that instant is still in the future).
    let (h, m) = spec.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    clock_spec_in(&chrono::Local, h, m, now_ms)
}

/// `HH:MM` → unix ms in zone `tz` (the clock seam: production passes `Local`, tests a zone
/// with DST transitions). Resolved on the CALENDAR, never by ±24 h arithmetic, and total
/// over DST:
/// - the fall-back hour (the clock read HH:MM twice) → the EARLIER instant, so a window
///   starting there covers both passes rather than silently dropping the first;
/// - the spring-forward gap (HH:MM never happened that day) → the instant the gap ends,
///   the first moment the clock read past HH:MM.
///
/// The previous `with_hour`/`- Duration::days(1)` form refused both DST cases as
/// "cannot parse", and its "yesterday" was 24 h back — an hour off the asked-for clock
/// time whenever a transition fell in between.
fn clock_spec_in<Tz: chrono::TimeZone>(tz: &Tz, h: u32, m: u32, now_ms: u64) -> Option<u64> {
    use chrono::LocalResult;
    let now = tz
        .timestamp_millis_opt(i64::try_from(now_ms).ok()?)
        .single()?;
    let at = |date: chrono::NaiveDate| -> Option<i64> {
        let naive = date.and_hms_opt(h, m, 0)?;
        match tz.from_local_datetime(&naive) {
            LocalResult::Single(t) => Some(t.timestamp_millis()),
            LocalResult::Ambiguous(earlier, _) => Some(earlier.timestamp_millis()),
            // Real gaps are at most a few hours; step to the first minute that exists.
            LocalResult::None => (1..=24 * 60).find_map(|k| {
                tz.from_local_datetime(&(naive + chrono::Duration::minutes(k)))
                    .earliest()
                    .map(|t| t.timestamp_millis())
            }),
        }
    };
    let today = now.date_naive();
    let mut chosen = at(today)?;
    if chosen > now_ms as i64 {
        chosen = at(today.pred_opt()?)?;
    }
    Some(chosen.max(0) as u64)
}

fn run_report(args: ReportArgs) -> Result<()> {
    let now = now_ms();
    let from = match &args.since {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--since: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now.saturating_sub(24 * 3600 * 1000),
    };
    let to = match &args.until {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--until: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now,
    };
    // An inverted or empty window is a typo, never a question with the answer "no recorded
    // history" — saying that about a window that cannot hold any would be a confident lie
    // (export refuses the same way).
    if to <= from {
        bail!(
            "empty window: --until ({}) is not after --since ({})",
            fmt_clock(to),
            fmt_clock(from)
        );
    }

    // Resolve the database path. --db wins; else the per-OS default, with --mock selecting the
    // separate mock file (same rule the writer uses, so report reads what the run recorded).
    let path = match &args.db {
        Some(p) => p.clone(),
        None => default_history_path(args.mock)?,
    };
    if !path.exists() {
        // A friendly, actionable error — not a panic. Exit 1 distinguishes "no file" from
        // "empty store" (exit 0), which a script may want to branch on.
        bail!(
            "no history database at {} — run gpuviewer first to record, or pass --db <path>{}",
            path.display(),
            if args.mock {
                ""
            } else {
                " (use --mock for the simulated run's history)"
            }
        );
    }

    let store = SqliteStore::open_readonly(&path)
        .map_err(|e| anyhow::anyhow!("cannot open {} read-only: {e}", path.display()))?;

    let report = if args.json {
        build_report_json(&store, from, to)?
    } else {
        build_report(&store, from, to)?
    };
    emit(&report);
    Ok(())
}

/// One device's window summary in `report --json`. Field meanings match the text
/// digest's line; every number is nullable for the same reason the NDJSON stream's are.
#[derive(Serialize)]
struct ReportDevice {
    id: DeviceId,
    name: String,
    /// False when the window holds no rollups for this device (it was absent, or nothing
    /// was recording) — the numbers below are then all null, never zeros.
    has_samples: bool,
    util_avg_pct: Option<f32>,
    util_max_pct: Option<f32>,
    temp_max_c: Option<f32>,
    /// Peak of the per-bucket average memory used, bytes (same as the text digest).
    mem_max_bytes: Option<u64>,
    /// Rollup buckets in which at least one frame observed throttling. `null` when NO
    /// bucket in the window could observe the throttle bitmask at all (WDDM, Apple, a
    /// NOT_SUPPORTED NVML board, pre-v3 rows): "never observable" is not "0 throttled".
    throttle_buckets: Option<u64>,
    /// Rollup buckets in which the throttle state was readable — the denominator for
    /// `throttle_buckets`. 0 means throttling was unobservable for the whole window.
    throttle_observed_buckets: u64,
    /// Width of the buckets the counts above are in, seconds: 60 (the 1m tier, preferred
    /// for a window summary) or 10 (when only 10s rows cover the window). `null` without
    /// samples. A consumer comparing against a 10s timeline needs this — 3 one-minute
    /// buckets are not 3 ten-second ones.
    bucket_s: Option<u64>,
}

/// `(throttled buckets, observable buckets)` over a window's rollups. A bucket is
/// observable if any of its frames read the throttle bitmask; a bucket with throttling
/// recorded counts as observed even without the v3 tally (an asserted bit is a fact). The
/// throttled count is `None` when nothing in the window was observable — reporting `0`
/// there would turn a blind spot into an observed all-clear.
fn throttle_summary(rows: &[gpuviewer_history::SampleRollup]) -> (Option<u64>, u64) {
    let observed = rows
        .iter()
        .filter(|r| r.throttle_observed_n > 0 || r.throttle_n > 0)
        .count() as u64;
    let throttled = rows.iter().filter(|r| r.throttle_n > 0).count() as u64;
    ((observed > 0).then_some(throttled), observed)
}

#[derive(Serialize)]
struct ReportJson<'a> {
    v: u8,
    #[serde(rename = "type")]
    kind: &'static str,
    from_ms: u64,
    to_ms: u64,
    devices: Vec<ReportDevice>,
    /// The window's events, oldest first, in the NDJSON event shape (minus the envelope).
    events: &'a [Event],
}

/// `report --json`: the digest as ONE JSON object (`"type":"report"`, `"v":1`) for
/// scripts and dashboards — the text digest's numbers without the scraping.
fn build_report_json(store: &SqliteStore, from: u64, to: u64) -> Result<String> {
    let devices = store
        .devices()
        .map_err(|e| anyhow::anyhow!("reading devices: {e}"))?;
    let events = store
        .events_between(from, to)
        .map_err(|e| anyhow::anyhow!("reading events: {e}"))?;
    let mut out_devices = Vec::with_capacity(devices.len());
    for d in &devices {
        let mut tier = Tier::OneMin;
        let mut rows = store
            .samples_between(&d.device_id, from, to, tier)
            .unwrap_or_default();
        if rows.is_empty() {
            tier = Tier::TenSec;
            rows = store
                .samples_between(&d.device_id, from, to, tier)
                .unwrap_or_default();
        }
        out_devices.push(ReportDevice {
            bucket_s: (!rows.is_empty()).then_some(tier.width_ms() / 1000),
            id: d.device_id.clone(),
            name: d.name.clone(),
            has_samples: !rows.is_empty(),
            util_avg_pct: mean(rows.iter().filter_map(|r| r.util_avg)),
            util_max_pct: rows.iter().filter_map(|r| r.util_max).fold(None, fmax),
            temp_max_c: rows.iter().filter_map(|r| r.temp_max_c).fold(None, fmax),
            mem_max_bytes: rows.iter().filter_map(|r| r.mem_avg).max(),
            throttle_buckets: throttle_summary(&rows).0,
            throttle_observed_buckets: throttle_summary(&rows).1,
        });
    }
    let mut s = serde_json::to_string(&ReportJson {
        v: 1,
        kind: "report",
        from_ms: from,
        to_ms: to,
        devices: out_devices,
        events: &events,
    })?;
    s.push('\n');
    Ok(s)
}

/// Build the digest text from an already-open store. Split from `run_report` so it can be
/// tested against a store seeded inline (no process spawn, no real history file).
fn build_report(store: &SqliteStore, from: u64, to: u64) -> Result<String> {
    let devices = store
        .devices()
        .map_err(|e| anyhow::anyhow!("reading devices: {e}"))?;
    let events = store
        .events_between(from, to)
        .map_err(|e| anyhow::anyhow!("reading events: {e}"))?;

    // Empty store: say exactly that and let the caller exit 0.
    let no_samples = devices.iter().all(|d| {
        store
            .samples_between(&d.device_id, from, to, Tier::OneMin)
            .map(|v| v.is_empty())
            .unwrap_or(true)
            && store
                .samples_between(&d.device_id, from, to, Tier::TenSec)
                .map(|v| v.is_empty())
                .unwrap_or(true)
    });
    if (devices.is_empty() || no_samples) && events.is_empty() {
        return Ok(format!(
            "gpuviewer report — {} .. {}: no recorded history in this window\n",
            fmt_clock(from),
            fmt_clock(to),
        ));
    }

    let (facts, inferences) = events
        .iter()
        .fold((0u32, 0u32), |(f, l), e| match e.confidence {
            Confidence::Fact => (f + 1, l),
            Confidence::Likely => (f, l + 1),
        });

    let mut out = String::new();
    out.push_str(&format!(
        "gpuviewer report — {} .. {} ({} events: {} facts, {} inferences)\n",
        fmt_clock(from),
        fmt_clock(to),
        events.len(),
        facts,
        inferences,
    ));

    // Per-device summary line. Prefer the 1m tier (the long tail) for the window summary;
    // a wholly-within-48h window may only have 10s rows, so fall back to those.
    out.push('\n');
    let label = device_labels(&devices);
    for d in &devices {
        let mut rows = store
            .samples_between(&d.device_id, from, to, Tier::OneMin)
            .unwrap_or_default();
        if rows.is_empty() {
            rows = store
                .samples_between(&d.device_id, from, to, Tier::TenSec)
                .unwrap_or_default();
        }
        let short = label
            .get(&d.device_id)
            .cloned()
            .unwrap_or_else(|| d.name.clone());
        if rows.is_empty() {
            out.push_str(&format!("{short} ({}): no samples in window\n", d.name));
            continue;
        }
        let util_avg = mean(rows.iter().filter_map(|r| r.util_avg));
        let util_max = rows.iter().filter_map(|r| r.util_max).fold(None, fmax);
        let temp_max = rows.iter().filter_map(|r| r.temp_max_c).fold(None, fmax);
        let mem_max = rows.iter().filter_map(|r| r.mem_avg).max();
        // `throttle_n` counts throttled raw samples WITHIN one bucket; summing it across
        // rows would report sample counts under a "buckets" label (5x off at 1Hz/10s).
        // Count buckets that saw any throttling, which is what the label promises — and
        // only over buckets that could see throttling at all.
        let throttle = match throttle_summary(&rows) {
            (Some(n), observed) if observed == rows.len() as u64 => {
                format!("throttle buckets {n}")
            }
            (Some(n), observed) => format!("throttle buckets {n} of {observed} observable"),
            (None, _) => "throttle not observable on this source".to_string(),
        };

        out.push_str(&format!(
            "{short} ({}): util avg {} / max {}, temp max {}, mem max {}, {throttle}\n",
            d.name,
            fmt_pct(util_avg),
            fmt_pct(util_max),
            fmt_temp(temp_max),
            fmt_mem(mem_max),
        ));
    }

    // Chronological event list.
    out.push('\n');
    if events.is_empty() {
        out.push_str("(no events in window)\n");
    } else {
        for e in &events {
            let sev = match e.severity {
                Severity::Critical => "CRIT",
                Severity::Warning => "WARN",
                Severity::Info => "INFO",
            };
            let conf = match e.confidence {
                Confidence::Fact => "[fact]  ",
                Confidence::Likely => "[likely]",
            };
            // The stored title already begins with the device's short name (the event engine
            // narrates "GPU0 began throttling …"), so we do NOT prefix the label again — that
            // would read "GPU0 GPU0 …". A title that does not name a device (e.g. a collector
            // stall) carries its own context.
            out.push_str(&format!(
                "{}  {sev}  {conf}  {}\n",
                fmt_clock_full(e.ts_ms),
                e.title,
            ));
        }
    }

    // Footer: the retention windows so the reader knows how far back the data can reach.
    out.push('\n');
    out.push_str(&format!(
        "retention: 10s detail kept {}, 1m detail kept {}, events kept {}\n",
        fmt_retain(RETAIN_10S_MS),
        fmt_retain(RETAIN_1M_MS),
        fmt_retain(RETAIN_EVENTS_MS),
    ));
    Ok(out)
}

/// Stable GPU0/GPU1/... short labels in device-id order, matching the live UI's naming.
fn device_labels(
    devices: &[gpuviewer_history::DeviceRow],
) -> std::collections::HashMap<DeviceId, String> {
    devices
        .iter()
        .enumerate()
        .map(|(i, d)| (d.device_id.clone(), format!("GPU{i}")))
        .collect()
}

fn mean(it: impl Iterator<Item = f32>) -> Option<f32> {
    let mut sum = 0.0f64;
    let mut n = 0u32;
    for v in it {
        sum += v as f64;
        n += 1;
    }
    (n > 0).then(|| (sum / n as f64) as f32)
}

/// `Option`-aware float max for `fold`.
fn fmax(acc: Option<f32>, v: f32) -> Option<f32> {
    Some(acc.map_or(v, |a| a.max(v)))
}

fn fmt_pct(v: Option<f32>) -> String {
    v.map(|p| format!("{p:.0}%"))
        .unwrap_or_else(|| "n/a".into())
}

fn fmt_temp(v: Option<f32>) -> String {
    v.map(|t| format!("{t:.0}\u{00b0}C"))
        .unwrap_or_else(|| "n/a".into())
}

fn fmt_mem(v: Option<u64>) -> String {
    v.map(gpuviewer_core::fmt_bytes)
        .unwrap_or_else(|| "n/a".into())
}

/// Retention window as a coarse human string (only ever 48h / 30d here).
fn fmt_retain(ms: u64) -> String {
    let hours = ms / (3600 * 1000);
    if hours >= 24 && hours.is_multiple_of(24) {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    }
}

/// Date + time of day for the window endpoints in the header (a multi-day report needs the
/// date, not just HH:MM).
fn fmt_clock(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "????-??-?? ??:??".into())
}

/// HH:MM:SS for an event row.
fn fmt_clock_full(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".into())
}

/// The default history path for `report`/`export`, mirroring `SqliteStore::open_default`'s
/// naming so they read the same file the collector wrote. Resolved without opening
/// anything, through the store's own per-OS `default_data_dir` — ONE resolver, so the
/// subcommands can never drift from where the collector records (the cross-platform
/// design's reason for deleting the resolver this binary used to duplicate).
fn default_history_path(mock: bool) -> Result<PathBuf> {
    let file = if mock {
        "history-mock.db"
    } else {
        "history.db"
    };
    Ok(gpuviewer_history::store::default_data_dir()?.join(file))
}

// ===========================================================================================
// demo subcommand — seed 8h of simulated history, then open the TUI already scrolled back.
// ===========================================================================================

/// How much simulated history `demo` seeds, at [`DEMO_STEP_MS`] per simulated tick.
const DEMO_SPAN_MS: u64 = 8 * 3600 * 1000;
const DEMO_STEP_MS: u64 = 1000;

fn run_demo(args: DemoArgs) -> Result<()> {
    // The demo gets its OWN file next to the default path, deleted and recreated on every
    // run: the demo must be reproducible, and it must never touch history.db (nor even the
    // mock file a real `--mock` session may be recording to).
    let path = gpuviewer_history::store::default_data_dir()?.join("history-demo.db");
    // Probe the instance lock BEFORE deleting: another live session may be recording to
    // this very file (a second `demo`, or `--mock --db .../history-demo.db`), and deleting
    // a recording out from under its writer is the destructive cousin of the audit's
    // duplicate-narration blocker. The probe handle drops immediately and seed_demo
    // re-locks; the instant between is a demo-only race we accept over threading a lock
    // handle through the seeder. Any non-lock error (no file yet, corrupt leftovers) is
    // exactly what the recreate below resolves.
    if let Err(e @ StoreError::Locked { .. }) = SqliteStore::open_recording(&path, DataSource::Mock)
    {
        bail!("{e}");
    }
    let _ = std::fs::remove_file(&path);
    for ext in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_os_string();
        side.push(ext);
        let _ = std::fs::remove_file(side);
    }

    let now = now_ms();
    let (events, throttles) = seed_demo(&path, now.saturating_sub(DEMO_SPAN_MS), now)?;
    emit_line(&format!(
        "seeded {}h of simulated history: {events} events, {throttles} throttle episodes \
         (db: {})",
        DEMO_SPAN_MS / 3_600_000,
        path.display()
    ));
    if args.seed_only {
        return Ok(());
    }

    // The TUI's first sight is the scroll-back answering "why did it slow down": open in
    // replay at the most recent throttle onset (or, should the seed somehow hold none, at
    // the newest recorded moment — `enter_replay(None)`'s fallback). The live session keeps
    // running underneath with `--mock` semantics, recording onto the same demo file.
    let anchor = SqliteStore::open_readonly(&path)
        .ok()
        .and_then(|s| s.latest_event_ms(Some(EventKind::ThrottleStart)).ok())
        .flatten();
    let interval = Duration::from_millis(1000);
    let engine = Engine::new(EngineConfig {
        force_mock: true,
        persist: true,
        db_path: Some(path),
        interval,
        on_event: None,
        replay_db_path: None,
        // The demo file was just deleted and reseeded: nothing was reset behind the user.
        preflight_reset: false,
    });
    let collector = Collector::start(engine, interval, true);
    let mut app = app::App::new(collector);
    apply_ui_prefs(
        &mut app,
        &args_from_config(&config::load_default_reporting().0),
    );
    app.enter_replay(anchor);
    app.run()
}

/// Drive the mock simulation from `from_ms` to `to_ms` at 1s steps through the real event
/// engine and recorder — the exact pipeline a live session runs, so the seeded history is
/// indistinguishable from a recording that ran all morning. Returns `(events recorded,
/// throttle episodes among them)`.
fn seed_demo(path: &Path, from_ms: u64, to_ms: u64) -> Result<(usize, usize)> {
    // The demo is simulation — stamp the (freshly recreated) file `mock` so a later real
    // session pointed at it with --db is refused instead of mixing hardware history in.
    let (store, _) = SqliteStore::open_recording(path, DataSource::Mock)
        .map_err(|e| anyhow::anyhow!("cannot create demo database at {}: {e}", path.display()))?;
    let mut rec = Recorder::new(store);
    let mut mock = MockBackend::new();
    let mut engine = EventEngine::new();

    // Register devices first (store rows + GPU0/GPU1 short names), mirroring Engine::new.
    let mut infos = Vec::new();
    for (i, id) in mock.devices().into_iter().enumerate() {
        let info = mock
            .static_info(&id)
            .map_err(|e| anyhow::anyhow!("mock static_info for {id}: {e}"))?;
        rec.store_mut()
            .register_device(&id, &info.name, info.vendor, info.mem_total_bytes)
            .map_err(|e| anyhow::anyhow!("registering {id}: {e}"))?;
        engine.register_device(id, format!("GPU{i}"));
        infos.push(info);
    }

    let mut events = 0usize;
    let mut throttles = 0usize;
    for ts in (from_ms..=to_ms).step_by(DEMO_STEP_MS as usize) {
        let mut tick_events = Vec::new();
        for (id, sample, procs) in &mock.tick_at(ts) {
            // Match by id, not position — a reordered `tick_at` must not cross-wire the
            // per-device thresholds (mem totals, slowdown temps) into the wrong sim.
            let info = infos.iter().find(|i| i.id == *id);
            tick_events.extend(engine.observe(
                id,
                sample,
                // The mock always observes its own process list.
                Some(procs.as_slice()),
                info.and_then(|i| i.mem_total_bytes),
                info.and_then(|i| i.temp_slowdown_c),
            ));
            rec.observe(id, sample, procs);
        }
        events += tick_events.len();
        throttles += tick_events
            .iter()
            .filter(|e| e.kind == EventKind::ThrottleStart)
            .count();
        rec.record_events(&tick_events);
    }
    // Persist the partial tail buckets so the recording reaches all the way to `to_ms`.
    rec.flush();
    Ok((events, throttles))
}

// ===========================================================================================
// doctor subcommand — what this build can see on this machine (see doctor.rs).
// ===========================================================================================

fn run_doctor(it: impl Iterator<Item = String>) -> Result<()> {
    let mut mock = false;
    let mut json = false;
    let mut db: Option<PathBuf> = None;
    let mut it = it;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mock" => mock = true,
            "--json" => json = true,
            "--db" => db = Some(flag_path(&mut it, "--db")?),
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other => bail!("unknown doctor flag: {other} (see --help)"),
        }
    }
    let db = db.or_else(|| default_history_path(mock).ok());
    if json {
        emit_line(&doctor::report_json(mock, db)?);
    } else {
        emit(&doctor::report(mock, db)?);
    }
    Ok(())
}

// ===========================================================================================
// export subcommand — copy a window of history into a standalone, shareable .gpvr file.
// ===========================================================================================

fn run_export(args: ExportArgs) -> Result<()> {
    let now = now_ms();
    let from = match &args.since {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--since: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now.saturating_sub(24 * 3600 * 1000),
    };
    let to = match &args.until {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--until: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now,
    };
    if to <= from {
        bail!(
            "empty window: --until ({}) is not after --since ({})",
            fmt_clock(to),
            fmt_clock(from)
        );
    }

    let src = match &args.db {
        Some(p) => p.clone(),
        None => default_history_path(args.mock)?,
    };
    if !src.exists() {
        bail!(
            "no history database at {} — run gpuviewer first to record, or pass --db <path>",
            src.display()
        );
    }
    if args.out.exists() {
        // The store enforces this too; checking here keeps the message at CLI altitude.
        bail!(
            "refusing to overwrite {} — pick a new output path",
            args.out.display()
        );
    }

    let store = SqliteStore::open_readonly(&src)
        .map_err(|e| anyhow::anyhow!("cannot open {} read-only: {e}", src.display()))?;
    let counts = store
        .export_to(&args.out, from, to, args.keep_cmdline)
        .map_err(|e| anyhow::anyhow!("export failed: {e}"))?;

    emit(&format!(
        "exported {} .. {} into {}\n  devices        {}\n  samples_10s    {}\n  \
         samples_1m     {}\n  processes_10s  {}\n  events         {}\n{}",
        fmt_clock(from),
        fmt_clock(to),
        args.out.display(),
        counts.devices,
        counts.samples_10s,
        counts.samples_1m,
        counts.processes_10s,
        counts.events,
        if args.keep_cmdline {
            "  process command lines KEPT (--keep-cmdline) — review before sharing\n"
        } else {
            "  process command lines omitted (pass --keep-cmdline to include them)\n"
        },
    ));
    Ok(())
}

// ===========================================================================================
// view subcommand — replay a .gpvr file read-only: no backends, no collector, no recorder.
// ===========================================================================================

fn run_view(path: PathBuf) -> Result<()> {
    if !path.exists() {
        bail!(
            "no such file: {} — export one with `gpuviewer export incident.gpvr`",
            path.display()
        );
    }
    // SQLite reads a directory as "disk I/O error" — name the actual mistake instead.
    if path.is_dir() {
        bail!(
            "{} is a directory, not a gpuviewer recording (.gpvr)",
            path.display()
        );
    }
    let store = SqliteStore::open_readonly(&path)
        .map_err(|e| anyhow::anyhow!("cannot open {}: {e}", path.display()))?;
    // Probe the schema up front: junk bytes or someone else's SQLite file should fail with
    // one friendly line here, not deep inside the first replay query.
    let devices = store
        .devices()
        .map_err(|_| anyhow::anyhow!("{} is not a gpuviewer recording (.gpvr)", path.display()))?;
    let infos: Vec<StaticInfo> = devices.into_iter().map(static_info_from_row).collect();
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let collector = Collector::stationary(infos, Some(path.clone()));
    let mut app = app::App::viewer(collector, store, label);
    apply_ui_prefs(
        &mut app,
        &args_from_config(&config::load_default_reporting().0),
    );
    app.run()
}

/// Rebuild a `StaticInfo` from a recording's device row. Only what the file holds: limits,
/// max clocks, and driver are unknown, so they stay `None` — the gauges render absolute
/// values rather than inventing bounds the recording never carried.
fn static_info_from_row(d: DeviceRow) -> StaticInfo {
    StaticInfo {
        id: d.device_id,
        vendor: d.vendor,
        name: d.name,
        backend: "file".into(),
        mem_total_bytes: d.mem_total_bytes,
        power_limit_mw: None,
        max_sm_clock_mhz: None,
        temp_slowdown_c: None,
        driver_version: None,
        process_hint: None,
        // Recordings do not (yet) persist the per-device source caveat; absence here is
        // honest "unknown", not an assertion that the recorded source needed no label.
        source_caveat: None,
        pcie_max_gen: None,
        pcie_max_width: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpuviewer_core::{EventKind, ThrottleReasons, Vendor};
    use gpuviewer_history::{Recorder, SqliteStore};

    /// PCIe throughput is opt-in: off by default, on from the config key or the flag
    /// (the flag can only turn it on — there is no `--no-pcie-throughput`).
    #[test]
    fn pcie_throughput_is_opt_in_from_flag_or_config() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let off = parse_args(Args::default(), argv(&["--json"]).into_iter()).unwrap();
        assert!(!off.pcie_throughput);
        let on = parse_args(Args::default(), argv(&["--pcie-throughput"]).into_iter()).unwrap();
        assert!(on.pcie_throughput);
        let cfg = config::Config {
            pcie_throughput: Some(true),
            ..Default::default()
        };
        assert!(args_from_config(&cfg).pcie_throughput);
        let cfg = config::Config {
            pcie_throughput: Some(false),
            ..Default::default()
        };
        assert!(!args_from_config(&cfg).pcie_throughput);
        assert!(config_report(&cfg, None, None).contains("pcie_throughput = false"));
    }

    // ---- since/until spec parser ----

    // A fixed "now": 2026-06-07 12:00:00 local. Computed from chrono so the test is
    // timezone-independent (the spec resolves in local time, like the user types it).
    fn fixed_now() -> u64 {
        use chrono::{Local, TimeZone};
        Local
            .with_ymd_and_hms(2026, 6, 7, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis() as u64
    }

    #[test]
    fn parse_spec_relative_durations() {
        let now = fixed_now();
        assert_eq!(parse_spec("12h", now), Some(now - 12 * 3600 * 1000));
        assert_eq!(parse_spec("45m", now), Some(now - 45 * 60 * 1000));
        assert_eq!(parse_spec("7d", now), Some(now - 7 * 86_400 * 1000));
        assert_eq!(parse_spec("30s", now), Some(now - 30 * 1000));
        // Whitespace is tolerated.
        assert_eq!(parse_spec("  2h ", now), Some(now - 2 * 3600 * 1000));
    }

    #[test]
    fn parse_spec_clock_today_vs_yesterday() {
        let now = fixed_now(); // 12:00 today
                               // An earlier time today resolves to today.
        let nine = parse_spec("09:30", now).unwrap();
        assert!(nine < now);
        assert_eq!(now - nine, (2 * 3600 + 30 * 60) * 1000);
        // A later time (still in the future today) must mean yesterday.
        let twenty = parse_spec("20:00", now).unwrap();
        assert!(twenty < now, "a future clock time means yesterday");
        // 20:00 yesterday is 16h before 12:00 today.
        assert_eq!(now - twenty, 16 * 3600 * 1000);
    }

    #[test]
    fn parse_spec_rejects_garbage() {
        let now = fixed_now();
        assert_eq!(parse_spec("", now), None);
        assert_eq!(parse_spec("12x", now), None);
        assert_eq!(parse_spec("abc", now), None);
        assert_eq!(parse_spec("99:99", now), None); // out-of-range clock
        assert_eq!(parse_spec("25:00", now), None);
        assert_eq!(parse_spec("h", now), None); // no number
                                                // u64 edges: no overflow, no panic.
        assert_eq!(parse_spec("12:00", u64::MAX), None);
        assert_eq!(parse_spec("99999999999999999999d", now), None);
        assert_eq!(parse_spec("1d", 5), Some(0));
    }

    /// A Europe/Berlin-shaped zone for 2026 (CET +1, CEST +2 from 2026-03-29 01:00 UTC to
    /// 2026-10-25 01:00 UTC): spring-forward 02:00→03:00 local, fall-back 03:00→02:00.
    /// chrono-tz is not a dependency; this is the minimal `TimeZone` the clock seam needs.
    #[derive(Clone, Copy, Debug)]
    struct Berlin2026;

    impl Berlin2026 {
        const SPRING_UTC: i64 = 1_774_746_000; // 2026-03-29T01:00:00Z
        const FALL_UTC: i64 = 1_792_890_000; // 2026-10-25T01:00:00Z
        fn off(h: i32) -> chrono::FixedOffset {
            chrono::FixedOffset::east_opt(h * 3600).unwrap()
        }
        fn at_utc(secs: i64) -> chrono::FixedOffset {
            if (Self::SPRING_UTC..Self::FALL_UTC).contains(&secs) {
                Self::off(2)
            } else {
                Self::off(1)
            }
        }
    }

    impl chrono::TimeZone for Berlin2026 {
        type Offset = chrono::FixedOffset;
        fn from_offset(_: &chrono::FixedOffset) -> Self {
            Berlin2026
        }
        fn offset_from_local_date(
            &self,
            local: &chrono::NaiveDate,
        ) -> chrono::LocalResult<chrono::FixedOffset> {
            self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
        }
        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<chrono::FixedOffset> {
            let l = local.and_utc().timestamp();
            // Each candidate offset is valid iff it is the offset in force at the UTC
            // instant it maps to.
            let ok: Vec<_> = [1, 2]
                .into_iter()
                .map(Self::off)
                .filter(|o| Self::at_utc(l - o.local_minus_utc() as i64) == *o)
                .collect();
            match ok.as_slice() {
                [] => chrono::LocalResult::None,
                [one] => chrono::LocalResult::Single(*one),
                // Earlier instant = the larger offset (summer time, first pass).
                [a, b] => chrono::LocalResult::Ambiguous(*b, *a),
                _ => unreachable!(),
            }
        }
        fn offset_from_utc_date(&self, utc: &chrono::NaiveDate) -> chrono::FixedOffset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
        }
        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> chrono::FixedOffset {
            Self::at_utc(utc.and_utc().timestamp())
        }
    }

    /// Unix ms of a Berlin2026 local wall time that exists unambiguously.
    fn berlin(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
        use chrono::TimeZone;
        Berlin2026
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap()
            .timestamp_millis() as u64
    }

    /// Break-it (time): `HH:MM` on the DST weekends. The old resolver refused the
    /// fall-back hour and the spring-forward gap as "cannot parse", and its "yesterday"
    /// was 24 h back — an hour off the asked-for clock time across a transition.
    #[test]
    fn clock_spec_is_total_and_calendar_correct_across_dst() {
        let tz = Berlin2026;
        // Spring-forward day, 10:00 CEST: "23:00" is still ahead today → yesterday 23:00
        // CET (22:00Z), NOT today's 23:00 CEST − 24 h (21:00Z = 22:00 CET, an hour off).
        let now = berlin(2026, 3, 29, 10, 0);
        assert_eq!(
            clock_spec_in(&tz, 23, 0, now),
            Some(berlin(2026, 3, 28, 23, 0))
        );
        // Spring-forward day, 12:00: 02:30 never happened → the instant the gap ended
        // (03:00 CEST = 01:00Z), never a refusal.
        let now = berlin(2026, 3, 29, 12, 0);
        assert_eq!(
            clock_spec_in(&tz, 2, 30, now),
            Some(Berlin2026::SPRING_UTC as u64 * 1000)
        );
        // Fall-back day, 12:00: 02:30 happened twice → the earlier pass (00:30Z).
        let now = berlin(2026, 10, 25, 12, 0);
        assert_eq!(
            clock_spec_in(&tz, 2, 30, now),
            Some((Berlin2026::FALL_UTC as u64 - 1800) * 1000)
        );
        // Day after fall-back, 01:00: "09:00" → yesterday 09:00 CET (08:00Z).
        let now = berlin(2026, 10, 26, 1, 0);
        assert_eq!(
            clock_spec_in(&tz, 9, 0, now),
            Some(berlin(2026, 10, 25, 9, 0))
        );
    }

    // ---- report formatting against an inline-seeded store ----

    fn scratch_path() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "gpuviewer-report-test-{}-{n}.db",
            std::process::id()
        ))
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        for ext in ["-wal", "-shm"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }

    fn full_sample(
        ts_ms: u64,
        util: f32,
        throttle: Option<ThrottleReasons>,
    ) -> gpuviewer_core::DynamicSample {
        gpuviewer_core::DynamicSample {
            ts_ms,
            util_pct: Some(util),
            util_engine: None,
            mem_used_bytes: Some(8 * 1024 * 1024 * 1024),
            power_mw: Some(200_000),
            temp_c: Some(70.0),
            fan_pct: Some(50.0),
            sm_clock_mhz: Some(1800),
            mem_clock_mhz: Some(9000),
            encoder_pct: None,
            decoder_pct: None,
            throttle,
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
            ..Default::default()
        }
    }

    #[test]
    fn report_digest_has_header_summary_and_events() {
        let path = scratch_path();
        let (store, _) = SqliteStore::open(&path).unwrap();
        let dev = DeviceId("0000:01:00.0".into());
        // Seed via the real Recorder so the rollup path is exercised end to end.
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Test GPU 9000", Vendor::Nvidia, Some(24 << 30))
            .unwrap();

        let thermal = ThrottleReasons {
            thermal: true,
            ..Default::default()
        };
        // Four frames in bucket [0,10s); TWO throttled — one bucket with throttling, so a
        // summary that sums per-bucket sample counts instead of counting buckets reads 2,
        // not 1. Then a frame in the next bucket to force the completed bucket to flush.
        rec.observe(&dev, &full_sample(1_000, 40.0, Default::default()), &[]);
        rec.observe(&dev, &full_sample(2_000, 80.0, Some(thermal)), &[]);
        rec.observe(&dev, &full_sample(3_000, 45.0, Some(thermal)), &[]);
        rec.observe(&dev, &full_sample(9_000, 60.0, Default::default()), &[]);
        rec.observe(&dev, &full_sample(11_000, 5.0, Default::default()), &[]);
        rec.flush();

        rec.record_events(&[
            Event {
                ts_ms: 5_000,
                device: dev.clone(),
                kind: EventKind::ThrottleStart,
                severity: Severity::Warning,
                confidence: Confidence::Fact,
                title: "GPU0 began throttling (thermal) — clocks 2520->1815 MHz".into(),
                evidence: "throttle bits: [thermal]; 84C".into(),
            },
            Event {
                ts_ms: 6_000,
                device: dev.clone(),
                kind: EventKind::VramPressure,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: "GPU0 VRAM 90% and climbing — likely full in ~5 min".into(),
                evidence: "slope".into(),
            },
        ]);

        let text = build_report(rec.store(), 0, 20_000).unwrap();

        // Header counts both events and splits fact vs inference.
        assert!(
            text.contains("1 facts, 1 inferences"),
            "header miscounts confidence:\n{text}"
        );
        assert!(
            text.starts_with("gpuviewer report —"),
            "missing header:\n{text}"
        );
        assert!(
            text.contains("GPU0 (Test GPU 9000)"),
            "device summary missing:\n{text}"
        );
        // 1m tier folds all five frames in the minute: (40+80+45+60+5)/5 = 46 → 46%. A broken
        // average (e.g. over bucket count vs present-count, or wrong tier) would not read 46.
        assert!(text.contains("util avg 46%"), "util average wrong:\n{text}");
        assert!(
            text.contains("util avg 46% / max 80%"),
            "util max wrong:\n{text}"
        );
        // One bucket had throttling (two throttled frames within it). Summing the per-bucket
        // sample counts would read 2 — the decoy that catches a count/sum mixup.
        assert!(
            text.contains("throttle buckets 1"),
            "throttle bucket count wrong:\n{text}"
        );
        // Event rows: a fact plainly, an inference flagged [likely].
        assert!(
            text.contains("WARN  [fact]") && text.contains("began throttling (thermal)"),
            "fact event row missing/mislabeled:\n{text}"
        );
        assert!(
            text.contains("[likely]") && text.contains("likely full in"),
            "inference row must be marked [likely]:\n{text}"
        );
        // Footer mentions retention.
        assert!(
            text.contains("retention:"),
            "missing retention footer:\n{text}"
        );

        drop(rec);
        cleanup(&path);
    }

    #[test]
    fn report_empty_store_says_so() {
        let path = scratch_path();
        let (store, _) = SqliteStore::open(&path).unwrap();
        let text = build_report(&store, 0, 1_000_000).unwrap();
        assert!(
            text.contains("no recorded history in this window"),
            "empty store must say so exactly:\n{text}"
        );
        drop(store);
        cleanup(&path);
    }

    /// Seed one device with frames whose throttle state is `throttle` (each frame), then
    /// return both report renderings.
    fn report_with_throttle(throttle: Option<ThrottleReasons>) -> (String, serde_json::Value) {
        let path = scratch_path();
        let (store, _) = SqliteStore::open(&path).unwrap();
        let dev = DeviceId("0000:01:00.0".into());
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(24 << 30))
            .unwrap();
        for ts in [1_000, 2_000, 11_000, 21_000] {
            rec.observe(&dev, &full_sample(ts, 50.0, throttle), &[]);
        }
        rec.flush();
        let text = build_report(rec.store(), 0, 60_000).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&build_report_json(rec.store(), 0, 60_000).unwrap()).unwrap();
        drop(rec);
        cleanup(&path);
        (text, json)
    }

    /// A source that can never read the throttle bitmask (WDDM, Apple, NOT_SUPPORTED)
    /// must not report "throttle buckets 0" — that is an all-clear nobody observed.
    #[test]
    fn report_says_unobservable_throttle_instead_of_zero() {
        let (text, json) = report_with_throttle(None);
        assert!(
            text.contains("throttle not observable on this source"),
            "unobservable throttle must say so:\n{text}"
        );
        assert!(!text.contains("throttle buckets 0"), "{text}");
        let d = &json["devices"][0];
        assert!(d["throttle_buckets"].is_null(), "{json}");
        assert_eq!(d["throttle_observed_buckets"], 0);
    }

    /// The observed all-clear still reads as a real zero.
    #[test]
    fn report_says_zero_throttle_when_observed_clear() {
        let (text, json) = report_with_throttle(Some(ThrottleReasons::default()));
        assert!(text.contains("throttle buckets 0"), "{text}");
        let d = &json["devices"][0];
        assert_eq!(d["throttle_buckets"], 0);
        assert!(d["throttle_observed_buckets"].as_u64().unwrap() > 0);
    }
}
