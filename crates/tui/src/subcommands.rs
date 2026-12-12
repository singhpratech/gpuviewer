//! The other subcommands: `demo` (seed simulated history), `doctor`, `export` (a `.gpvr`
//! slice) and `view` (replay a file read-only), plus the default db path they share.

use super::*;

/// The default history path for `report`/`export`, mirroring `SqliteStore::open_default`'s
/// naming so they read the same file the collector wrote. Resolved without opening
/// anything, through the store's own per-OS `default_data_dir` — ONE resolver, so the
/// subcommands can never drift from where the collector records (the cross-platform
/// design's reason for deleting the resolver this binary used to duplicate).
pub(super) fn default_history_path(mock: bool) -> Result<PathBuf> {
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
pub(super) const DEMO_SPAN_MS: u64 = 8 * 3600 * 1000;
pub(super) const DEMO_STEP_MS: u64 = 1000;

pub(super) fn run_demo(args: DemoArgs) -> Result<()> {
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
        replay_existing: false,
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
pub(super) fn seed_demo(path: &Path, from_ms: u64, to_ms: u64) -> Result<(usize, usize)> {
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

pub(super) fn run_doctor(it: impl Iterator<Item = String>) -> Result<()> {
    let mut mock = false;
    let mut json = false;
    let mut db: Option<PathBuf> = None;
    let mut capture: Option<PathBuf> = None;
    let mut it = it;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mock" => mock = true,
            "--json" => json = true,
            "--db" => db = Some(flag_path(&mut it, "--db")?),
            "--capture" => capture = Some(flag_path(&mut it, "--capture")?),
            "--help" | "-h" => {
                emit_line(&help_text());
                std::process::exit(0);
            }
            other => bail!("unknown doctor flag: {other} (see --help)"),
        }
    }
    if let Some(out) = capture {
        return run_capture(&out);
    }
    let db = db.or_else(|| default_history_path(mock).ok());
    if json {
        emit_line(&doctor::report_json(mock, db)?);
    } else {
        emit(&gpuviewer_core::printable_text(&doctor::report(mock, db)?));
    }
    Ok(())
}

/// `doctor --capture <dir>`: copy the AMD/Intel sysfs and fdinfo files into a fixture
/// tree (capture.rs) on Linux; elsewhere write what the OS's GPU interfaces answered
/// (IOReport/IOKit on macOS; DXGI, D3DKMT and PDH on Windows) in the fixture line
/// formats (os_capture.rs, `gpuviewer_core::os_capture`).
#[cfg(target_os = "linux")]
fn run_capture(out: &std::path::Path) -> Result<()> {
    let cap = crate::capture::capture(std::path::Path::new("/"), out)?;
    emit(&crate::capture::summary(out, &cap));
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn run_capture(out: &std::path::Path) -> Result<()> {
    let files = gpuviewer_core::os_capture::files();
    let summary = crate::os_capture::write(out, &files, gpuviewer_core::os_capture::source_name())?;
    emit(&summary);
    Ok(())
}

// ===========================================================================================
// export subcommand — copy a window of history into a standalone, shareable .gpvr file.
// ===========================================================================================

pub(super) fn run_export(args: ExportArgs) -> Result<()> {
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

pub(super) fn run_view(path: PathBuf) -> Result<()> {
    if !path.exists() {
        bail!(
            "no such file: {} — export one with `gpuviewer export incident.gpvr`",
            path.display()
        );
    }
    // SQLite reads a directory as "disk I/O error" and blocks forever on a FIFO's first
    // read — name the actual mistake instead (the store refuses these too).
    if path.is_dir() {
        bail!(
            "{} is a directory, not a gpuviewer recording (.gpvr)",
            path.display()
        );
    }
    if !path.is_file() {
        bail!(
            "{} is not a regular file (a pipe, socket or device), not a gpuviewer recording (.gpvr)",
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
pub(super) fn static_info_from_row(d: DeviceRow) -> StaticInfo {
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
        limits: Default::default(),
    }
}
