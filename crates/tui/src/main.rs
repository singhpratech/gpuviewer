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
// Edition 2021 lets an `unsafe fn` body skip `unsafe {}` blocks; every unsafe operation
// must sit in its own block with a SAFETY comment (docs/architecture.md "Unsafe").
#![deny(unsafe_op_in_unsafe_fn)]

mod app;
#[cfg(test)]
mod bench;
#[cfg(target_os = "linux")]
mod capture;
mod collector;
mod doctor;
#[cfg(test)]
mod goldens;
#[cfg(test)]
mod manual;
#[cfg(any(not(target_os = "linux"), test))]
mod os_capture;
mod proc_ledger;
mod proc_view;
mod signals;
mod snapshot;
#[cfg(test)]
mod torture;
mod ui;

// The pure parsers live in the library half of this package (src/lib.rs), so the
// cargo-fuzz targets run the same code; `crate::config` etc. keep their paths.
use gpuviewer_tui::{config, setup, timespec};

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
use timespec::parse_spec;

mod subcommands;
use subcommands::*;

mod report;
use report::*;

mod ndjson;
use ndjson::*;

mod cli;
use cli::*;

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
        Some("about") => {
            let _ = raw.next();
            if let Some(extra) = raw.next() {
                anyhow::bail!("about takes no arguments (got {extra:?})");
            }
            // Version, author, license, links and every credited project — the same
            // table the window app's About box and the tray show.
            emit(&gpuviewer_ipc::about::about_text(env!("CARGO_PKG_VERSION")));
            return Ok(());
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
        // Process names are chosen by whoever started the process (another local user
        // included): never let one drive this terminal.
        emit(&gpuviewer_core::printable_text(&snapshot::run(
            args.mock,
            args.interval,
        )?));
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
        // The TUI under --no-persist still rewinds history already on disk; `--json`
        // has no replay to offer, so it never opens the file.
        replay_existing: !args.json,
    };
    // `Engine::new` with the launch warnings kept: printed now (they stay readable once
    // the alternate screen closes) and shown in the TUI's footer at startup, where the
    // alternate screen would otherwise hide that a GPU could not be opened.
    let (backends, problems) = gpuviewer_core::backends_with_problems(config.force_mock);
    let warnings: Vec<String> = problems
        .iter()
        .map(gpuviewer_core::Unmonitored::line)
        .collect();
    for w in &warnings {
        eprintln!("{w}");
    }
    let engine = Engine::with_backends(backends, config);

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

    // PCIe throughput blocks ~45 ms per NVIDIA GPU per tick: warn when that is a real share
    // of the tick, raise the cadence when it would be most of it (options.rs).
    let interval = if args.pcie_throughput {
        let nvidia = engine
            .static_infos()
            .iter()
            .filter(|i| i.backend == "nvidia")
            .count();
        let (interval, warning) =
            gpuviewer_core::options::pcie_throughput_cadence(nvidia, args.interval);
        if let Some(w) = warning {
            eprintln!("gpuviewer: {w}");
        }
        interval
    } else {
        args.interval
    };

    // Live modes only: these hold a recording whose tail and stop mark a signal must not
    // throw away (see signals.rs).
    signals::install();
    if args.json {
        run_json(engine, interval, args.once, args.backoff, &problems)
    } else {
        let collector = Collector::start(engine, interval, args.backoff);
        let mut app = app::App::new(collector);
        apply_ui_prefs(&mut app, &args);
        app.notice = app::launch_notice(&warnings);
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

#[cfg(test)]
mod tests;
