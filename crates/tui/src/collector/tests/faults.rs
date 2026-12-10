//! The panic firewall (tick_guarded) and device lost/returned narration.

use super::*;

// ---- panic firewall (tick_guarded) ----

/// A backend whose `refresh_dynamic` panics on scripted tick indices — the audit's
/// "tick-panic frozen-UI hole" made flesh: the code path least exercised by the
/// mock-based suite is a backend decoder edge case blowing up mid-tick.
struct PanickyBackend<F: Fn(u32) -> bool + Send> {
    tick: u32,
    panics: F,
}

impl<F: Fn(u32) -> bool + Send> GpuBackend for PanickyBackend<F> {
    fn name(&self) -> &'static str {
        "panicky"
    }
    fn devices(&mut self) -> Vec<DeviceId> {
        vec![DeviceId("panic:0".into())]
    }
    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Unknown,
            name: "Panicky GPU".into(),
            backend: "panicky".into(),
            mem_total_bytes: Some(8 << 30),
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        })
    }
    fn refresh_dynamic(&mut self, _dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let t = self.tick;
        self.tick += 1;
        if (self.panics)(t) {
            panic!("decoder choked on tick {t}");
        }
        Ok(sample(Some(50.0)))
    }
    fn refresh_processes(&mut self, _dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        Ok(Vec::new())
    }
}

/// An engine over a [`PanickyBackend`] with the given panic script, persisting to
/// `db` when given (otherwise live-only).
fn panicky_engine(db: Option<PathBuf>, panics: impl Fn(u32) -> bool + Send + 'static) -> Engine {
    Engine::with_backends(
        vec![Box::new(PanickyBackend { tick: 0, panics })],
        EngineConfig {
            persist: db.is_some(),
            db_path: db,
            ..Default::default()
        },
    )
}

pub(super) fn scratch_db() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "gpuviewer-panic-test-{}-{n}.db",
        std::process::id()
    ))
}

pub(super) fn cleanup_db(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    for ext in ["-wal", "-shm", ".lock"] {
        let mut p = path.as_os_str().to_os_string();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
}

/// Design (b)'s documented behavior for ONE transient panic: the tick is dropped and
/// narrated as a `CollectorStall` FACT carrying the payload, and the very next clean
/// tick collects normally — one decoder edge case must not end the flight recording.
#[test]
fn transient_tick_panic_narrates_and_collection_resumes() {
    let mut engine = panicky_engine(None, |t| t == 0);

    let TickOutcome::Panicked {
        event,
        summary,
        fatal,
    } = engine.tick_guarded()
    else {
        panic!("the scripted first tick must panic");
    };
    assert!(!fatal, "one panic is weather, not death");
    assert_eq!(event.kind, EventKind::CollectorStall);
    assert_eq!(event.confidence, Confidence::Fact);
    assert_eq!(event.severity, Severity::Warning);
    assert!(
        summary.contains("decoder choked on tick 0"),
        "the panic payload must survive into the summary: {summary}"
    );
    assert!(
        event.evidence.contains("decoder choked on tick 0"),
        "the payload must reach the event evidence: {}",
        event.evidence
    );
    assert!(
        event.evidence.contains("RUST_BACKTRACE"),
        "the evidence must carry the backtrace hint: {}",
        event.evidence
    );

    let TickOutcome::Frame(frame) = engine.tick_guarded() else {
        panic!("the next tick is clean and must produce a frame");
    };
    assert!(
        frame.devices[0].sample.is_some(),
        "collection resumed with real data"
    );
}

/// The budget counts CONSECUTIVE panics: a clean tick resets it, so an intermittent
/// fault keeps collecting indefinitely; only [`MAX_CONSECUTIVE_PANICS`] in a row die.
#[test]
fn panic_budget_resets_on_a_clean_tick() {
    // Script: panic, clean, panic, panic, panic — fatal only at the third CONSECUTIVE
    // panic (tick 4); a total-panic counter would have died at tick 3.
    let mut engine = panicky_engine(None, |t| t != 1);
    let fatals: Vec<bool> = (0..5)
        .map(|_| match engine.tick_guarded() {
            TickOutcome::Frame(_) => false,
            TickOutcome::Panicked { fatal, .. } => fatal,
        })
        .collect();
    assert_eq!(
        fatals,
        vec![false, false, false, false, true],
        "fatal exactly when {MAX_CONSECUTIVE_PANICS} panics run consecutively"
    );
}

/// Spending the budget produces the Critical stop fact, still under the existing
/// `CollectorStall` kind — the NDJSON contract (spec/schema/suite) is untouched.
#[test]
fn deterministic_panic_turns_fatal_with_a_critical_fact() {
    let mut engine = panicky_engine(None, |_| true);
    for i in 1..MAX_CONSECUTIVE_PANICS {
        match engine.tick_guarded() {
            TickOutcome::Panicked { fatal, .. } => {
                assert!(!fatal, "panic {i} is within the budget")
            }
            TickOutcome::Frame(_) => panic!("scripted to panic"),
        }
    }
    let TickOutcome::Panicked { event, fatal, .. } = engine.tick_guarded() else {
        panic!("scripted to panic");
    };
    assert!(
        fatal,
        "the {MAX_CONSECUTIVE_PANICS}th consecutive panic is fatal"
    );
    assert_eq!(event.kind, EventKind::CollectorStall);
    assert_eq!(event.severity, Severity::Critical);
    assert_eq!(event.confidence, Confidence::Fact);
    assert!(
        event.title.contains("STOPPED"),
        "the stop fact must say collection stopped: {}",
        event.title
    );
}

/// The panic facts reach the persistent event log while the recorder is reachable:
/// the hole survives into replay and `report`, not just the live session.
#[test]
fn panic_events_are_recorded_to_the_store() {
    let path = scratch_db();
    let mut engine = panicky_engine(Some(path.clone()), |_| true);
    for _ in 0..MAX_CONSECUTIVE_PANICS {
        assert!(matches!(
            engine.tick_guarded(),
            TickOutcome::Panicked { .. }
        ));
    }
    drop(engine); // Drop flushes the recording tail.

    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    let stalls: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventKind::CollectorStall)
        .collect();
    assert_eq!(
        stalls.len(),
        MAX_CONSECUTIVE_PANICS as usize,
        "every panicked tick must persist its narration"
    );
    assert!(
        stalls.iter().any(|e| e.severity == Severity::Critical),
        "the stop itself is a Critical fact in the recording"
    );
    cleanup_db(&path);
}

/// The end-to-end shape of the fix: through [`Collector::start`]'s real thread, a
/// deterministic backend panic must surface as `Shared::stopped` (the UI's stop
/// banner) plus `CollectorStall` narration in the story feed — and the process keeps
/// running rather than aborting (the old behavior froze the UI with zero signal).
#[test]
fn collector_thread_survives_panics_and_marks_shared_stopped() {
    let engine = panicky_engine(None, |_| true);
    let collector = Collector::start(engine, Duration::from_millis(5), false);

    // Bounded wait for the thread to spend the panic budget and declare death.
    let mut stopped = None;
    for _ in 0..400 {
        if let Some(stop) = collector.shared.lock().unwrap().stopped.clone() {
            stopped = Some(stop);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let stop = stopped.expect("the collector must declare itself dead, never vanish silently");
    assert!(
        stop.reason.contains("decoder choked"),
        "the stop reason carries the panic summary: {}",
        stop.reason
    );
    assert!(stop.at_ms > 0);

    let sh = collector.shared.lock().unwrap();
    let stalls: Vec<_> = sh
        .history
        .events()
        .iter()
        .filter(|e| e.kind == EventKind::CollectorStall)
        .collect();
    assert_eq!(
        stalls.len(),
        MAX_CONSECUTIVE_PANICS as usize,
        "every panicked tick narrates into the story feed"
    );
    assert_eq!(
        stalls.last().unwrap().severity,
        Severity::Critical,
        "the final narration is the Critical stop fact"
    );
    assert!(
        sh.latest[0].is_none(),
        "no fabricated sample may appear for a device that never answered"
    );
    // tick_seq advanced per narration, so an open timeline re-queries and sees them.
    assert!(sh.tick_seq >= MAX_CONSECUTIVE_PANICS as u64);
}

// ---- device lost / returned (scripted flaky backend) ----

/// A backend whose `refresh_dynamic` errors on scripted tick indices — the audit's
/// silently-disappearing device (driver reset, eGPU unplug, xe rebind) made flesh.
/// Sample timestamps advance 10s per tick so the persistence test lands each good
/// tick in its own 10s rollup bucket. The process probe mirrors the dynamic one (a
/// dead device cannot list processes either), with one process on good ticks so the
/// frozen-process-list assertion has something to freeze.
struct FlakyBackend<F: Fn(u32) -> bool + Send> {
    tick: u32,
    fails: F,
}

impl<F: Fn(u32) -> bool + Send> GpuBackend for FlakyBackend<F> {
    fn name(&self) -> &'static str {
        "flaky"
    }
    fn devices(&mut self) -> Vec<DeviceId> {
        vec![DeviceId("flaky:0".into())]
    }
    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Unknown,
            name: "Flaky GPU".into(),
            backend: "flaky".into(),
            mem_total_bytes: Some(8 << 30),
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        })
    }
    fn refresh_dynamic(&mut self, _dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let t = self.tick;
        self.tick += 1;
        if (self.fails)(t) {
            Err(BackendError::Unavailable("probe timed out".into()))
        } else {
            let mut s = sample(Some(50.0));
            s.ts_ms = 10_000 * (t as u64 + 1);
            Ok(s)
        }
    }
    fn refresh_processes(&mut self, _dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        // `tick` was already advanced by this tick's refresh_dynamic.
        if self.tick > 0 && (self.fails)(self.tick - 1) {
            Err(BackendError::Unavailable("probe timed out".into()))
        } else {
            Ok(vec![proc(Some(10.0))])
        }
    }
}

/// An engine over a [`FlakyBackend`] with the given failure script, persisting to
/// `db` when given (otherwise live-only).
pub(super) fn flaky_engine(
    db: Option<PathBuf>,
    fails: impl Fn(u32) -> bool + Send + 'static,
) -> Engine {
    Engine::with_backends(
        vec![Box::new(FlakyBackend { tick: 0, fails })],
        EngineConfig {
            persist: db.is_some(),
            db_path: db,
            ..Default::default()
        },
    )
}

/// A never-failing persisting [`flaky_engine`] over `path`, retrying (bounded) while
/// the store's instance lock is transiently held. WHY: the lock is `flock`-based and
/// lives on the open file DESCRIPTION — when an unrelated test's `Command::spawn`
/// forks while a previous holder's lock fd is open, the child inherits the fd and
/// keeps the lock alive until exec closes it (CLOEXEC). The spawning thread is
/// vfork-blocked through that window, but OTHER test threads (this one) keep running
/// into it, so a test that re-acquires a lock its own process just dropped can lose
/// the race for a few microseconds. Transient by construction; a REAL lock leak
/// still fails the budget loudly. Tests opening a path's lock for the FIRST time
/// are not exposed (a never-held lock cannot have been inherited) and use
/// [`flaky_engine`] directly.
///
/// The retry keys on [`Engine::is_recording`], NOT `db_path().is_some()`: a lock
/// loser keeps the holder's path for replay, so `db_path` is `Some` exactly when the
/// race was LOST — checking it returned the loser and the caller's recording
/// assertions then failed on a session that never held the lock.
pub(super) fn flaky_engine_persisting(path: &std::path::Path) -> Engine {
    for _ in 0..500 {
        let engine = flaky_engine(Some(path.to_path_buf()), |_| false);
        if engine.is_recording() {
            return engine;
        }
        drop(engine);
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "instance lock on {} still held after 5s — a real lock leak, not the \
             fork-inheritance window",
        path.display()
    );
}

/// The fork-inheritance window, made deterministic: a second handle holds the
/// path's flock (exactly what a forked-but-not-yet-exec'd child holds) and lets go
/// shortly after. The helper must wait it out and hand back a RECORDING engine —
/// it used to return the lock loser at once, because a loser's `db_path` is `Some`.
#[test]
fn flaky_engine_persisting_waits_out_a_transiently_held_lock() {
    let path = scratch_db();
    drop(flaky_engine(Some(path.clone()), |_| false));
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let inherited = std::fs::OpenOptions::new()
        .write(true)
        .open(&lock_path)
        .unwrap();
    // The same fork-inheritance window this test is about can hit THIS acquire: a
    // sibling test thread forking a child (any test that spawns a process) holds
    // the just-dropped engine's fd for a few microseconds. Wait it out the same way.
    let mut held = false;
    for _ in 0..500 {
        if inherited.try_lock().is_ok() {
            held = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(held, "nobody else holds it (after the fork window)");
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        drop(inherited);
    });
    let engine = flaky_engine_persisting(&path);
    assert!(
        engine.is_recording(),
        "the helper must return the session that holds the lock, never the loser"
    );
    release.join().unwrap();
    drop(engine);
    cleanup_db(&path);
}

/// The new kinds' wire tokens must match the spec/schema/suite spelling exactly.
/// The conformance suite cannot see them on a mock run (the mock never loses a
/// device), so the token spelling is pinned here instead.
#[test]
fn device_lifecycle_kinds_use_documented_wire_tokens() {
    assert_eq!(env_token(EventKind::DeviceLost), "device_lost");
    assert_eq!(env_token(EventKind::DeviceReturned), "device_returned");
}

/// The detection policy end to end: failures below the threshold are silent weather
/// (the frame's `sample: null` already shows the gap on the wire), the Nth
/// consecutive failure declares the loss as a Critical FACT with auditable evidence,
/// and a dead device stays listed — and stays lost without re-narrating.
#[test]
fn device_lost_fires_exactly_at_the_threshold_with_evidence() {
    const N: u32 = DEVICE_LOST_AFTER_FAILED_PROBES;
    // Two good ticks, then the device falls off the bus for good.
    let mut engine = flaky_engine(None, |t| t >= 2);
    let lost_tick = 2 + N - 1;
    for t in 0..(lost_tick + 4) {
        let TickOutcome::Frame(frame) = engine.tick_guarded() else {
            panic!("flaky ticks never panic");
        };
        assert_eq!(frame.devices.len(), 1, "a lost device must stay listed");
        assert_eq!(frame.devices[0].sample.is_some(), t < 2);
        let lost: Vec<&Event> = frame
            .events
            .iter()
            .filter(|e| e.kind == EventKind::DeviceLost)
            .collect();
        if t == lost_tick {
            assert_eq!(lost.len(), 1, "the {N}th consecutive failure declares it");
            let e = lost[0];
            assert_eq!(e.severity, Severity::Critical);
            assert_eq!(e.confidence, Confidence::Fact, "the silence is observed");
            assert_eq!(e.device.0, "flaky:0");
            assert!(
                e.title.contains("GPU0") && e.title.contains("device lost"),
                "title must name the device and the loss: {}",
                e.title
            );
            assert!(
                !e.title.contains("likely"),
                "a fact must not read hedged: {}",
                e.title
            );
            assert!(
                e.evidence.contains(&format!("{N} consecutive")),
                "evidence must carry the tick count: {}",
                e.evidence
            );
            // The last good sample was tick 1 → ts 20000 ms.
            assert!(
                e.evidence.contains("20000 ms"),
                "evidence must carry the last-good timestamp: {}",
                e.evidence
            );
            assert!(
                e.evidence.contains("probe timed out"),
                "evidence must carry the driver's error string: {}",
                e.evidence
            );
            assert!(
                e.evidence.contains("cause not asserted"),
                "the cause must be explicitly unclaimed: {}",
                e.evidence
            );
        } else {
            assert!(
                lost.is_empty(),
                "tick {t}: device_lost only at the threshold tick"
            );
        }
        assert!(
            frame
                .events
                .iter()
                .all(|e| e.kind != EventKind::DeviceReturned),
            "the device never recovers in this script"
        );
    }
}

/// Below the threshold a failing streak is per-tick weather: the frame's
/// `sample: null` shows the gap, but neither lifecycle event may narrate (recovering
/// from an undeclared loss is no story either).
#[test]
fn transient_probe_failures_below_threshold_stay_silent() {
    const N: u32 = DEVICE_LOST_AFTER_FAILED_PROBES;
    // N-1 consecutive failures, then the device answers again.
    let mut engine = flaky_engine(None, move |t| (2..2 + N - 1).contains(&t));
    for _ in 0..12 {
        let TickOutcome::Frame(frame) = engine.tick_guarded() else {
            panic!("flaky ticks never panic");
        };
        assert!(
            frame.events.iter().all(|e| {
                e.kind != EventKind::DeviceLost && e.kind != EventKind::DeviceReturned
            }),
            "a sub-threshold blip must not narrate device loss"
        );
    }
}

/// The recovery edge: a lost device answering again narrates `device_returned`
/// (Info, FACT) — and a second outage re-narrates `device_lost`, so a flapping
/// device tells each chapter exactly once.
#[test]
fn device_returned_closes_the_story_and_a_second_outage_reopens_it() {
    const N: u32 = DEVICE_LOST_AFTER_FAILED_PROBES;
    assert_eq!(
        N, 5,
        "the scripted outage windows below assume the threshold"
    );
    // Outage 1: ticks 2..=6 (lost at 6); good 7..=8 (returned at 7);
    // outage 2: ticks 9..=13 (lost at 13); good from 14 (returned at 14).
    let mut engine = flaky_engine(None, |t| matches!(t, 2..=6 | 9..=13));
    let mut lost = Vec::new();
    let mut returned = Vec::new();
    for _ in 0..16 {
        let TickOutcome::Frame(frame) = engine.tick_guarded() else {
            panic!("flaky ticks never panic");
        };
        for e in frame.events {
            match e.kind {
                EventKind::DeviceLost => lost.push(e),
                EventKind::DeviceReturned => returned.push(e),
                _ => {}
            }
        }
    }
    assert_eq!(lost.len(), 2, "each outage narrates its own loss");
    assert_eq!(returned.len(), 2, "each recovery narrates its own return");
    let r = &returned[0];
    assert_eq!(
        r.severity,
        Severity::Info,
        "recovery is good news, not an alarm"
    );
    assert_eq!(r.confidence, Confidence::Fact);
    assert!(
        r.title.contains("GPU0") && r.title.contains("returned"),
        "return title must name the device: {}",
        r.title
    );
    assert!(
        r.title.contains("data are missing"),
        "the return must size the hole it closes: {}",
        r.title
    );
    assert!(
        r.evidence.contains("never zero-filled"),
        "the return must state the gap stays blank: {}",
        r.evidence
    );
}

/// The full pipeline through [`Collector::start`]'s real thread: a device that stops
/// answering surfaces as a per-device `Shared::lost` marker (the UI's stale
/// affordances) WITHOUT tripping `Shared::stopped` (collection itself is fine, other
/// devices would still be live), keeps its last process list frozen rather than
/// flashing empty, and the marker clears when the device answers again — with both
/// edges in the story feed.
#[test]
fn lost_device_marks_shared_and_recovery_clears_it() {
    // Good ticks 0..=2 (so a last process list exists), a long outage (declared lost
    // at tick 3 + threshold - 1), recovery from tick 100.
    let engine = flaky_engine(None, |t| (3..100).contains(&t));
    let collector = Collector::start(engine, Duration::from_millis(5), false);

    // Bounded wait for the loss to be declared.
    let mut lost_seen = false;
    for _ in 0..1000 {
        let sh = collector.shared.lock().unwrap();
        if sh.lost[0].is_some() {
            lost_seen = true;
            assert!(sh.stopped.is_none(), "device loss is not a collector stop");
            assert!(
                !sh.processes[0].is_empty(),
                "the last good process list stays frozen, never flashes empty"
            );
            assert!(sh.latest[0].is_some(), "the last good sample is kept");
            break;
        }
        drop(sh);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(lost_seen, "the device loss must reach Shared");

    // Bounded wait for the recovery to clear the marker.
    let mut cleared = false;
    for _ in 0..2000 {
        let sh = collector.shared.lock().unwrap();
        if sh.lost[0].is_none() {
            cleared = true;
            break;
        }
        drop(sh);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(cleared, "recovery must clear the per-device marker");

    let sh = collector.shared.lock().unwrap();
    let kinds: Vec<EventKind> = sh.history.events().iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&EventKind::DeviceLost));
    assert!(kinds.contains(&EventKind::DeviceReturned));
}

/// The recording half: both lifecycle facts reach the persistent event log, and the
/// lost stretch leaves NO sample rollups — the gap stays blank (a hole), never
/// zero-filled (CLAUDE.md's "never write raw zeros for absence" rule applied to an
/// absent device).
#[test]
fn device_lifecycle_events_persist_and_the_gap_has_no_rollups() {
    const N: u32 = DEVICE_LOST_AFTER_FAILED_PROBES;
    let path = scratch_db();
    // Good tick 0 (bucket 10000), outage ticks 1..=N (lost at tick N), good from
    // tick N+1 (bucket 10000·(N+2)).
    let mut engine = flaky_engine(Some(path.clone()), move |t| (1..=N).contains(&t));
    for _ in 0..(N + 2) {
        assert!(matches!(engine.tick_guarded(), TickOutcome::Frame(_)));
    }
    drop(engine); // Drop flushes the recording tail.

    let store = SqliteStore::open_readonly(&path).unwrap();
    let events = store.events_between(0, now_ms() + 60_000).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == EventKind::DeviceLost)
            .count(),
        1,
        "the loss is recorded exactly once"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == EventKind::DeviceReturned)
            .count(),
        1,
        "the return is recorded exactly once"
    );
    let buckets: Vec<u64> = store
        .samples_between(&DeviceId("flaky:0".into()), 0, 1_000_000, Tier::TenSec)
        .unwrap()
        .iter()
        .map(|r| r.bucket_ms)
        .collect();
    assert_eq!(
        buckets,
        vec![10_000, 10_000 * (N as u64 + 2)],
        "only the good ticks produced rollups — the lost stretch is a blank gap"
    );
    cleanup_db(&path);
}
