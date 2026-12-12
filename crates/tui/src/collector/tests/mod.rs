//! Collector tests: shared sample/frame builders here, one file per concern below.

use super::*;
use gpuviewer_core::{BackendError, ProcessKind, ThrottleReasons, Vendor};
use gpuviewer_history::Tier;

mod backoff;
mod faults;
mod recording;
mod sink;
mod stalls;
use faults::flaky_engine;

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
        mem_bw_util_pct: None,
        gpu_sysmem_bytes: None,
        absence: None,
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
                limits: Default::default(),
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
