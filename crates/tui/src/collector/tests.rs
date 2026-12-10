use super::*;
use gpuviewer_core::{BackendError, ProcessKind, ThrottleReasons, Vendor};
use gpuviewer_history::Tier;

fn sample(util: Option<f32>) -> DynamicSample {
    DynamicSample {
        ts_ms: 1_000,
        util_pct: util,
        util_engine: None,
        mem_used_bytes: None,
        power_mw: None,
        temp_c: None,
        fan_pct: None,
        sm_clock_mhz: None,
        mem_clock_mhz: None,
        encoder_pct: None,
        decoder_pct: None,
        // Most scripted ticks model an observing source that sees no throttle;
        // the bare-sample "no signal at all" test overrides this to None.
        throttle: Some(ThrottleReasons::default()),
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

fn proc(util: Option<f32>) -> ProcessSample {
    ProcessSample {
        pid: 1,
        name: "x".into(),
        kind: ProcessKind::Compute,
        mem_bytes: None,
        util_pct: util,
        cpu_pct: None,
        container: None,
        cmdline: None,
        user: None,
        start_ms: None,
        ppid: None,
        host_mem_bytes: None,
        enc_pct: None,
        dec_pct: None,
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

/// Script one tick's frame for [`Backoff`] from per-device (sample, processes) pairs —
/// the scripted-stream harness for the cadence tests, same spirit as the MockBackend's
/// scripted streams but with full control over every Option field.
fn frame_of(devs: Vec<(Option<DynamicSample>, Vec<ProcessSample>)>) -> Frame {
    Frame {
        ts_ms: 0,
        devices: devs
            .into_iter()
            .enumerate()
            .map(|(i, (sample, processes))| FrameDevice {
                id: DeviceId(format!("test:{i}")),
                name: format!("dev{i}"),
                mem_total_bytes: None,
                sample,
                // Backoff fixtures always script an OBSERVED list (possibly empty);
                // the unobservable case has its own test.
                processes: Some(processes),
            })
            .collect(),
        events: Vec::new(),
        host: None,
    }
}

/// A host reading that observed nothing travels as ONE `None`, never as an object of
/// nulls dressed as a reading; any observed metric keeps it, stamped with the frame's
/// own timestamp (one timestamp per collection frame).
#[test]
fn observed_host_collapses_empty_readings_and_stamps_the_frame_ts() {
    assert_eq!(observed_host(HostSample::default(), 5_000), None);
    let partial = HostSample {
        ts_ms: 1,
        mem_total_bytes: Some(64 << 30),
        ..Default::default()
    };
    let got = observed_host(partial, 5_000).expect("one observed metric is a reading");
    assert_eq!(got.ts_ms, 5_000, "stamped with the frame's timestamp");
    assert_eq!(got.mem_total_bytes, Some(64 << 30));
    assert_eq!(got.cpu_pct, None, "absent stays absent — never zero");
}

/// Every tick samples the host once; whatever the platform can read, the frame's host
/// slot is either `None` or a reading stamped with the frame's timestamp — and the
/// collector thread publishes it into `Shared::host`.
#[test]
fn tick_carries_the_host_reading_into_frame_and_shared() {
    let mut engine = Engine::new(EngineConfig {
        force_mock: true,
        ..Default::default()
    });
    let frame = engine.tick();
    if let Some(h) = &frame.host {
        assert_eq!(h.ts_ms, frame.ts_ms);
        assert!(
            h.cpu_pct.is_some() || h.mem_used_bytes.is_some() || h.mem_total_bytes.is_some(),
            "an all-None host reading must travel as None: {h:?}"
        );
    }

    // The collector publishes the frame's host into Shared (stationary sessions never
    // tick, so their slot stays None — a recording carries no host data).
    let stationary = Collector::stationary(Vec::new(), None);
    assert_eq!(stationary.shared.lock().unwrap().host, None);
    let mut live = Collector::start(
        Engine::new(EngineConfig {
            force_mock: true,
            ..Default::default()
        }),
        Duration::from_secs(3600),
        false,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while live.shared.lock().unwrap().tick_seq == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    {
        let sh = live.shared.lock().unwrap();
        assert!(sh.tick_seq > 0, "the first tick must land");
        if let Some(h) = &sh.host {
            assert!(h.ts_ms > 0);
        }
    }
    live.shutdown();
}

/// The dev machine's Intel iGPU, as the audit describes it: util NEVER reported, no
/// mem-used, clock parked at the minimum tick after tick, a quiet compositor attached.
fn quiet_igpu() -> (Option<DynamicSample>, Vec<ProcessSample>) {
    let mut s = sample(None);
    s.sm_clock_mhz = Some(300);
    (Some(s), vec![proc(Some(1.0))])
}

// normalize_pci_id's unit tests moved to gpuviewer-core::model with the function
// (design §5.4) — extended there with the wddm:/apple: refuse-to-dedupe cases.

// ---- stall-gap threshold (pure) ----

#[test]
fn stall_threshold_is_max_of_three_intervals_and_five_seconds() {
    // Fast cadence: the 5s floor dominates (3×100ms = 300ms < 5s).
    assert_eq!(
        stall_threshold(Duration::from_millis(100)),
        Duration::from_secs(5)
    );
    // Slow cadence: 3×interval dominates (3×3s = 9s > 5s).
    assert_eq!(
        stall_threshold(Duration::from_secs(3)),
        Duration::from_secs(9)
    );
    // Exactly at the crossover (3×~1.667s ≈ 5s).
    assert_eq!(
        stall_threshold(Duration::from_secs(2)),
        Duration::from_secs(6)
    );
}

#[test]
fn is_stall_fires_only_strictly_past_the_threshold() {
    let interval = Duration::from_secs(1); // threshold = 5s
    assert!(
        !is_stall(Duration::from_secs(5), interval),
        "at threshold: not yet"
    );
    assert!(!is_stall(Duration::from_secs(4), interval));
    assert!(
        is_stall(Duration::from_millis(5_001), interval),
        "just over: stall"
    );
    assert!(is_stall(Duration::from_secs(30), interval));
}

// ---- adaptive backoff (pure) ----

#[test]
fn effective_interval_holds_until_the_idle_streak_threshold() {
    let interval = Duration::from_secs(1);
    // Below the threshold: configured interval unchanged.
    assert_eq!(effective_interval(interval, 0), interval);
    assert_eq!(
        effective_interval(interval, BACKOFF_AFTER_IDLE_TICKS - 1),
        interval
    );
    // At/after the threshold: stretched to 5× (within the 10s cap).
    assert_eq!(
        effective_interval(interval, BACKOFF_AFTER_IDLE_TICKS),
        Duration::from_secs(5)
    );
    assert_eq!(
        effective_interval(interval, BACKOFF_AFTER_IDLE_TICKS + 1000),
        Duration::from_secs(5)
    );
}

#[test]
fn effective_interval_caps_at_ten_seconds() {
    // 5×3s = 15s would exceed the cap, so it clamps to 10s.
    assert_eq!(
        effective_interval(Duration::from_secs(3), BACKOFF_AFTER_IDLE_TICKS),
        Duration::from_secs(10)
    );
}

#[test]
fn device_is_idle_requires_low_device_and_process_util() {
    // Device below 5% and no busy process → idle.
    assert!(device_is_idle(
        None,
        Some(&sample(Some(2.0))),
        &[proc(Some(1.0))]
    ));
    // Device busy → not idle.
    assert!(!device_is_idle(None, Some(&sample(Some(40.0))), &[]));
    // Device idle but a process is computing → not idle (work is queued/running).
    assert!(!device_is_idle(
        None,
        Some(&sample(Some(1.0))),
        &[proc(Some(80.0))]
    ));
    // No sample at all (failed probe) → not idle: a fault is watched at full rate.
    assert!(!device_is_idle(None, None, &[]));
}

/// The audit's cross-cutting defect (06-production-platform-deepdive.md): Intel reports
/// `util_pct: None` on every tick, and the old "None → not idle" rule made such a device
/// pin the loop at full cadence forever. A util-less device with no other activity
/// signal must be backoff-eligible — unknown is not "busy".
#[test]
fn util_less_device_with_no_activity_signal_is_backoff_eligible() {
    // Bare sample (everything None, throttle unobservable too — the wddm shape):
    // no signal at all.
    let mut bare = sample(None);
    bare.throttle = None;
    assert!(device_is_idle(None, Some(&bare), &[]));
    // An observing source reporting "no throttle" is equally signal-less.
    assert!(device_is_idle(None, Some(&sample(None)), &[]));
    // The ubiquitous iGPU shape: a quiet compositor attached is not activity…
    assert!(device_is_idle(
        Some(&sample(None)),
        Some(&sample(None)),
        &[proc(Some(1.0))]
    ));
    // …and a process whose own util is unknown is not proof of work either (the old
    // process check already treated unknown process util as not-busy).
    assert!(device_is_idle(None, Some(&sample(None)), &[proc(None)]));
}

/// Every fallback signal is a real observation; each one alone must hold full cadence
/// on a device that cannot report utilization.
#[test]
fn util_less_device_with_genuine_activity_is_not_idle() {
    // fdinfo engine-busy on an attached process.
    assert!(!device_is_idle(
        None,
        Some(&sample(None)),
        &[proc(Some(80.0))]
    ));

    // VRAM moved at least the churn threshold since the last good sample…
    let mut prev = sample(None);
    prev.mem_used_bytes = Some(GIB);
    let mut cur = sample(None);
    cur.mem_used_bytes = Some(GIB + IDLE_MEM_DELTA_BYTES);
    assert!(!device_is_idle(Some(&prev), Some(&cur), &[]));
    // …but sub-threshold churn (compositor buffer recycling) is not activity.
    cur.mem_used_bytes = Some(GIB + IDLE_MEM_DELTA_BYTES - 1);
    assert!(device_is_idle(Some(&prev), Some(&cur), &[]));

    // Clocks moved past wobble.
    let mut prev = sample(None);
    prev.sm_clock_mhz = Some(300);
    let mut cur = sample(None);
    cur.sm_clock_mhz = Some(900);
    assert!(!device_is_idle(Some(&prev), Some(&cur), &[]));
    // Single-bin wobble around a parked frequency is not activity.
    cur.sm_clock_mhz = Some(300 + IDLE_CLOCK_JITTER_MHZ);
    assert!(device_is_idle(Some(&prev), Some(&cur), &[]));
    // Waking out of a parked/RC6 state (clock absent → present) is, even with no
    // delta to compute.
    prev.sm_clock_mhz = None;
    cur.sm_clock_mhz = Some(300);
    assert!(!device_is_idle(Some(&prev), Some(&cur), &[]));

    // A busy video engine.
    let mut enc = sample(None);
    enc.encoder_pct = Some(60.0);
    assert!(!device_is_idle(None, Some(&enc), &[]));

    // An asserted throttle reason — the throttle-onset worry behind the old rule.
    let mut thr = sample(None);
    thr.throttle = Some(ThrottleReasons {
        thermal: true,
        ..Default::default()
    });
    assert!(!device_is_idle(None, Some(&thr), &[]));
}

// ---- backoff state machine (scripted streams) ----

/// Regression for the audit's backoff-vs-Intel defect: a device that can NEVER report
/// utilization but is otherwise quiet must not pin the loop at full cadence — after the
/// idle-streak threshold the cadence stretches exactly as for a measurably-idle GPU.
#[test]
fn always_none_util_device_does_not_pin_cadence() {
    let interval = Duration::from_secs(1);
    let mut cadence = Backoff::new(true, interval, 1);
    for i in 1..BACKOFF_AFTER_IDLE_TICKS {
        assert_eq!(
            cadence.observe(&frame_of(vec![quiet_igpu()])),
            interval,
            "tick {i}: configured cadence until the streak threshold"
        );
    }
    assert_eq!(
        cadence.observe(&frame_of(vec![quiet_igpu()])),
        Duration::from_secs(5),
        "a quiet always-None-util device must reach the low-power cadence"
    );
}

/// A device with real activity holds full cadence forever — both the measured form
/// (util reported high) and the util-less-but-provably-active form (clocks moving
/// under a load we cannot measure directly).
#[test]
fn active_device_holds_full_cadence() {
    let interval = Duration::from_secs(1);

    let mut cadence = Backoff::new(true, interval, 1);
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS * 2 {
        let f = frame_of(vec![(Some(sample(Some(90.0))), vec![])]);
        assert_eq!(
            cadence.observe(&f),
            interval,
            "measured load: never stretch"
        );
    }

    let mut cadence = Backoff::new(true, interval, 1);
    let mut clock = 600u32;
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS * 2 {
        clock = if clock == 600 { 1_100 } else { 600 };
        let mut s = sample(None);
        s.sm_clock_mhz = Some(clock);
        assert_eq!(
            cadence.observe(&frame_of(vec![(Some(s), vec![])])),
            interval,
            "util-less device with moving clocks: never stretch"
        );
    }
}

/// Backoff requires ALL devices idle: the util-less iGPU no longer pins the cadence,
/// but it must not unpin a machine whose other GPU is genuinely busy (the NVIDIA+Intel
/// hybrid from the audit, with the dGPU under load this time).
#[test]
fn busy_device_next_to_util_less_one_holds_full_cadence() {
    let interval = Duration::from_secs(1);
    let mut cadence = Backoff::new(true, interval, 2);
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS * 2 {
        let f = frame_of(vec![(Some(sample(Some(95.0))), vec![]), quiet_igpu()]);
        assert_eq!(cadence.observe(&f), interval);
    }
}

/// Once stretched, a wake on the util-less device — visible only through a process
/// turning busy — snaps the cadence back within one tick.
#[test]
fn wake_on_util_less_device_snaps_cadence_back() {
    let interval = Duration::from_secs(1);
    let mut cadence = Backoff::new(true, interval, 1);
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS + 5 {
        cadence.observe(&frame_of(vec![quiet_igpu()]));
    }
    assert_eq!(
        cadence.observe(&frame_of(vec![quiet_igpu()])),
        Duration::from_secs(5),
        "precondition: well into low-power cadence"
    );
    let (s, _) = quiet_igpu();
    let woke = frame_of(vec![(s, vec![proc(Some(40.0))])]);
    assert_eq!(
        cadence.observe(&woke),
        interval,
        "wake snaps back instantly"
    );
}

/// Cycle-2 grading: on a desktop-driving NVIDIA GPU any 5% redraw blip reset the 60-tick
/// streak, so the backoff rarely engaged (94 real frames, all at 1000 ms). A light blip
/// (<25%, probe answered, no throttle) is now absorbed while the last 30 ticks hold fewer
/// than 3 busy ones: with one every 15 ticks — or a 3-tick blip once a minute, the
/// measured shape — the cadence still stretches, and a blip while stretched keeps it.
#[test]
fn isolated_light_blips_do_not_reset_the_streak() {
    let interval = Duration::from_secs(1);
    let idle = || frame_of(vec![(Some(sample(Some(0.0))), vec![])]);
    let blip = || frame_of(vec![(Some(sample(Some(12.0))), vec![proc(Some(8.0))])]);
    let mut cadence = Backoff::new(true, interval, 1);
    let mut last = interval;
    for tick in 1..=(BACKOFF_AFTER_IDLE_TICKS + 20) {
        last = cadence.observe(&if tick % 15 == 0 { blip() } else { idle() });
    }
    assert_eq!(last, Duration::from_secs(5), "periodic single blips");
    let mut c = Backoff::new(true, interval, 1);
    for tick in 1..=(BACKOFF_AFTER_IDLE_TICKS * 3) {
        last = c.observe(&if tick % 60 < 3 { blip() } else { idle() });
    }
    assert_eq!(last, Duration::from_secs(5), "a 3-tick blip once a minute");
    for _ in 0..BLIP_WINDOW_TICKS {
        cadence.observe(&idle());
    }
    assert_eq!(
        cadence.observe(&blip()),
        Duration::from_secs(5),
        "an isolated blip keeps the stretched cadence"
    );
}

/// The hysteresis absorbs only a BUDGET of light blips per window: sustained light
/// activity, real work, a throttle onset and a failed probe all still snap back at once.
#[test]
fn sustained_or_real_activity_still_snaps_back() {
    let interval = Duration::from_secs(1);
    let stretched = |c: &mut Backoff| {
        for _ in 0..BACKOFF_AFTER_IDLE_TICKS + BLIP_WINDOW_TICKS {
            c.observe(&frame_of(vec![(Some(sample(Some(0.0))), vec![])]));
        }
    };
    let light = || frame_of(vec![(Some(sample(Some(12.0))), vec![])]);
    // More light ticks than the budget inside one window: sustained, so it resets.
    let mut c = Backoff::new(true, interval, 1);
    stretched(&mut c);
    for _ in 0..BLIP_BUDGET {
        assert_eq!(c.observe(&light()), Duration::from_secs(5));
    }
    assert_eq!(
        c.observe(&light()),
        interval,
        "past the budget is sustained activity"
    );

    // Util-less (the throttle bit is an activity signal only where util is unreadable).
    let mut throttled = sample(None);
    throttled.throttle = Some(ThrottleReasons {
        thermal: true,
        ..Default::default()
    });
    for (what, f) in [
        (
            "real work",
            frame_of(vec![(Some(sample(Some(40.0))), vec![])]),
        ),
        (
            "a busy process",
            frame_of(vec![(Some(sample(Some(2.0))), vec![proc(Some(60.0))])]),
        ),
        (
            "a throttle onset",
            frame_of(vec![(Some(throttled.clone()), vec![])]),
        ),
        ("a failed probe", frame_of(vec![(None, vec![])])),
    ] {
        let mut c = Backoff::new(true, interval, 1);
        stretched(&mut c);
        assert_eq!(c.observe(&f), interval, "{what} must snap back at once");
    }
}

/// `--no-backoff` means exactly that: the configured interval regardless of idleness.
#[test]
fn disabled_backoff_never_stretches() {
    let interval = Duration::from_secs(1);
    let mut cadence = Backoff::new(false, interval, 1);
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS * 2 {
        assert_eq!(cadence.observe(&frame_of(vec![quiet_igpu()])), interval);
    }
}

/// Paused ticks observe nothing, so they must reset the streak rather than let it
/// ride into a stretch that would apply on resume against stale state.
#[test]
fn paused_ticks_reset_the_streak() {
    let interval = Duration::from_secs(1);
    let mut cadence = Backoff::new(true, interval, 1);
    for _ in 0..BACKOFF_AFTER_IDLE_TICKS - 1 {
        cadence.observe(&frame_of(vec![quiet_igpu()]));
    }
    assert_eq!(cadence.skip(), interval);
    // One more idle tick would have crossed the threshold pre-pause; post-pause the
    // streak starts over.
    assert_eq!(cadence.observe(&frame_of(vec![quiet_igpu()])), interval);
}

// ---- --on-event sink ----

/// The hook receives the event through the GPV_EVENT_* environment. We echo
/// GPV_EVENT_KIND to a tmpfile through this OS's real shell dispatch (`sh -c` /
/// `cmd /C`) for a synthetic event and read the file back, after waiting for the
/// (detached) child — proving the env wiring, not just spawn.
#[test]
fn event_sink_passes_event_through_environment() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let out = std::env::temp_dir().join(format!(
        "gpuviewer-onevent-test-{}-{n}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&out);

    // Per-OS hook command: each side must only ever run under its own dispatch (`cmd`
    // expands %VAR%, `sh` expands via printenv). No space before cmd's `>` — cmd's
    // echo would copy a trailing space into the file.
    #[cfg(windows)]
    let cmd = format!("echo %GPV_EVENT_KIND%> \"{}\"", out.display());
    #[cfg(not(windows))]
    let cmd = format!("printenv GPV_EVENT_KIND > \"{}\"", out.display());
    let mut sink = EventSink::new(cmd);
    sink.fire(&Event {
        ts_ms: 42,
        device: DeviceId("0000:01:00.0".into()),
        kind: EventKind::ThrottleStart,
        severity: Severity::Warning,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    });

    // Wait (bounded) for the detached child to write the file. The budget is ~10s of
    // 10ms polls: Windows CI runners spawn cmd.exe slowly enough that a 2s budget is
    // flake territory, and a real wiring regression must fail THIS assertion (with
    // the diff below), never decay into a timeout that reads as infrastructure noise.
    // The fast path is unchanged — the loop exits on the first poll that sees output.
    let mut got = String::new();
    for _ in 0..1000 {
        if let Ok(s) = std::fs::read_to_string(&out) {
            if !s.trim().is_empty() {
                got = s;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&out);
    assert_eq!(
        got.trim(),
        "throttle_start",
        "the hook must see the event kind as the wire token in GPV_EVENT_KIND"
    );
}

/// Break-it: `--interval 18446744073709551615` (or a config.toml `interval_ms` that
/// large) panicked the collector at startup — the first narration formatted the
/// interval and `ms + 500` overflowed. Durations at every edge must format.
#[test]
fn fmt_dur_survives_the_u64_edge() {
    assert_eq!(fmt_dur(Duration::from_millis(1_234)), "1.2s");
    assert_eq!(fmt_dur(Duration::from_millis(200_000)), "3m 20s");
    let huge = fmt_dur(Duration::from_millis(u64::MAX));
    assert!(huge.ends_with('s') && huge.contains('m'), "{huge}");
    let _ = fmt_dur(Duration::MAX);
    let _ = fmt_dur(stall_threshold(Duration::from_millis(u64::MAX)));
}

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

fn scratch_db() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "gpuviewer-panic-test-{}-{n}.db",
        std::process::id()
    ))
}

fn cleanup_db(path: &PathBuf) {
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
fn flaky_engine(db: Option<PathBuf>, fails: impl Fn(u32) -> bool + Send + 'static) -> Engine {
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
fn flaky_engine_persisting(path: &std::path::Path) -> Engine {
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

/// A local user can name a process `x & calc`; its name lands in event titles. On
/// Windows the hook sees a value with every cmd metacharacter removed.
#[test]
fn cmd_safe_neutralizes_cmd_metacharacters() {
    let hostile = "evil&calc|x>out<in^%PATH%!v!(a)\"q\"\r\nnext";
    let safe = cmd_safe(hostile);
    for c in ['&', '|', '<', '>', '^', '%', '!', '(', ')', '"', '\r', '\n'] {
        assert!(!safe.contains(c), "{c:?} survived in {safe:?}");
    }
    assert!(safe.starts_with("evilcalc") && safe.contains("PATH") && safe.contains("'q'"));
    assert_eq!(
        cmd_safe("python (pid 4521) attached to GPU0"),
        "python pid 4521 attached to GPU0"
    );
}

/// End to end on the real shell: a title carrying a command-chaining payload is
/// handed to the hook, which echoes it. The payload must never run (no marker file)
/// and the hook must still receive the exact event as JSON on stdin.
#[test]
fn on_event_hook_cannot_be_injected_through_a_process_name() {
    let dir = std::env::temp_dir().join(format!("gpv-inject-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.txt");
    let stdin_copy = dir.join("stdin.json");
    let pwned = dir.join("pwned");
    #[cfg(windows)]
    let (cmd, payload) = (
        format!(
            "echo %GPV_EVENT_TITLE%> \"{}\" & more > \"{}\"",
            out.display(),
            stdin_copy.display()
        ),
        format!("evil & echo x > \"{}\" & rem", pwned.display()),
    );
    #[cfg(not(windows))]
    let (cmd, payload) = (
        format!(
            "echo \"$GPV_EVENT_TITLE\" > \"{}\"; cat > \"{}\"",
            out.display(),
            stdin_copy.display()
        ),
        format!(
            "evil; touch \"{}\"; $(touch \"{}\")",
            pwned.display(),
            pwned.display()
        ),
    );
    let mut sink = EventSink::new(cmd);
    let ev = Event {
        ts_ms: 7,
        device: DeviceId("0000:01:00.0".into()),
        kind: EventKind::ProcessAttached,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: payload.clone(),
        evidence: "e".into(),
    };
    sink.fire(&ev);
    sink.wait_all();
    let mut got = String::new();
    for _ in 0..500 {
        got = std::fs::read_to_string(&stdin_copy).unwrap_or_default();
        if !got.trim().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!pwned.exists(), "the payload in a process name executed");
    assert!(std::fs::read_to_string(&out).unwrap().contains("evil"));
    let parsed: Event = serde_json::from_str(got.trim()).expect("event JSON on stdin");
    assert_eq!(
        parsed.title, payload,
        "stdin carries the exact, unsanitized event"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn event_sink_rate_caps_spawns_per_minute() {
    let mut sink = EventSink::new("true".into());
    let ev = Event {
        ts_ms: 1,
        device: DeviceId("d".into()),
        kind: EventKind::ProcessExited,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    };
    // Fire well past the cap; the window must never exceed SINK_MAX_PER_MIN. Each hook
    // is waited out before the next fire so the separate live-children cap never
    // engages here — this test is about the per-minute spawn cap alone.
    for _ in 0..(SINK_MAX_PER_MIN + 25) {
        sink.fire(&ev);
        sink.wait_all();
    }
    assert_eq!(
        sink.window.len(),
        SINK_MAX_PER_MIN,
        "spawns within the minute must be capped"
    );
    assert!(
        sink.warned,
        "exceeding the cap must set the one-time warning"
    );
}

/// A hook that never exits must not accumulate: the live-children cap holds new
/// spawns at [`SINK_MAX_LIVE`] and warns, instead of growing one zombie per event.
#[cfg(unix)]
#[test]
fn event_sink_caps_live_hooks_that_never_exit() {
    let mut sink = EventSink::new("sleep 30".into());
    let ev = Event {
        ts_ms: 1,
        device: DeviceId("d".into()),
        kind: EventKind::ProcessExited,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    };
    for _ in 0..(SINK_MAX_LIVE + 10) {
        sink.fire(&ev);
    }
    assert_eq!(sink.live(), SINK_MAX_LIVE, "survivors are capped");
    assert!(sink.warned, "hitting the live cap warns");
    sink.kill_all();
}

/// Xid attribution, wording, and repeat folding — exercised through the injection
/// seam (the kernel log itself is a hardware/privilege matter for the checklist).
#[test]
fn xid_records_become_attributed_facts_with_repeats_folded() {
    use gpuviewer_core::kmsg::parse_xid;
    let mut engine = flaky_engine(None, |_| false);
    // flaky_engine's device id is not a PCI address; re-point it at one.
    engine.devices[0].1 = DeviceId("0000:01:00.0".into());
    let x79 = parse_xid(
        "NVRM: Xid (PCI:0000:01:00): 79, pid=4521, name=python, GPU has fallen off the bus.",
    )
    .unwrap();
    let other = parse_xid("NVRM: Xid (PCI:0000:02:00): 13, Graphics Exception").unwrap();

    let ev = engine.inject_xid(vec![x79.clone(), other], 1_000);
    assert_eq!(ev.len(), 1, "an Xid for an unmonitored device is dropped");
    let e = &ev[0];
    assert_eq!(e.kind, EventKind::XidError);
    assert_eq!(e.confidence, Confidence::Fact);
    assert_eq!(e.severity, Severity::Critical, "Xid 79 is fatal");
    assert_eq!(
        e.title,
        "GPU0 driver reported Xid 79: GPU has fallen off the bus (python pid 4521)"
    );
    assert!(
        e.evidence.contains("NVRM: Xid (PCI:0000:01:00): 79"),
        "{}",
        e.evidence
    );

    // Two repeats inside the minute fold silently...
    assert!(engine
        .inject_xid(vec![x79.clone(), x79.clone()], 2_000)
        .is_empty());
    // ...and are counted into the next narration once the window passes.
    let ev = engine.inject_xid(vec![x79], 70_000);
    assert_eq!(ev.len(), 1);
    assert!(
        ev[0].evidence.contains("2 earlier repeats"),
        "{}",
        ev[0].evidence
    );
}

/// Cycle-1 grading: a kill sent from gpuviewer was never recorded — replay later showed
/// only "left GPU0". A note dropped by the sender (any gpuviewer process of this user)
/// is read by the collector and the exit narrates it.
#[test]
fn a_signal_note_reaches_the_exit_narration() {
    struct Leaver {
        tick: u64,
    }
    impl GpuBackend for Leaver {
        fn name(&self) -> &'static str {
            "leaver"
        }
        fn devices(&mut self) -> Vec<DeviceId> {
            vec![DeviceId("0000:01:00.0".into())]
        }
        fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
            Ok(StaticInfo {
                id: dev.clone(),
                vendor: Vendor::Nvidia,
                name: "Leaver GPU".into(),
                backend: "leaver".into(),
                mem_total_bytes: None,
                power_limit_mw: None,
                max_sm_clock_mhz: None,
                temp_slowdown_c: None,
                driver_version: None,
                process_hint: None,
                source_caveat: None,
                pcie_max_gen: None,
                pcie_max_width: None,
            })
        }
        fn refresh_dynamic(&mut self, _dev: &DeviceId) -> Result<DynamicSample, BackendError> {
            self.tick += 1;
            let mut s = sample(Some(50.0));
            s.ts_ms = now_ms();
            Ok(s)
        }
        fn refresh_processes(&mut self, _: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
            Ok(if self.tick < 3 {
                vec![ProcessSample {
                    pid: 77_777,
                    name: "train".into(),
                    start_ms: Some(123_456),
                    ..proc(Some(10.0))
                }]
            } else {
                vec![]
            })
        }
    }
    let state = std::env::temp_dir().join(format!("gpv-sig-collector-{}", std::process::id()));
    let mut engine =
        Engine::with_backends(vec![Box::new(Leaver { tick: 0 })], EngineConfig::default());
    engine.signal_dir = Some(state.clone());
    let _ = engine.tick();
    let _ = engine.tick();
    gpuviewer_ipc::signals::record(
        &state,
        &gpuviewer_ipc::signals::SignalNote {
            pid: 77_777,
            start_ms: Some(123_456),
            sig: "SIGINT".into(),
            ts_ms: now_ms(),
        },
    )
    .unwrap();
    let frame = engine.tick();
    let exit = frame
        .events
        .iter()
        .find(|e| e.kind == EventKind::ProcessExited)
        .expect("the process left");
    assert!(
        exit.title.contains("after you sent SIGINT from gpuviewer"),
        "{}",
        exit.title
    );
    std::fs::remove_dir_all(&state).ok();
}
