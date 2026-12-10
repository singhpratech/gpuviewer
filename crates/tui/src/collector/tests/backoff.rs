//! Stall threshold, adaptive backoff and its hysteresis (pure + scripted streams).

use super::*;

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

/// The cap never makes the backoff FASTER than the configured interval: `--interval
/// 20000` used to "stretch" to min(100 s, 10 s) = 10 s once idle — polling (and waking
/// the GPU) twice as often as asked, exactly what the backoff exists to avoid.
#[test]
fn backoff_never_polls_faster_than_the_configured_interval() {
    for secs in [10, 20, 60] {
        let interval = Duration::from_secs(secs);
        assert_eq!(
            effective_interval(interval, BACKOFF_AFTER_IDLE_TICKS),
            interval,
            "--interval {secs}s"
        );
        assert_eq!(
            gpuviewer_core::session::backoff_cadence_ms(secs * 1000),
            secs * 1000
        );
    }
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
