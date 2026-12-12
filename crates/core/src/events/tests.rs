//! CPU-spillover observed-util coverage floor — regression tests for the honesty rule
//! that "the GPU is ~idle" must rest on real util observations, never on a mean over
//! zero (or too few) samples. The broader event-derivation suite lives in `lib.rs`;
//! these mirror its synthetic 1 Hz trace style.

use super::*;

/// A 1 Hz sample whose util may be absent — exercises the coverage-floor paths.
fn opt_sample(ts_ms: u64, util_pct: Option<f32>) -> DynamicSample {
    DynamicSample {
        ts_ms,
        util_pct,
        util_engine: None,
        mem_used_bytes: Some(8 << 30),
        power_mw: None,
        temp_c: None,
        fan_pct: None,
        sm_clock_mhz: None,
        mem_clock_mhz: None,
        encoder_pct: None,
        decoder_pct: None,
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

/// Build a process holding `mem` bytes, with optional self-util and CPU%.
fn proc_with(
    pid: u32,
    name: &str,
    mem: u64,
    util_pct: Option<f32>,
    cpu_pct: Option<f32>,
) -> ProcessSample {
    ProcessSample {
        pid,
        name: name.into(),
        kind: ProcessKind::Compute,
        mem_bytes: Some(mem),
        util_pct,
        cpu_pct,
        container: None,
        cmdline: None,
        user: None,
        start_ms: None,
        ppid: None,
        host_mem_bytes: None,
        enc_pct: None,
        dec_pct: None,
        mem_bw_util_pct: None,
        gpu_sysmem_bytes: None,
        absence: None,
    }
}

/// Drive a 1 Hz trace with an optional util value, holding `procs` constant across it.
fn drive_opt(
    engine: &mut EventEngine,
    dev: &DeviceId,
    ts_range: std::ops::RangeInclusive<u64>,
    util_pct: Option<f32>,
    procs: &[ProcessSample],
) -> Vec<Event> {
    let mut out = Vec::new();
    for ts in ts_range.step_by(1000) {
        out.extend(engine.observe(
            dev,
            &opt_sample(ts, util_pct),
            Some(procs),
            Some(16 << 30),
            None,
        ));
    }
    out
}

/// Util `None` on every tick of the window: the source cannot observe the GPU at all.
/// Before the coverage floor, the mean read as 0/max(1) = 0% and passed the idle gate —
/// narrating "the GPU is ~idle" with zero actual GPU evidence. Must stay silent.
#[test]
fn spillover_silent_when_util_unobserved_all_window() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());

    // Baseline tick with no procs so the model reads as freshly attached.
    drive_opt(&mut engine, &dev, 0..=0, None, &[]);
    // Hot CPU the whole window, but device util is None throughout.
    let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
    let out = drive_opt(&mut engine, &dev, 1_000..=91_000, None, &ollama);
    assert!(
        out.iter().all(|e| e.kind != EventKind::CpuSpillover),
        "util never observed — the GPU-idle claim has no evidence and must stay silent"
    );
}

/// Util observed on fewer than half the window's ticks (31 of 91), all of them low:
/// the observed mean would pass the idle gate, but the coverage floor refuses the
/// judgment — too much of the window is a blind spot to mean it.
#[test]
fn spillover_silent_when_util_coverage_below_half_window() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());

    drive_opt(&mut engine, &dev, 0..=0, None, &[]);
    let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
    // Blind for the first 60 ticks, observed-low for the last 31.
    let mut out = drive_opt(&mut engine, &dev, 1_000..=60_000, None, &ollama);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        61_000..=91_000,
        Some(5.0),
        &ollama,
    ));
    assert!(
        out.iter().all(|e| e.kind != EventKind::CpuSpillover),
        "31 of 91 ticks observed is below half-window coverage — must stay silent"
    );
}

/// Coverage just over the floor (46 of 91 ticks observed, all low) restores the claim:
/// the floor blocks blindness, not legitimate partial visibility.
#[test]
fn spillover_fires_once_coverage_reaches_half_window() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());

    drive_opt(&mut engine, &dev, 0..=0, None, &[]);
    let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
    // Blind for 45 ticks, observed-low for 46: 46/91 clears the half-window floor.
    let mut out = drive_opt(&mut engine, &dev, 1_000..=45_000, None, &ollama);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        46_000..=91_000,
        Some(5.0),
        &ollama,
    ));
    let n = out
        .iter()
        .filter(|e| e.kind == EventKind::CpuSpillover)
        .count();
    assert_eq!(
        n, 1,
        "46 of 91 ticks observed clears the floor — the grounded claim must narrate once"
    );
}

/// The fully-observed near-idle window still narrates: the floor must not silence the
/// textbook case it exists to protect.
#[test]
fn spillover_still_fires_with_observed_low_util() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());

    drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
    let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
    let out = drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &ollama);
    let n = out
        .iter()
        .filter(|e| e.kind == EventKind::CpuSpillover)
        .count();
    assert_eq!(
        n, 1,
        "fully-observed near-idle GPU plus hot CPU must still narrate exactly once"
    );
}

/// A graphics-only client that attaches with a big allocation and burns CPU beside a
/// near-idle GPU (a game loading, a browser GPU process) is not a compute job that
/// "fell back to the CPU": CpuSpillover must stay silent. A Compute holder with the
/// identical trace narrates (the control), and C+G / Unknown still qualify.
#[test]
fn spillover_never_blames_a_graphics_only_holder() {
    let dev = DeviceId("test".into());
    let run = |kind: ProcessKind| {
        let mut engine = EventEngine::new();
        engine.register_device(dev.clone(), "GPU0".into());
        drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
        let p = ProcessSample {
            kind,
            ..proc_with(4242, "steam-game", 6 << 30, Some(0.0), Some(400.0))
        };
        drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &[p])
            .into_iter()
            .filter(|e| e.kind == EventKind::CpuSpillover)
            .count()
    };
    assert_eq!(
        run(ProcessKind::Graphics),
        0,
        "graphics-only never qualifies"
    );
    assert_eq!(run(ProcessKind::Compute), 1, "control: compute narrates");
    assert_eq!(run(ProcessKind::Both), 1);
    assert_eq!(
        run(ProcessKind::Unknown),
        1,
        "fdinfo that cannot tell still counts"
    );
}

/// Hang with BOTH a larger compositor and a compute holder attached: the episode
/// anchors to the compute holder, never to the bigger graphics allocation.
#[test]
fn hang_anchors_to_the_compute_holder_beside_a_bigger_compositor() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let shell = ProcessSample {
        kind: ProcessKind::Graphics,
        ..proc_with(1800, "gnome-shell", 6 << 30, Some(0.0), None)
    };
    let job = proc_with(7000, "python3", 2 << 30, Some(0.0), None);
    let out = drive_opt(&mut engine, &dev, 0..=900_000, Some(0.0), &[shell, job]);
    let hang = out
        .iter()
        .find(|e| e.kind == EventKind::HangSuspected)
        .expect("the compute holder is a hang candidate");
    assert!(hang.title.contains("python3"), "{}", hang.title);
    assert!(!hang.title.contains("gnome-shell"), "{}", hang.title);
}

/// A busy 1 Hz sample carrying the state-change fields under test.
fn state_sample(
    ts_ms: u64,
    util: f32,
    power_limit_mw: Option<u32>,
    link: Option<(u32, u32)>,
    ecc: Option<u64>,
) -> DynamicSample {
    DynamicSample {
        power_limit_mw,
        pcie_gen: link.map(|l| l.0),
        pcie_width: link.map(|l| l.1),
        ecc_uncorrected: ecc,
        ..opt_sample(ts_ms, Some(util))
    }
}

fn kinds(out: &[Event], k: EventKind) -> Vec<&Event> {
    out.iter().filter(|e| e.kind == k).collect()
}

#[test]
fn power_limit_change_is_a_fact_and_a_blind_tick_is_not_a_change() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("d".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let mut out = Vec::new();
    for (ts, pl) in [
        (0, Some(450_000)),
        (1_000, Some(450_200)), // sub-watt jitter: silent
        (2_000, None),          // blind: silent, value kept
        (3_000, Some(450_000)), // same as before the blind tick: silent
        (4_000, Some(350_000)), // lowered: Warning
        (5_000, Some(400_000)), // raised: Info
    ] {
        out.extend(engine.observe(
            &dev,
            &state_sample(ts, 90.0, pl, None, None),
            Some(&[]),
            None,
            None,
        ));
    }
    let ev = kinds(&out, EventKind::PowerLimitChanged);
    assert_eq!(
        ev.len(),
        2,
        "{:?}",
        ev.iter().map(|e| &e.title).collect::<Vec<_>>()
    );
    assert_eq!(ev[0].severity, Severity::Warning);
    assert_eq!(ev[0].confidence, Confidence::Fact);
    assert!(ev[0].title.contains("lowered 450→350 W"), "{}", ev[0].title);
    assert_eq!(ev[1].severity, Severity::Info);
    assert!(ev[1].title.contains("raised 350→400 W"), "{}", ev[1].title);
}

#[test]
fn ecc_counter_rise_is_critical_and_none_is_never_zero() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("d".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let mut out = Vec::new();
    for (ts, ecc) in [
        (0, None),
        (1_000, Some(0)),
        (2_000, None),
        (3_000, Some(0)),
        (4_000, Some(2)),
    ] {
        out.extend(engine.observe(
            &dev,
            &state_sample(ts, 90.0, None, None, ecc),
            Some(&[]),
            None,
            None,
        ));
    }
    let ev = kinds(&out, EventKind::EccError);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].severity, Severity::Critical);
    assert!(
        ev[0].title.contains("2 new uncorrectable"),
        "{}",
        ev[0].title
    );

    // A counter already non-zero on first sight is narrated once, as pre-existing.
    let mut engine = EventEngine::new();
    let out = engine.observe(
        &dev,
        &state_sample(0, 90.0, None, None, Some(3)),
        Some(&[]),
        None,
        None,
    );
    let ev = kinds(&out, EventKind::EccError);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].severity, Severity::Warning);
    assert!(ev[0].title.contains("already has 3"), "{}", ev[0].title);
    // A driver reload resets the volatile counter downward: nothing new to say.
    let out = engine.observe(
        &dev,
        &state_sample(1_000, 90.0, None, None, Some(0)),
        Some(&[]),
        None,
        None,
    );
    assert!(kinds(&out, EventKind::EccError).is_empty());
}

#[test]
fn pcie_link_degraded_needs_a_busy_unbroken_minute_and_narrates_once() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("d".into());
    engine.register_device(dev.clone(), "GPU0".into());
    engine.register_pcie_max(dev.clone(), Some(4), Some(16));
    let drive = |engine: &mut EventEngine,
                 range: std::ops::RangeInclusive<u64>,
                 util: f32,
                 link: (u32, u32)| {
        let mut out = Vec::new();
        for ts in range.step_by(1000) {
            out.extend(engine.observe(
                &dev,
                &state_sample(ts, util, None, Some(link), None),
                Some(&[]),
                None,
                None,
            ));
        }
        out
    };
    // Idle at Gen1: link power management, never a story.
    let out = drive(&mut engine, 0..=120_000, 3.0, (1, 8));
    assert!(
        kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
        "idle downclock is normal"
    );
    // Busy at full generation but x8 against a reported x16 — the measured laptop
    // case: width is never judged, so this is silent.
    let out = drive(&mut engine, 121_000..=300_000, 95.0, (4, 8));
    assert!(
        kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
        "an x8-wired laptop under load is healthy"
    );
    // Busy at Gen2 for 59s, then util drops: the unbroken premise breaks, silent.
    let mut out = drive(&mut engine, 301_000..=359_000, 95.0, (2, 16));
    out.extend(drive(&mut engine, 360_000..=361_000, 20.0, (2, 16)));
    assert!(
        kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
        "59s is under the bar"
    );
    // Busy at Gen2 for a full minute: narrated once, hedged.
    let out = drive(&mut engine, 362_000..=500_000, 95.0, (2, 16));
    let ev = kinds(&out, EventKind::PcieLinkDegraded);
    assert_eq!(ev.len(), 1, "one bad seat narrates once, not every minute");
    assert_eq!(ev[0].confidence, Confidence::Likely);
    assert!(ev[0].title.contains("likely"), "{}", ev[0].title);
    assert!(
        ev[0].title.contains("Gen2 x16") && ev[0].title.contains("supports Gen4"),
        "{}",
        ev[0].title
    );
    // Back at full generation re-arms; a new degraded minute narrates again.
    let mut out = drive(&mut engine, 501_000..=502_000, 95.0, (4, 16));
    out.extend(drive(&mut engine, 503_000..=570_000, 95.0, (3, 16)));
    assert_eq!(kinds(&out, EventKind::PcieLinkDegraded).len(), 1);
}

#[test]
fn pcie_link_check_is_silent_without_a_registered_baseline() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("d".into());
    let mut out = Vec::new();
    for ts in (0..=200_000).step_by(1000) {
        out.extend(engine.observe(
            &dev,
            &state_sample(ts, 95.0, None, Some((1, 4)), None),
            Some(&[]),
            None,
            None,
        ));
    }
    assert!(
        kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
        "no maximum, no claim"
    );
}

// ---- graphics-holder exclusion (IdleGap / HangSuspected / CpuSpillover) ----------
//
// A compositor (gnome-shell, Xorg, a browser's GPU process) holds VRAM all session and
// idles whenever the screen is still. Each test drives the SAME trace twice: with a
// Compute holder it must narrate (so the trace is a real trigger), with that holder
// marked Graphics it must stay silent — removing the `kind != Graphics` filter at any
// of the three sites fails exactly one of these.

fn holder(kind: ProcessKind, mem: u64, cpu: Option<f32>) -> Vec<ProcessSample> {
    vec![ProcessSample {
        kind,
        ..proc_with(4242, "gnome-shell", mem, Some(0.0), cpu)
    }]
}

fn count(out: &[Event], k: EventKind) -> usize {
    out.iter().filter(|e| e.kind == k).count()
}

/// 40 s busy, 15 s idle, recovery — the IdleGap trigger, holder attached throughout.
fn idle_gap_trace(kind: ProcessKind) -> Vec<Event> {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    // The holder WORKS during the busy run (own util 80%) and idles in the gap.
    let busy: Vec<ProcessSample> = holder(kind, 1 << 30, None)
        .into_iter()
        .map(|p| ProcessSample {
            util_pct: Some(80.0),
            ..p
        })
        .collect();
    let p = holder(kind, 1 << 30, None);
    let mut out = drive_opt(&mut engine, &dev, 0..=40_000, Some(80.0), &busy);
    out.extend(drive_opt(&mut engine, &dev, 41_000..=55_000, Some(5.0), &p));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        56_000..=58_000,
        Some(80.0),
        &p,
    ));
    out
}

#[test]
fn idle_gap_never_anchors_on_a_graphics_holder() {
    assert_eq!(
        count(&idle_gap_trace(ProcessKind::Compute), EventKind::IdleGap),
        1,
        "the trace is a real IdleGap trigger for a compute holder"
    );
    assert_eq!(
        count(&idle_gap_trace(ProcessKind::Graphics), EventKind::IdleGap),
        0,
        "a compositor idling on a still screen is not a dataloader stall"
    );
}

/// 11 minutes of a flat-dead device with a ≥1 GiB quiet holder — the hang trigger.
fn hang_trace(kind: ProcessKind) -> Vec<Event> {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let p = holder(kind, 4 << 30, None);
    drive_opt(&mut engine, &dev, 0..=660_000, Some(1.0), &p)
}

#[test]
fn hang_never_anchors_on_a_graphics_holder() {
    assert_eq!(
        count(&hang_trace(ProcessKind::Compute), EventKind::HangSuspected),
        1,
        "the trace is a real hang trigger for a compute holder"
    );
    assert_eq!(
        count(&hang_trace(ProcessKind::Graphics), EventKind::HangSuspected),
        0,
        "gnome-shell holding VRAM at 0% is not 'likely hung'"
    );
}

/// A new 12 GiB holder on an idle GPU with a hot CPU — the spillover trigger.
fn spillover_trace(kind: ProcessKind) -> Vec<Event> {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
    let p = holder(kind, 12 << 30, Some(310.0));
    drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &p)
}

#[test]
fn spillover_never_judges_a_graphics_client() {
    assert_eq!(
        count(
            &spillover_trace(ProcessKind::Compute),
            EventKind::CpuSpillover
        ),
        1,
        "the trace is a real spillover trigger for a compute holder"
    );
    assert_eq!(
        count(
            &spillover_trace(ProcessKind::Graphics),
            EventKind::CpuSpillover
        ),
        0,
        "a graphics client is not a compute job that fell back to the CPU"
    );
}

// ---- cycle-1 grading regressions ---------------------------------------------------

/// The RTX 4090 Laptop power-cap pattern: idle (210 MHz), load arrives and the power cap
/// asserts on the FIRST loaded tick, the episode runs ~1.5 GHz, the job ends and the GPU
/// idles back to 210 MHz as the throttle clears. The old baseline was the pre-throttle
/// (idle) clock, so this narrated the Fact "clocks recovered to 210 MHz".
#[test]
fn throttle_end_never_claims_recovery_off_the_idle_clock() {
    let tick = |ts: u64, util: f32, clock: u32, power: bool| DynamicSample {
        util_pct: Some(util),
        sm_clock_mhz: Some(clock),
        throttle: Some(ThrottleReasons {
            power_cap: power,
            ..Default::default()
        }),
        ..opt_sample(ts, Some(util))
    };
    let run = |end: DynamicSample| -> Event {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        let mut evs = Vec::new();
        evs.extend(engine.observe(&dev, &tick(0, 0.0, 210, false), Some(&[]), None, None));
        evs.extend(engine.observe(
            &dev,
            &tick(1_000, 100.0, 1_500, true),
            Some(&[]),
            None,
            None,
        ));
        evs.extend(engine.observe(
            &dev,
            &tick(2_000, 100.0, 1_620, true),
            Some(&[]),
            None,
            None,
        ));
        evs.extend(engine.observe(&dev, &end, Some(&[]), None, None));
        evs.into_iter()
            .find(|e| e.kind == EventKind::ThrottleEnd)
            .expect("the episode ends")
    };
    // Idle → cap → idle: NOT a recovery, and it says why.
    let e = run(tick(3_000, 0.0, 210, false));
    assert!(!e.evidence.contains("recovered"), "{}", e.evidence);
    assert!(e.evidence.contains("GPU idle"), "{}", e.evidence);
    // The cap lifts while still loaded, clocks above the episode's peak: recovered.
    let e = run(tick(3_000, 100.0, 1_700, false));
    assert!(
        e.evidence.contains("recovered to 1700 MHz under load"),
        "{}",
        e.evidence
    );
    // Still loaded but well below the episode's peak: stated, not "recovered".
    let e = run(tick(3_000, 100.0, 900, false));
    assert!(!e.evidence.contains("recovered"), "{}", e.evidence);
    assert!(
        e.evidence.contains("1620 MHz at the episode's peak"),
        "{}",
        e.evidence
    );
}

/// A stall that ends with the job dying: 45 s at 100% with a 1.2 GiB compute holder, 25 s
/// at 0%, then the holder exits. It used to produce only `process_exited` — the stall was
/// dropped with the holder. Now: one Likely idle_gap (ending at the exit) beside the
/// plain-fact exit, and nothing more afterwards (no double count when util recovers).
#[test]
fn a_stall_ending_in_the_jobs_exit_is_narrated_once_as_likely() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let job = vec![proc_with(4242, "python3", 1_200 << 20, None, None)];
    let mut out = drive_opt(&mut engine, &dev, 0..=45_000, Some(100.0), &job);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        46_000..=70_000,
        Some(0.0),
        &job,
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        71_000..=75_000,
        Some(0.0),
        &[],
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        76_000..=80_000,
        Some(90.0),
        &[],
    ));
    let gaps: Vec<&Event> = out
        .iter()
        .filter(|e| e.kind == EventKind::IdleGap)
        .collect();
    assert_eq!(gaps.len(), 1, "{out:#?}");
    assert_eq!(gaps[0].confidence, Confidence::Likely);
    assert!(gaps[0].title.contains("likely"), "{}", gaps[0].title);
    assert!(
        gaps[0].title.contains("python3 (pid 4242)"),
        "{}",
        gaps[0].title
    );
    assert_eq!(gaps[0].ts_ms, 71_000, "the gap ends at the exit");
    let exits: Vec<&Event> = out
        .iter()
        .filter(|e| e.kind == EventKind::ProcessExited)
        .collect();
    assert_eq!(exits.len(), 1);
    assert_eq!(exits[0].confidence, Confidence::Fact);
    assert!(!exits[0].title.contains("likely"), "the fact stays a fact");

    // A holder that exits after a SHORT trough (under IDLE_GAP_MIN_MS) is no stall.
    let mut engine = EventEngine::new();
    let mut out = drive_opt(&mut engine, &dev, 0..=45_000, Some(100.0), &job);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        46_000..=50_000,
        Some(0.0),
        &job,
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        51_000..=52_000,
        Some(0.0),
        &[],
    ));
    assert_eq!(count(&out, EventKind::IdleGap), 0, "{out:#?}");
}

/// A signal sent from gpuviewer (TUI `K` / GUI actions) is recorded with the exit it
/// caused — never on a recycled pid (start time disagrees), never once expired.
#[test]
fn an_exit_after_a_signal_from_gpuviewer_says_so() {
    let dev = DeviceId("test".into());
    let mut p = proc_with(4242, "python3", 750 << 20, None, None);
    p.start_ms = Some(1_000);
    let run = |note: Option<(Option<u64>, u64)>| -> Event {
        let mut engine = EventEngine::new();
        engine.register_device(dev.clone(), "GPU0".into());
        let mut out = drive_opt(&mut engine, &dev, 0..=3_000, Some(50.0), &[p.clone()]);
        if let Some((start, ts)) = note {
            engine.note_signal(4242, start, "SIGTERM", ts);
        }
        out.extend(drive_opt(&mut engine, &dev, 4_000..=4_000, Some(0.0), &[]));
        out.into_iter()
            .find(|e| e.kind == EventKind::ProcessExited)
            .unwrap()
    };
    let e = run(Some((Some(1_000), 3_500)));
    assert!(
        e.title.contains("after you sent SIGTERM from gpuviewer"),
        "{}",
        e.title
    );
    assert_eq!(e.confidence, Confidence::Fact);
    assert!(
        e.evidence.contains("SIGTERM was delivered"),
        "{}",
        e.evidence
    );
    // A different process behind the same pid (recycled): not attributed.
    assert!(!run(Some((Some(9_999), 3_500))).title.contains("SIGTERM"));
    // No note: the plain exit.
    assert!(!run(None).title.contains("SIGTERM"));
    // A used note re-read from disk (collectors read notes every tick) never attributes
    // a second exit of the same pid.
    let mut engine = EventEngine::new();
    let mut q = p.clone();
    q.start_ms = None;
    let _ = drive_opt(&mut engine, &dev, 0..=1_000, Some(50.0), &[q.clone()]);
    engine.note_signal(4242, None, "SIGTERM", 1_500);
    let first = drive_opt(&mut engine, &dev, 2_000..=2_000, Some(0.0), &[]);
    assert!(first.iter().any(|e| e.title.contains("SIGTERM")));
    let _ = drive_opt(&mut engine, &dev, 3_000..=3_000, Some(0.0), &[q.clone()]);
    engine.note_signal(4242, None, "SIGTERM", 1_500);
    let second = drive_opt(&mut engine, &dev, 4_000..=4_000, Some(0.0), &[]);
    assert!(
        second.iter().all(|e| !e.title.contains("SIGTERM")),
        "{second:#?}"
    );
    // A note older than the TTL: not attributed.
    let mut engine = EventEngine::new();
    let mut out = drive_opt(&mut engine, &dev, 0..=1_000, Some(50.0), &[p.clone()]);
    engine.note_signal(4242, Some(1_000), "SIGKILL", 0);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        SIGNAL_NOTE_TTL_MS + 2_000..=SIGNAL_NOTE_TTL_MS + 2_000,
        Some(0.0),
        &[],
    ));
    assert!(out.iter().all(|e| !e.title.contains("SIGKILL")), "{out:#?}");
}

// ---- idle-gap bystander (cycle-2 grading, reproduced on real hardware: stall2.ndjson) --
//
// A training job (own util ~95%) shares the GPU with a bystander holding ≥256 MiB whose
// own util stays ~0 (a Jupyter kernel, gpuviewer-gui's C+G context). The job stalls,
// then exits. Before: the exit was never narrated as a stall (the bystander was still
// attached, so the job was not the "last holder"), and the next recovery narrated the
// BYSTANDER as "likely a dataloader or checkpoint stall", with a duration running past
// the job's exit.

fn job(util: Option<f32>) -> ProcessSample {
    proc_with(4242, "python3", 6 << 30, util, None)
}

fn bystander() -> ProcessSample {
    proc_with(777, "jupyter-kernel", 300 << 20, Some(0.0), None)
}

#[test]
fn idle_gap_narrates_the_working_job_exit_and_never_blames_a_bystander() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let mut out = drive_opt(
        &mut engine,
        &dev,
        0..=40_000,
        Some(95.0),
        &[job(Some(95.0)), bystander()],
    );
    // The stall: the device idles, the job (no NVML sample = None) stays attached.
    out.extend(drive_opt(
        &mut engine,
        &dev,
        41_000..=60_000,
        Some(1.0),
        &[job(None), bystander()],
    ));
    // The job exits; the bystander stays.
    out.extend(drive_opt(
        &mut engine,
        &dev,
        61_000..=70_000,
        Some(1.0),
        &[bystander()],
    ));
    // Something else drives util back up later — the bystander must not inherit a stall.
    out.extend(drive_opt(
        &mut engine,
        &dev,
        71_000..=75_000,
        Some(90.0),
        &[bystander()],
    ));
    let gaps: Vec<&Event> = out
        .iter()
        .filter(|e| e.kind == EventKind::IdleGap)
        .collect();
    assert_eq!(gaps.len(), 1, "{gaps:#?}");
    let g = gaps[0];
    assert!(g.title.contains("python3 (pid 4242)"), "{}", g.title);
    assert!(!g.title.contains("jupyter"), "{}", g.title);
    assert!(g.title.contains("then it exited"), "{}", g.title);
    assert_eq!(
        g.ts_ms, 61_000,
        "the gap ends at the job's exit, not at recovery"
    );
    assert!(g.evidence.contains("peaked at 95%"), "{}", g.evidence);
    assert!(out
        .iter()
        .all(|e| !(e.kind == EventKind::IdleGap && e.title.contains("jupyter"))));
}

/// The bystander alone through a busy run driven by something it does not attribute
/// (another user's process the scan cannot list): its own util stayed ~0, so a trough
/// is never its stall.
#[test]
fn idle_gap_never_anchors_on_a_holder_whose_own_util_stayed_zero() {
    let mut engine = EventEngine::new();
    let dev = DeviceId("test".into());
    engine.register_device(dev.clone(), "GPU0".into());
    let b = [bystander()];
    let mut out = drive_opt(&mut engine, &dev, 0..=40_000, Some(95.0), &b);
    out.extend(drive_opt(&mut engine, &dev, 41_000..=60_000, Some(1.0), &b));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        61_000..=65_000,
        Some(95.0),
        &b,
    ));
    assert_eq!(count(&out, EventKind::IdleGap), 0, "{out:#?}");
}

/// Without per-process attribution (util None for every process): two holders, one
/// leaves mid-gap — nobody can tell which was the stalled job, so the recovery stays
/// silent; with both staying, the narration names BOTH rather than singling one out.
#[test]
fn unattributed_idle_gap_never_singles_out_a_possible_bystander() {
    let dev = DeviceId("test".into());
    let a = proc_with(1, "trainer", 4 << 30, None, None);
    let b = proc_with(2, "notebook", 1 << 30, None, None);
    let mut engine = EventEngine::new();
    let mut out = drive_opt(
        &mut engine,
        &dev,
        0..=40_000,
        Some(95.0),
        &[a.clone(), b.clone()],
    );
    out.extend(drive_opt(
        &mut engine,
        &dev,
        41_000..=50_000,
        Some(1.0),
        &[a.clone(), b.clone()],
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        51_000..=60_000,
        Some(1.0),
        std::slice::from_ref(&b),
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        61_000..=65_000,
        Some(95.0),
        std::slice::from_ref(&b),
    ));
    assert_eq!(count(&out, EventKind::IdleGap), 0, "{out:#?}");

    let mut engine = EventEngine::new();
    let both = [a, b];
    let mut out = drive_opt(&mut engine, &dev, 0..=40_000, Some(95.0), &both);
    out.extend(drive_opt(
        &mut engine,
        &dev,
        41_000..=55_000,
        Some(1.0),
        &both,
    ));
    out.extend(drive_opt(
        &mut engine,
        &dev,
        56_000..=58_000,
        Some(95.0),
        &both,
    ));
    let g: Vec<&Event> = out
        .iter()
        .filter(|e| e.kind == EventKind::IdleGap)
        .collect();
    assert_eq!(g.len(), 1);
    assert!(
        g[0].title.contains("2 processes stayed attached")
            && g[0].title.contains("trainer (pid 1)")
            && g[0].title.contains("notebook (pid 2)"),
        "{}",
        g[0].title
    );
}

/// Cycle-3 grading: the throttle-start evidence carried only the model's buckets
/// ("power cap"), losing which limiter the driver named (PL1 vs PL2 vs PL4). The names
/// ride in the evidence now; a source that names none adds nothing.
#[test]
fn throttle_start_evidence_names_the_drivers_limiters() {
    let tick = |ts: u64, detail: Option<Vec<String>>, on: bool| DynamicSample {
        throttle: Some(ThrottleReasons {
            power_cap: on,
            other: on,
            ..Default::default()
        }),
        throttle_detail: detail,
        ..opt_sample(ts, Some(90.0))
    };
    let start = |detail: Option<Vec<String>>| -> Event {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        let _ = engine.observe(
            &dev,
            &tick(0, Some(Vec::new()), false),
            Some(&[]),
            None,
            None,
        );
        engine
            .observe(&dev, &tick(1_000, detail, true), Some(&[]), None, None)
            .into_iter()
            .find(|e| e.kind == EventKind::ThrottleStart)
            .expect("the episode starts")
    };
    let e = start(Some(vec![
        "PL2 (burst power limit)".into(),
        "RATL (running-average thermal limit)".into(),
    ]));
    assert!(
        e.evidence.contains(
            "driver reasons: PL2 (burst power limit), RATL (running-average thermal limit)"
        ),
        "{}",
        e.evidence
    );
    for none in [None, Some(Vec::new())] {
        let e = start(none);
        assert!(!e.evidence.contains("driver reasons"), "{}", e.evidence);
    }
}
