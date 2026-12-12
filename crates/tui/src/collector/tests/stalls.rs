//! Collector self-honesty: stall gaps, suspends, pauses and slow probes.

use super::faults::flaky_engine;
use super::*;

// ---- collector self-honesty: stall gap + slow probe (CollectorStall) ----

/// A backend whose `refresh_dynamic` genuinely takes longer than [`SLOW_PROBE`] on
/// scripted tick indices — the slow-probe note's trigger (NVML PCIe-throughput calls
/// and a sleeping GPU waking really do block like this). The probe duration is
/// measured with a real `Instant` inside `tick` (no clock seam exists there), so the
/// scripted slowness must be real elapsed time inside the probe; sleeping 50ms past
/// the threshold means scheduler jitter can only ADD time — the test can never flake
/// toward "not slow".
struct SluggishBackend<F: Fn(u32) -> bool + Send> {
    tick: u32,
    slow: F,
}

impl<F: Fn(u32) -> bool + Send> GpuBackend for SluggishBackend<F> {
    fn name(&self) -> &'static str {
        "sluggish"
    }
    fn devices(&mut self) -> Vec<DeviceId> {
        vec![DeviceId("sluggish:0".into())]
    }
    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Unknown,
            name: "Sluggish GPU".into(),
            backend: "sluggish".into(),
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
        if (self.slow)(t) {
            std::thread::sleep(SLOW_PROBE + Duration::from_millis(50));
        }
        Ok(sample(Some(50.0)))
    }
    fn refresh_processes(&mut self, _dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        Ok(Vec::new())
    }
}

/// An engine over a [`SluggishBackend`] with the given slowness script, live-only.
fn sluggish_engine(slow: impl Fn(u32) -> bool + Send + 'static) -> Engine {
    Engine::with_backends(
        vec![Box::new(SluggishBackend { tick: 0, slow })],
        EngineConfig::default(),
    )
}

/// The inter-tick stall gap — the collector narrating its OWN hole: a between-tick
/// gap past [`stall_threshold`] must surface as a `CollectorStall` WARNING fact on
/// the next successful tick, anchored to the first device, with the threshold in the
/// auditable evidence — and a normal next gap must NOT re-narrate (the stall is a
/// per-occurrence fact, not a latched state). Driven through the `set_last_tick_end`
/// seam: `tick` reads `Instant::now()` directly, and sleeping a real 5s+ gap would
/// be exactly the wall-clock flake the suite forbids.
#[test]
fn inter_tick_gap_past_threshold_narrates_a_collector_stall() {
    let mut engine = flaky_engine(None, |_| false);

    // First tick: no previous tick end exists, so no gap can be claimed.
    let TickOutcome::Frame(first) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        first
            .events
            .iter()
            .all(|e| e.kind != EventKind::CollectorStall),
        "no stall may be narrated before a gap was ever measurable"
    );

    // Inject a previous-tick end 6s in the past — past the 5s threshold at the
    // default 1s interval (stall_threshold = max(3×1s, 5s)).
    let past = Instant::now()
        .checked_sub(Duration::from_secs(6))
        .expect("system uptime exceeds 6s");
    engine.set_last_tick_end(past);
    let TickOutcome::Frame(stalled) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let stalls: Vec<&Event> = stalled
        .events
        .iter()
        .filter(|e| e.kind == EventKind::CollectorStall)
        .collect();
    assert_eq!(stalls.len(), 1, "the gap must be narrated exactly once");
    let e = stalls[0];
    assert_eq!(
        e.severity,
        Severity::Warning,
        "a recording hole is a warning"
    );
    assert_eq!(
        e.confidence,
        Confidence::Fact,
        "the gap was measured, not inferred"
    );
    assert_eq!(
        e.device.0, "flaky:0",
        "anchored to the first device like every collector-scoped fact"
    );
    assert!(
        e.title.contains("collection stalled"),
        "title must say collection stalled: {}",
        e.title
    );
    assert!(
        e.title.contains("last good frame at"),
        "title must place the last good frame in time: {}",
        e.title
    );
    assert!(
        e.evidence.contains("inter-tick gap") && e.evidence.contains("stall threshold"),
        "evidence must carry the measured gap and the threshold it crossed: {}",
        e.evidence
    );
    assert!(
        stalled.devices[0].sample.is_some(),
        "the narrating tick itself collected normally — the hole is behind it"
    );

    // Recovery: the next tick's gap is normal and must stay silent.
    let TickOutcome::Frame(after) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        after
            .events
            .iter()
            .all(|e| e.kind != EventKind::CollectorStall),
        "a normal gap after a narrated stall must not re-narrate"
    );
}

/// Regression: the adaptive backoff sleeps 5× the interval (capped at 10s). The stall
/// threshold used to be computed from the configured interval alone, so a deliberate
/// 5s low-power sleep at the default 1s interval (threshold max(3s, 5s) = 5s) plus a
/// few microseconds of bookkeeping narrated "collection stalled" on every backed-off
/// tick. Told the cadence, the engine judges the gap against it.
#[test]
fn a_backed_off_sleep_is_not_a_stall() {
    let mut engine = flaky_engine(None, |_| false);
    let _ = engine.tick_guarded();
    engine.set_cadence(Duration::from_secs(5));
    engine.set_last_tick_end(
        Instant::now()
            .checked_sub(Duration::from_millis(5_050))
            .expect("uptime exceeds 6s"),
    );
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        f.events.iter().all(|e| e.kind != EventKind::CollectorStall),
        "a gap that matches the backoff cadence is the schedule, not a stall: {:?}",
        f.events.iter().map(|e| &e.title).collect::<Vec<_>>()
    );

    // A gap well past the STRETCHED cadence's threshold (3×5s = 15s) still narrates.
    engine.set_last_tick_end(
        Instant::now()
            .checked_sub(Duration::from_secs(16))
            .expect("uptime exceeds 16s"),
    );
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let stall = f
        .events
        .iter()
        .find(|e| e.kind == EventKind::CollectorStall)
        .expect("a real hole past the cadence threshold must still be narrated");
    assert!(
        !stall.title.contains("probe blocked"),
        "an inter-tick gap cannot be a blocked probe (probes run inside a tick): {}",
        stall.title
    );
    assert!(
        stall.evidence.contains("cadence 5.0s"),
        "{}",
        stall.evidence
    );
}

/// The suspend signal: the monotonic clock barely moved but the wall clock jumped an
/// hour. That is narrated as a hedged `host_suspended` (never a stall warning —
/// nothing was wrong with the collector), with both clocks in the evidence.
#[test]
fn wall_clock_jump_without_monotonic_advance_narrates_a_suspend() {
    let mut engine = flaky_engine(None, |_| false);
    let _ = engine.tick_guarded();
    engine.set_last_tick_end(
        Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("uptime exceeds 1s"),
    );
    engine.set_last_tick_end_wall(now_ms() - 3_600_000);
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let sus: Vec<&Event> = f
        .events
        .iter()
        .filter(|e| e.kind == EventKind::HostSuspended)
        .collect();
    assert_eq!(sus.len(), 1, "exactly one suspend narration");
    let e = sus[0];
    assert_eq!(
        e.confidence,
        Confidence::Likely,
        "a clock step looks the same"
    );
    assert_eq!(e.severity, Severity::Info, "sleeping is normal life");
    assert!(
        e.title.contains("likely"),
        "inference titles hedge: {}",
        e.title
    );
    assert!(
        e.evidence.contains("wall clock") && e.evidence.contains("monotonic"),
        "{}",
        e.evidence
    );
    assert!(
        f.events.iter().all(|e| e.kind != EventKind::CollectorStall),
        "a suspend is not a collector stall"
    );

    // A small divergence (well under SUSPEND_MIN_MS) is scheduling noise: silent.
    engine.set_last_tick_end(
        Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("uptime exceeds 1s"),
    );
    engine.set_last_tick_end_wall(now_ms() - 3_000);
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(f.events.iter().all(|e| e.kind != EventKind::HostSuspended));
}

/// Round-1 regression: the host CPU baseline survived a pause, so the first frame
/// after resume reported the pause-long average CPU% as "now". After a pause the
/// first host CPU% is None (a fresh baseline), then real deltas resume.
#[cfg(target_os = "linux")]
#[test]
fn the_first_host_cpu_after_a_pause_is_none_not_a_pause_average() {
    let root = std::env::temp_dir().join(format!(
        "gpuviewer-collector-host-pause-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("proc")).unwrap();
    let stat = |busy: u64, idle: u64| {
        std::fs::write(
            root.join("proc/stat"),
            format!("cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\n"),
        )
        .unwrap();
    };
    let host_cpu = |engine: &mut Engine| {
        let TickOutcome::Frame(f) = engine.tick_guarded() else {
            panic!("scripted to never fail");
        };
        f.host.and_then(|h| h.cpu_pct)
    };
    let mut engine = flaky_engine(None, |_| false);
    engine.host = HostSampler::with_root(&root);
    stat(100, 900);
    assert_eq!(host_cpu(&mut engine), None, "first reading is a baseline");
    stat(150, 950);
    assert_eq!(host_cpu(&mut engine), Some(50.0));
    // Paused: a busy stretch nobody observed, then resume.
    engine.note_paused();
    stat(10_150, 960);
    assert_eq!(
        host_cpu(&mut engine),
        None,
        "the pause-long average must not pass for the present"
    );
    stat(10_160, 1_050);
    assert_eq!(host_cpu(&mut engine), Some(10.0));
    let _ = std::fs::remove_dir_all(&root);
}

/// A user pause is a deliberate hole: narrated once, at Info, as a pause.
#[test]
fn a_user_pause_is_narrated_as_a_pause_not_a_stall() {
    let mut engine = flaky_engine(None, |_| false);
    let _ = engine.tick_guarded();
    engine.note_paused();
    engine.set_last_tick_end(
        Instant::now()
            .checked_sub(Duration::from_secs(60))
            .expect("uptime exceeds 60s"),
    );
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    let holes: Vec<&Event> = f
        .events
        .iter()
        .filter(|e| e.kind == EventKind::CollectorStall)
        .collect();
    assert_eq!(holes.len(), 1);
    assert_eq!(holes[0].severity, Severity::Info);
    assert!(holes[0].title.contains("paused"), "{}", holes[0].title);
    let TickOutcome::Frame(f) = engine.tick_guarded() else {
        panic!("scripted to never fail");
    };
    assert!(
        f.events.iter().all(|e| e.kind != EventKind::CollectorStall),
        "the pause narrates once"
    );
}

/// The slow-probe foreshadowing note: one probe past [`SLOW_PROBE`] narrates an INFO
/// `CollectorStall` fact against the slow device itself; a second slow probe inside
/// the cooldown stays silent (a persistently-slow driver must not flood the feed);
/// a fast probe afterwards narrates nothing — and every tick, slow or not, still
/// collects real data (slow is not lost).
#[test]
fn slow_probe_notes_once_per_cooldown_and_recovers_silently() {
    // Ticks 0 and 1 are slow; tick 2 is fast.
    let mut engine = sluggish_engine(|t| t <= 1);

    let TickOutcome::Frame(first) = engine.tick_guarded() else {
        panic!("sluggish ticks never panic");
    };
    let notes: Vec<&Event> = first
        .events
        .iter()
        .filter(|e| e.kind == EventKind::CollectorStall)
        .collect();
    assert_eq!(notes.len(), 1, "a slow probe must be noted");
    let e = notes[0];
    assert_eq!(
        e.severity,
        Severity::Info,
        "a slow probe is a foreshadowing note, not an alarm"
    );
    assert_eq!(
        e.confidence,
        Confidence::Fact,
        "the probe duration was measured"
    );
    assert_eq!(
        e.device.0, "sluggish:0",
        "the note is anchored to the slow device itself"
    );
    assert!(
        e.title.contains("probe took") && e.title.contains("driver slow to respond"),
        "title must name the slowness and its shape: {}",
        e.title
    );
    assert!(
        e.title.contains("sluggish"),
        "title must name which backend was slow: {}",
        e.title
    );
    assert!(
        e.evidence.contains("refresh_dynamic") && e.evidence.contains("threshold"),
        "evidence must carry the probe and the threshold it crossed: {}",
        e.evidence
    );
    assert!(
        first.devices[0].sample.is_some(),
        "the slow tick still collected — slow is not lost"
    );

    // A second slow probe within the cooldown: rate-capped, no second note.
    let TickOutcome::Frame(second) = engine.tick_guarded() else {
        panic!("sluggish ticks never panic");
    };
    assert!(
        second
            .events
            .iter()
            .all(|e| e.kind != EventKind::CollectorStall),
        "a persistently-slow driver must not flood the story feed"
    );
    assert!(second.devices[0].sample.is_some());

    // Recovery: a fast probe narrates nothing and collection is normal.
    let TickOutcome::Frame(third) = engine.tick_guarded() else {
        panic!("sluggish ticks never panic");
    };
    assert!(
        third
            .events
            .iter()
            .all(|e| e.kind != EventKind::CollectorStall),
        "a recovered (fast) probe must stay silent"
    );
    assert!(third.devices[0].sample.is_some());
}
