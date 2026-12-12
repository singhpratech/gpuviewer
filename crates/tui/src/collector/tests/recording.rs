//! Recording: the stop mark on a failing disk, the background writer, history
//! reset, session marks and the engine-side data-source claim.

use super::faults::{cleanup_db, flaky_engine, flaky_engine_persisting, scratch_db};
use super::*;

// ---- the stop mark on a failing disk ----

/// The stop mark used to be composed BEFORE the tail flush and always claimed "the
/// partial rollup tail was flushed" — on a full disk that very flush then failed. It
/// is now composed after the flush and states what actually happened.
#[test]
fn stop_mark_admits_a_tail_that_could_not_be_written() {
    let path = scratch_db();
    let mut engine = flaky_engine_persisting(&path);
    let TickOutcome::Frame(_) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    engine
        .recorder
        .as_ref()
        .unwrap()
        .with_store(|s| s.set_query_only(true).unwrap())
        .expect("the writer thread runs");
    let stop = engine
        .finish()
        .expect("a recording session ends with a mark");
    assert!(
        stop.evidence.contains("could not be written")
            && !stop.evidence.contains("tail was flushed"),
        "{}",
        stop.evidence
    );

    // Control: a healthy disk still says the tail was flushed.
    let path2 = scratch_db();
    let mut healthy = flaky_engine_persisting(&path2);
    let TickOutcome::Frame(_) = healthy.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let stop = healthy.finish().unwrap();
    assert!(
        stop.evidence.contains("tail was flushed"),
        "{}",
        stop.evidence
    );
}

// ---- the background writer (SQLite off the collection thread) ----

/// A disk that cannot keep up must never stall collection: with the writer thread
/// parked, every tick still returns promptly, the bounded queue sheds the oldest
/// process rows, and the shed is narrated through the tick as a `recording_degraded`
/// fact — then the drained queue closes the episode with its totals. Before the
/// writer thread existed, every store write ran inside `tick()` itself.
#[test]
fn a_stalled_history_writer_never_stalls_a_tick_and_the_shed_is_narrated() {
    let path = scratch_db();
    let mut engine = flaky_engine_persisting(&path);
    let rec = engine.recorder.as_ref().unwrap();
    rec.set_limits(gpuviewer_history::WriterLimits {
        max_pending_process_rows: 2,
        max_pending_writes: 10_000,
    });
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (parked_tx, parked_rx) = std::sync::mpsc::channel::<()>();
    rec.run_on_writer(move |_| {
        let _ = parked_tx.send(());
        let _ = release_rx.recv();
    });
    parked_rx.recv().unwrap();

    // Each flaky tick lands in its own 10s bucket with one process: 8 ticks complete
    // 7 process batches against a 2-row bound while nothing is written.
    let mut degraded = Vec::new();
    for _ in 0..8 {
        let t0 = Instant::now();
        let TickOutcome::Frame(f) = engine.tick_guarded() else {
            panic!("scripted to never fail");
        };
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "a tick waited on the stalled writer"
        );
        degraded.extend(
            f.events
                .into_iter()
                .filter(|e| e.kind == EventKind::RecordingDegraded),
        );
    }
    assert_eq!(
        degraded.len(),
        1,
        "one edge per shedding episode: {degraded:?}"
    );
    assert_eq!(degraded[0].severity, Severity::Warning);
    assert_eq!(degraded[0].confidence, Confidence::Fact);
    assert!(
        degraded[0].title.contains("fell behind"),
        "{}",
        degraded[0].title
    );

    drop(release_tx);
    assert!(engine
        .recorder
        .as_ref()
        .unwrap()
        .sync(Duration::from_secs(10)));
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let caught_up: Vec<&Event> = f
        .events
        .iter()
        .filter(|e| e.kind == EventKind::RecordingDegraded)
        .collect();
    assert_eq!(caught_up.len(), 1, "{:?}", f.events);
    assert!(
        caught_up[0].title.contains("caught up") && caught_up[0].title.contains('5'),
        "the episode's total is stated: {}",
        caught_up[0].title
    );
    let stop = engine.finish().unwrap();
    assert!(
        stop.evidence.contains("tail was flushed"),
        "{}",
        stop.evidence
    );
    drop(engine);
    cleanup_db(&path);
}

// ---- history reset (corrupt-db quarantine narration) ----

/// The recorder narrating its own amnesia: a corrupt history file is quarantined at
/// open and the store starts fresh — the collector must say so as a one-shot
/// `HistoryReset` WARNING fact riding the FIRST tick (before the session's start
/// mark), and the fresh store must work normally underneath it. Without the
/// narration, the vanished history would masquerade as the GPU having no past.
#[test]
fn corrupt_history_file_narrates_history_reset_on_the_first_tick() {
    const GARBAGE: &[u8] = b"definitely not a sqlite database";
    let path = scratch_db();
    std::fs::write(&path, GARBAGE).unwrap();

    let mut engine = flaky_engine(Some(path.clone()), |_| false);
    let TickOutcome::Frame(first) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let resets: Vec<usize> = first
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == EventKind::HistoryReset)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        resets.len(),
        1,
        "the quarantine must be narrated exactly once"
    );
    let e = &first.events[resets[0]];
    assert_eq!(
        e.severity,
        Severity::Warning,
        "lost history is a warning, not routine lifecycle"
    );
    assert_eq!(
        e.confidence,
        Confidence::Fact,
        "the quarantine happened — observed, not inferred"
    );
    assert_eq!(
        e.device.0, "flaky:0",
        "anchored to the first device like every collector-scoped fact"
    );
    assert!(
        e.title.contains("corrupt") && e.title.contains("started fresh"),
        "title must state the loss and the recovery: {}",
        e.title
    );
    assert!(
        e.evidence.contains(".corrupt-"),
        "evidence must point at the preserved quarantine file: {}",
        e.evidence
    );
    assert!(
        e.evidence.contains("fresh database"),
        "evidence must state a fresh database was created: {}",
        e.evidence
    );
    let start_pos = first
        .events
        .iter()
        .position(|ev| ev.kind == EventKind::RecordingStarted)
        .expect("the session's start mark rides the first frame too");
    assert!(
        resets[0] < start_pos,
        "the reset narrates before this session's start mark — the amnesia \
             predates the session"
    );

    // One-shot: the second tick must not repeat it.
    let TickOutcome::Frame(second) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        second
            .events
            .iter()
            .all(|e| e.kind != EventKind::HistoryReset),
        "the reset is narrated once, on the first tick only"
    );
    drop(engine); // Drop flushes the recording tail.

    // Downstream coherence: the fresh database is real and working — the narration
    // itself persisted into it (so replay and `report` see the reset), the start
    // mark landed, and the devices registered.
    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == EventKind::HistoryReset)
            .count(),
        1,
        "the reset fact survives into replay and report"
    );
    assert!(
        events.iter().any(|e| e.kind == EventKind::RecordingStarted),
        "the fresh store carries this session's start mark"
    );
    assert!(
        !store.devices().unwrap().is_empty(),
        "the fresh store registered the devices"
    );
    drop(store);

    // The corrupt original was preserved (renamed aside, never deleted) — find it,
    // verify the bytes survived, and clean it up with the db.
    let dir = path.parent().unwrap();
    let prefix = format!("{}.corrupt-", path.file_name().unwrap().to_string_lossy());
    let quarantined: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|d| d.ok())
        .map(|d| d.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    assert!(
        !quarantined.is_empty(),
        "the corrupt file must be preserved for manual recovery, not deleted"
    );
    assert_eq!(
        std::fs::read(&quarantined[0]).unwrap(),
        GARBAGE,
        "preservation means the original bytes survive untouched"
    );
    for q in quarantined {
        let _ = std::fs::remove_file(q);
    }
    cleanup_db(&path);
}

// ---- session boundaries (recording_started / recording_stopped) ----

/// The new kinds' wire tokens must match the spec/schema/suite spelling exactly —
/// pinned here like the device-lifecycle tokens, since the conformance suite covers
/// the mock run's shape, not every spelling source.
#[test]
fn session_boundary_kinds_use_documented_wire_tokens() {
    assert_eq!(env_token(EventKind::RecordingStarted), "recording_started");
    assert_eq!(env_token(EventKind::RecordingStopped), "recording_stopped");
}

/// The audit's recording-visibility hole, closed end to end: one Engine
/// create→tick→finish cycle lands exactly one start mark (with auditable evidence:
/// version, interval, backends, device count, db name) and exactly one stop mark
/// (duration + frames folded) — and `finish` stays idempotent across the Drop that
/// follows it. A second, clean session must then start WITHOUT indicting its
/// predecessor.
#[test]
fn session_start_and_stop_marks_land_in_the_store() {
    let path = scratch_db();
    let mut engine = flaky_engine(Some(path.clone()), |_| false);
    for _ in 0..3 {
        assert!(matches!(engine.tick_guarded(), TickOutcome::Frame(_)));
    }
    assert!(
        engine.finish().is_some(),
        "finish must return the stop mark it wrote"
    );
    drop(engine); // Drop calls finish again — the mark must not double.

    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    let starts: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::RecordingStarted)
        .collect();
    let stops: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == EventKind::RecordingStopped)
        .collect();
    assert_eq!(
        starts.len(),
        1,
        "exactly one start mark (the first tick's re-insert is deduped)"
    );
    assert_eq!(
        stops.len(),
        1,
        "exactly one stop mark (finish is idempotent across Drop)"
    );

    let start = starts[0];
    assert_eq!(start.severity, Severity::Info);
    assert_eq!(start.confidence, Confidence::Fact);
    assert_eq!(start.device.0, "flaky:0", "anchored like CollectorStall");
    assert!(
        start.title.contains("recording started"),
        "title: {}",
        start.title
    );
    assert!(
        !start.title.contains("without a stop mark"),
        "a fresh database has no predecessor to indict: {}",
        start.title
    );
    assert!(
        start.evidence.contains(env!("CARGO_PKG_VERSION")),
        "evidence must carry the binary version: {}",
        start.evidence
    );
    assert!(
        start.evidence.contains("interval 1.0s"),
        "evidence must carry the tick interval: {}",
        start.evidence
    );
    assert!(
        start.evidence.contains("flaky (1 device)"),
        "evidence must carry backend names and device count: {}",
        start.evidence
    );
    let db_name = path.file_name().unwrap().to_str().unwrap();
    assert!(
        start.evidence.contains(db_name),
        "evidence must carry the db basename: {}",
        start.evidence
    );

    let stop = stops[0];
    assert_eq!(stop.severity, Severity::Info);
    assert_eq!(stop.confidence, Confidence::Fact);
    assert_eq!(stop.device.0, "flaky:0");
    assert!(
        stop.title.contains("recording stopped"),
        "title: {}",
        stop.title
    );
    assert!(
        stop.evidence.contains("3 frames folded"),
        "evidence must count the session's frames: {}",
        stop.evidence
    );
    assert!(stop.ts_ms >= start.ts_ms, "the stop mark follows the start");
    drop(store);

    // A clean predecessor: the next session must start plainly. (The 2ms separator
    // is not a race wait — it only guarantees the two start marks land on distinct
    // millisecond timestamps, so the dedupe index cannot collapse them.)
    std::thread::sleep(Duration::from_millis(2));
    drop(flaky_engine_persisting(&path));
    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    let second_start = events
        .iter()
        .filter(|e| e.kind == EventKind::RecordingStarted)
        .max_by_key(|e| e.ts_ms)
        .unwrap();
    assert!(
        !second_start.title.contains("without a stop mark"),
        "a cleanly-stopped predecessor must not be narrated as a crash: {}",
        second_start.title
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == EventKind::RecordingStopped)
            .count(),
        2,
        "both sessions wrote their stop marks"
    );
    cleanup_db(&path);
}

/// The unclean-shutdown asymmetry: a session that died without its stop mark
/// (SIGKILL, OOM kill, power loss — simulated by inserting a dangling start mark)
/// is narrated by the NEXT session's start event, title and evidence both, because
/// the dead session by definition could not narrate itself.
#[test]
fn unclean_shutdown_is_narrated_by_the_next_start() {
    let path = scratch_db();
    {
        // Simulate the kill: the previous session's start mark exists, its stop
        // mark never landed. (The store handle drops here, releasing the lock.)
        let (mut store, _) = SqliteStore::open(&path).unwrap();
        store
            .insert_events(&[Event {
                ts_ms: 1_000,
                device: DeviceId("flaky:0".into()),
                kind: EventKind::RecordingStarted,
                severity: Severity::Info,
                confidence: Confidence::Fact,
                title: "recording started — gpuviewer (previous session)".into(),
                evidence: "test fixture".into(),
            }])
            .unwrap();
    }

    drop(flaky_engine_persisting(&path));

    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    let new_start = events
        .iter()
        .filter(|e| e.kind == EventKind::RecordingStarted)
        .max_by_key(|e| e.ts_ms)
        .expect("the new session must write its own start mark");
    assert!(new_start.ts_ms > 1_000, "must be the NEW session's mark");
    assert_eq!(
        new_start.confidence,
        Confidence::Fact,
        "the missing stop mark is observed, not inferred"
    );
    assert!(
        new_start
            .title
            .contains("previous session ended without a stop mark"),
        "the title must narrate the unclean predecessor: {}",
        new_start.title
    );
    assert!(
        new_start.title.contains("crash, kill, or power loss"),
        "the title names the possible causes without asserting one: {}",
        new_start.title
    );
    assert!(
        new_start.evidence.contains("gap size is unknowable"),
        "the evidence must state the gap cannot be sized: {}",
        new_start.evidence
    );
    cleanup_db(&path);
}

/// Stream visibility: the start mark rides the FIRST tick's frame (that is how the
/// `--json` stream, `--on-event`, and the story feed see it) and never repeats; a
/// live-only session (no recorder) has no boundary marks at all — the marks describe
/// the recording, and there is none.
#[test]
fn start_mark_rides_the_first_frame_only() {
    let path = scratch_db();
    let mut engine = flaky_engine(Some(path.clone()), |_| false);
    let TickOutcome::Frame(first) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert_eq!(
        first
            .events
            .iter()
            .filter(|e| e.kind == EventKind::RecordingStarted)
            .count(),
        1,
        "the start mark must ride the first frame"
    );
    let TickOutcome::Frame(second) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        second
            .events
            .iter()
            .all(|e| e.kind != EventKind::RecordingStarted),
        "the start mark must not repeat"
    );
    drop(engine);
    cleanup_db(&path);

    let mut live_only = flaky_engine(None, |_| false);
    let TickOutcome::Frame(frame) = live_only.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        frame.events.iter().all(|e| {
            e.kind != EventKind::RecordingStarted && e.kind != EventKind::RecordingStopped
        }),
        "a live-only session records nothing, so it must not claim a recording began"
    );
    assert!(
        live_only.finish().is_none(),
        "no recorder, no stop mark to write"
    );
}

/// The TUI quit path: `Collector::shutdown` stops the thread cooperatively, which
/// drops the engine and writes the stop mark — a quit must read as a clean session
/// end, never as a crash, to the next session.
#[test]
fn collector_shutdown_writes_the_stop_mark() {
    let path = scratch_db();
    let engine = flaky_engine(Some(path.clone()), |_| false);
    let mut collector = Collector::start(engine, Duration::from_millis(5), false);

    // Bounded wait for at least one folded frame, so the session resembles a real one.
    let mut ticked = false;
    for _ in 0..1000 {
        if collector.shared.lock().unwrap().tick_seq > 0 {
            ticked = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(ticked, "the collector must tick before the shutdown");

    collector.shutdown();

    // The mark lands when the engine drops. `shutdown` waits boundedly; poll the
    // store rather than assume the join won the race (a wedged thread writes the
    // mark whenever it finally exits).
    let mut found = false;
    for _ in 0..1000 {
        let store = SqliteStore::open_readonly(&path).unwrap();
        let events = store.events_between(0, now_ms() + 60_000).unwrap();
        if events.iter().any(|e| e.kind == EventKind::RecordingStopped) {
            found = true;
            break;
        }
        drop(store);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        found,
        "a TUI-style quit must write the recording_stopped mark"
    );
    cleanup_db(&path);
}

// ---- engine-side data-source claim (the mock-fallback --db hole) ----

/// The narrow no-GPU→mock-fallback case: the engine opens the store knowing its
/// backends are mock, so a real-stamped --db is refused AT THE OPEN — zero writes,
/// including the device-identity upserts that used to leak before main.rs's
/// post-construction check could refuse.
#[test]
fn mock_fallback_engine_refuses_a_real_stamped_db_with_zero_writes() {
    // Stamp the real db at a SEED path and copy it into place, so the engine's open
    // is the first acquisition of `path`'s instance lock. Stamping in place (the old
    // shape) held that lock and released it on drop — and a `Command::spawn` racing
    // on another test thread inherits a held flock fd until its exec closes it
    // (CLOEXEC). macOS's slower spawn widened that window enough for the engine's
    // open to see `Locked` on the macos-15 leg: it then took the lock-LOSER path
    // (records nothing, keeps the holder's path for replay) and the test read
    // `db_path().is_some()` as "holds a recorder". A never-held lock cannot have
    // been inherited, so the mismatch refusal is now the only possible outcome.
    let seed = scratch_db();
    drop(SqliteStore::open_recording(&seed, DataSource::Real).unwrap());
    let path = scratch_db();
    std::fs::copy(&seed, &path).unwrap();
    cleanup_db(&seed);
    assert_eq!(
        SqliteStore::open_readonly(&path)
            .unwrap()
            .data_source()
            .unwrap(),
        Some(DataSource::Real),
        "precondition: the copy carries the real stamp"
    );

    let engine = Engine::with_backends(
        vec![Box::new(gpuviewer_core::mock::MockBackend::new())],
        EngineConfig {
            persist: true,
            db_path: Some(path.clone()),
            ..Default::default()
        },
    );
    assert!(engine.mock_in_use(), "precondition: the fallback shape");
    assert!(
        !engine.is_recording(),
        "the engine must not hold a recorder on a mismatched database"
    );
    assert!(
        engine.db_path().is_none() && engine.recorded_by().is_none(),
        "a mismatch is a refusal, not a lock loss: no replay path, no holder label"
    );
    drop(engine);

    let store = SqliteStore::open_readonly(&path).unwrap();
    assert_eq!(
        store.data_source().unwrap(),
        Some(DataSource::Real),
        "the stamp survives untouched"
    );
    assert!(
        store.devices().unwrap().is_empty(),
        "ZERO writes — not even device-identity rows may leak"
    );
    assert!(
        store
            .events_between(0, now_ms() + 60_000)
            .unwrap()
            .is_empty(),
        "no events either — including session marks"
    );
    cleanup_db(&path);
}

/// A lock loser records nothing but keeps replay: its db_path names the holder's file,
/// so a TUI opened beside a background recorder (`gpuviewer-tray`, a `--json`
/// service) can still rewind — read-only, never as a second writer. The explicit
/// `replay_db_path` (main.rs's --db preflight already lost the lock) lands the same way.
#[test]
fn lock_loser_records_nothing_but_replay_reads_the_holders_file() {
    let path = scratch_db();
    let mock =
        || -> Vec<Box<dyn GpuBackend>> { vec![Box::new(gpuviewer_core::mock::MockBackend::new())] };
    let recording = || EngineConfig {
        persist: true,
        db_path: Some(path.clone()),
        ..Default::default()
    };
    let mut holder = Engine::with_backends(mock(), recording());
    assert!(
        holder.recorder.is_some(),
        "precondition: the first one records"
    );
    holder.tick();

    let loser = Engine::with_backends(mock(), recording());
    assert!(loser.recorder.is_none(), "the lock loser must never write");
    assert!(
        !loser.is_recording(),
        "a lock loser is never reported as holding a recorder"
    );
    assert_eq!(loser.db_path(), Some(path.clone()));
    assert!(SqliteStore::open_readonly(loser.db_path().unwrap()).is_ok());

    let preflighted = Engine::with_backends(
        mock(),
        EngineConfig {
            persist: false,
            replay_db_path: Some(path.clone()),
            ..Default::default()
        },
    );
    assert!(preflighted.recorder.is_none());
    assert_eq!(preflighted.db_path(), Some(path.clone()));
    drop((loser, preflighted, holder));

    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    let count = |k: EventKind| events.iter().filter(|e| e.kind == k).count();
    assert_eq!(
        count(EventKind::RecordingStarted),
        1,
        "only the holder's session"
    );
    assert_eq!(
        count(EventKind::RecordingStopped),
        1,
        "only the holder's stop mark"
    );
    drop(store);
    cleanup_db(&path);
}

/// Cycle-3 grading (row 7): `--no-persist` disabled replay and the timeline of history
/// that ALREADY existed ("replay needs persistence"), while a lock loser replays the
/// holder's file. A non-recording TUI session now reads the existing file read-only —
/// writing nothing, not even a session mark — and only a file holding its own kind of
/// data (a mock session never replays real history under "(mock data)"); a missing
/// file stays missing (never created) and the `--json` default never opens one.
#[test]
fn no_persist_replays_existing_history_read_only_and_never_writes() {
    let path = scratch_db();
    let mock =
        || -> Vec<Box<dyn GpuBackend>> { vec![Box::new(gpuviewer_core::mock::MockBackend::new())] };
    let mut rec = Engine::with_backends(
        mock(),
        EngineConfig {
            persist: true,
            db_path: Some(path.clone()),
            ..Default::default()
        },
    );
    rec.tick();
    drop(rec);
    let marks = |p: &PathBuf| {
        SqliteStore::open_readonly(p)
            .unwrap()
            .events_between(0, now_ms() + 60_000)
            .unwrap()
            .len()
    };
    let before = marks(&path);

    let reader = |db: Option<PathBuf>, replay_existing: bool| {
        Engine::with_backends(
            mock(),
            EngineConfig {
                persist: false,
                db_path: db,
                replay_existing,
                ..Default::default()
            },
        )
    };
    let mut r = reader(Some(path.clone()), true);
    assert_eq!(r.db_path(), Some(path.clone()), "replay reads the file");
    assert!(!r.is_recording());
    r.tick();
    drop(r);
    assert_eq!(
        marks(&path),
        before,
        "a --no-persist session writes nothing"
    );

    // `--json` (replay_existing off) never opens it.
    assert_eq!(reader(Some(path.clone()), false).db_path(), None);

    // A real-stamped file is not this mock session's history.
    let real = scratch_db();
    drop(SqliteStore::open_recording(&real, DataSource::Real).unwrap());
    assert_eq!(reader(Some(real.clone()), true).db_path(), None);

    // A missing file is not created.
    let missing = scratch_db();
    assert_eq!(reader(Some(missing.clone()), true).db_path(), None);
    assert!(!missing.exists(), "a reader never creates a database");
    cleanup_db(&path);
    cleanup_db(&real);
}

/// The engine stamps a fresh --db with what the backends ACTUALLY are, not what the
/// flags said: mock backends claim mock, real (non-mock) backends claim real.
#[test]
fn engine_stamps_a_fresh_db_with_the_backends_actual_source() {
    let path = scratch_db();
    let engine = Engine::with_backends(
        vec![Box::new(gpuviewer_core::mock::MockBackend::new())],
        EngineConfig {
            persist: true,
            db_path: Some(path.clone()),
            ..Default::default()
        },
    );
    assert!(engine.db_path().is_some());
    drop(engine);
    let store = SqliteStore::open_readonly(&path).unwrap();
    assert_eq!(store.data_source().unwrap(), Some(DataSource::Mock));
    drop(store);
    cleanup_db(&path);

    let path = scratch_db();
    drop(flaky_engine(Some(path.clone()), |_| false));
    let store = SqliteStore::open_readonly(&path).unwrap();
    assert_eq!(
        store.data_source().unwrap(),
        Some(DataSource::Real),
        "a non-mock backend set claims real"
    );
    drop(store);
    cleanup_db(&path);
}
