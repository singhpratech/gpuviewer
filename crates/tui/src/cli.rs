//! Command-line parsing: the flags (`flag_value`/`flag_path` refuse a missing, empty or
//! `--`-shaped value), each subcommand's arguments, `--help`, and stdout emission that
//! treats a closed pipe as a clean end.

use super::*;

pub(super) struct Args {
    pub(super) json: bool,
    pub(super) once: bool,
    pub(super) mock: bool,
    pub(super) interval: Duration,
    /// Adaptive idle backoff on (default); `--no-backoff` turns it off.
    pub(super) backoff: bool,
    /// Opt-in NVML PCIe throughput (`--pcie-throughput` / `pcie_throughput = true`):
    /// each read blocks ~20 ms per direction per NVIDIA GPU, so it is off by default.
    pub(super) pcie_throughput: bool,
    /// Persistence on (default); `--no-persist` turns recording off — replay still reads
    /// history already on disk, read-only.
    pub(super) persist: bool,
    /// Override history database path (else the per-OS default).
    pub(super) db: Option<PathBuf>,
    /// `--on-event 'CMD'`: shell command fired for every emitted event.
    pub(super) on_event: Option<String>,
    /// Mouse capture in the TUI (default on; `--no-mouse` / config `mouse = false`).
    pub(super) mouse: bool,
    /// Resolved color mode (`--color`, else config, else auto).
    pub(super) color: config::ColorMode,
    /// Initial chart style / story filter (config only).
    pub(super) chart_style: Option<app::ChartStyle>,
    pub(super) story_filter: Option<app::StoryFilter>,
    /// Process columns / chart panels from the setup screen's keys (config only).
    pub(super) process_columns: Option<Vec<(setup::ProcCol, bool)>>,
    pub(super) chart_panels: Option<Vec<(app::ChartPanel, bool)>>,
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

pub(super) const DEFAULT_INTERVAL_MS: u64 = 1000;

/// Seed the flag defaults from the config file; flags parsed afterwards override.
pub(super) fn args_from_config(cfg: &config::Config) -> Args {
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
pub(super) struct ReportArgs {
    pub(super) since: Option<String>,
    pub(super) until: Option<String>,
    pub(super) db: Option<PathBuf>,
    pub(super) mock: bool,
    /// One JSON object instead of the text digest (`report --json`).
    pub(super) json: bool,
}

/// Per-OS default location of the history database — the HELP-text mirror of
/// `gpuviewer_history::store::default_data_dir` (the single resolver). The help must tell
/// each OS's users the truth about where history actually lands, not the Linux story.
#[cfg(target_os = "windows")]
pub(super) const DB_DEFAULT_HELP: &str = "%LOCALAPPDATA%\\gpuviewer\\history.db";
#[cfg(target_os = "macos")]
pub(super) const DB_DEFAULT_HELP: &str = "~/Library/Application Support/gpuviewer/history.db";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(super) const DB_DEFAULT_HELP: &str = "$XDG_DATA_HOME/gpuviewer/history.db";

/// Per-OS config file location — the HELP-text mirror of `config::config_dir_from`.
#[cfg(target_os = "windows")]
pub(super) const CONFIG_DEFAULT_HELP: &str = "%APPDATA%\\gpuviewer\\config.toml";
#[cfg(target_os = "macos")]
pub(super) const CONFIG_DEFAULT_HELP: &str = "~/Library/Application Support/gpuviewer/config.toml";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(super) const CONFIG_DEFAULT_HELP: &str =
    "$XDG_CONFIG_HOME/gpuviewer/config.toml (else ~/.config/...)";

/// How `--on-event` dispatches on this OS, with an example in this OS's variable syntax.
/// The hook runs through the native shell (`collector::EventSink`), so on Windows the
/// help shows `cmd /C` + `%VAR%` — a `sh` incantation may not exist there at all.
#[cfg(windows)]
pub(super) const ON_EVENT_SHELL_HELP: &str = "cmd /C";
// NOT `%GPV_EVENT_TITLE%`: cmd expands a %VAR% into the command line before parsing it,
// so text from a process name could chain commands. The values are stripped of cmd
// metacharacters anyway (`collector::cmd_safe`); the example reads the variable inside
// PowerShell, where it is never re-parsed as code.
#[cfg(windows)]
pub(super) const ON_EVENT_EXAMPLE_HELP: &str = "--on-event \"powershell -NoProfile -Command curl.exe -s -d $env:GPV_EVENT_TITLE ntfy.sh/mytopic\"";
#[cfg(not(windows))]
pub(super) const ON_EVENT_SHELL_HELP: &str = "sh -c";
#[cfg(not(windows))]
pub(super) const ON_EVENT_EXAMPLE_HELP: &str =
    "--on-event 'curl -s -d \"$GPV_EVENT_TITLE\" ntfy.sh/mytopic'";

/// The `--help` text. A function (not a const) only because the per-OS fragments above
/// are interpolated; the wording is otherwise fixed.
pub(super) fn help_text() -> String {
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
      gpuviewer doctor [--db <path>] [--mock] [--json] [--capture <dir>]\n  \
      gpuviewer config\n  \
      gpuviewer about     version, license, and credit to every open-source project used\n\n\
    LIVE OPTIONS:\n  \
      --json          stream one NDJSON frame per tick to stdout\n  \
      --once          with --json: print a single frame and exit. Without --json: print a\n                  \
                      plain-text snapshot (per GPU: util, VRAM, temp, power/limit, clocks,\n                  \
                      throttle state, processes; then host CPU/RAM) from a two-tick probe,\n                  \
                      and exit. The snapshot records nothing; \"—\" marks an unavailable metric\n  \
      --mock          use ONLY the simulated GPUs (deterministic; also the fallback when no\n                  \
                      GPU is found). Records to a SEPARATE history-mock.db, never real history\n  \
      --interval <ms> sampling interval, default 1000, minimum 100\n  \
      --no-backoff    disable the adaptive idle cadence (after a minute idle, GPUs are\n                  \
                      normally read 5x less often, at most 10 s apart, to cut wakeups)\n  \
      --pcie-throughput  sample NVIDIA PCIe TX/RX throughput (off by default: NVML blocks\n                  \
                      ~20 ms per direction per GPU per tick to measure it)\n  \
      --no-persist    do not record history (replay still reads what is already recorded)\n  \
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
    Records nothing; paste it into bug reports. --json prints one JSON object instead.\n    \
    --capture <dir> writes what the GPU interfaces answered into <dir>, for a test\n    \
    fixture: Linux copies the AMD/Intel sysfs, hwmon, gpu_metrics and DRM fdinfo files;\n    \
    macOS writes the IOReport channels, PerformanceStatistics and DVFS table; Windows the\n    \
    DXGI/D3DKMT adapters and one PDH collection. Pids renumbered\n\n\
    view — replay a .gpvr file read-only: no backends, no recording, no live mode.\n    \
    q quits; ←→ or a/d scrub (A/D pages, g/G ends); Tab hands ↑↓ to the story, where\n    \
    enter jumps to the selected event\n\n\
    about — print the version, author, license, links and the credits: every open-source\n    \
    project gpuviewer is built on, with its license\n\n\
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
pub(super) fn emit(text: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .is_ok()
}

/// [`emit`] with a trailing newline — one NDJSON line, one summary line.
pub(super) fn emit_line(text: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").and_then(|()| out.flush()).is_ok()
}

/// The value after a value-taking `flag`. Refuses a missing value AND the next flag
/// swallowed as the value: `--db --json` used to record history into a file named
/// "--json" in the working directory, and `--on-event --json` set the hook to "--json"
/// while dropping the stream. A value that really starts with `--` is still reachable
/// (`./--name` for a path).
pub(super) fn flag_value(
    it: &mut impl Iterator<Item = String>,
    flag: &str,
    need: &str,
) -> Result<String> {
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
pub(super) fn flag_path(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<PathBuf> {
    let v = flag_value(it, flag, "a path")?;
    if v.is_empty() {
        bail!("{flag} needs a path (got an empty one)");
    }
    Ok(PathBuf::from(v))
}

pub(super) fn parse_args(mut args: Args, it: impl Iterator<Item = String>) -> Result<Args> {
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
pub(super) fn parse_report_args(mut it: impl Iterator<Item = String>) -> Result<ReportArgs> {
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
pub(super) struct DemoArgs {
    /// Build the database and print the summary, then exit — CI and smoke scripts need the
    /// seeding without the TUI (which wants a tty).
    pub(super) seed_only: bool,
}

pub(super) fn parse_demo_args(it: impl Iterator<Item = String>) -> Result<DemoArgs> {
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
pub(super) struct ExportArgs {
    pub(super) since: Option<String>,
    /// Window end; default now. "Send me last night's incident" should not drag in
    /// everything recorded since.
    pub(super) until: Option<String>,
    /// Keep process command lines in the shareable file (dropped by default).
    pub(super) keep_cmdline: bool,
    pub(super) db: Option<PathBuf>,
    pub(super) mock: bool,
    /// The output `.gpvr` path (positional).
    pub(super) out: PathBuf,
}

pub(super) fn parse_export_args(mut it: impl Iterator<Item = String>) -> Result<ExportArgs> {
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
pub(super) fn parse_view_args(it: impl Iterator<Item = String>) -> Result<PathBuf> {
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
