use super::*;
use gpuviewer_core::{EventKind, ThrottleReasons, Vendor};
use gpuviewer_history::{Recorder, SqliteStore};

/// PCIe throughput is opt-in: off by default, on from the config key or the flag
/// (the flag can only turn it on — there is no `--no-pcie-throughput`).
#[test]
fn pcie_throughput_is_opt_in_from_flag_or_config() {
    let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let off = parse_args(Args::default(), argv(&["--json"]).into_iter()).unwrap();
    assert!(!off.pcie_throughput);
    let on = parse_args(Args::default(), argv(&["--pcie-throughput"]).into_iter()).unwrap();
    assert!(on.pcie_throughput);
    let cfg = config::Config {
        pcie_throughput: Some(true),
        ..Default::default()
    };
    assert!(args_from_config(&cfg).pcie_throughput);
    let cfg = config::Config {
        pcie_throughput: Some(false),
        ..Default::default()
    };
    assert!(!args_from_config(&cfg).pcie_throughput);
    assert!(config_report(&cfg, None, None).contains("pcie_throughput = false"));
}

// ---- report formatting against an inline-seeded store ----

fn scratch_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "gpuviewer-report-test-{}-{n}.db",
        std::process::id()
    ))
}

fn cleanup(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    for ext in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_os_string();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
}

fn full_sample(
    ts_ms: u64,
    util: f32,
    throttle: Option<ThrottleReasons>,
) -> gpuviewer_core::DynamicSample {
    gpuviewer_core::DynamicSample {
        ts_ms,
        util_pct: Some(util),
        util_engine: None,
        mem_used_bytes: Some(8 * 1024 * 1024 * 1024),
        power_mw: Some(200_000),
        temp_c: Some(70.0),
        fan_pct: Some(50.0),
        sm_clock_mhz: Some(1800),
        mem_clock_mhz: Some(9000),
        encoder_pct: None,
        decoder_pct: None,
        throttle,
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

#[test]
fn report_digest_has_header_summary_and_events() {
    let path = scratch_path();
    let (store, _) = SqliteStore::open(&path).unwrap();
    let dev = DeviceId("0000:01:00.0".into());
    // Seed via the real Recorder so the rollup path is exercised end to end.
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(&dev, "Test GPU 9000", Vendor::Nvidia, Some(24 << 30))
        .unwrap();

    let thermal = ThrottleReasons {
        thermal: true,
        ..Default::default()
    };
    // Four frames in bucket [0,10s); TWO throttled — one bucket with throttling, so a
    // summary that sums per-bucket sample counts instead of counting buckets reads 2,
    // not 1. Then a frame in the next bucket to force the completed bucket to flush.
    rec.observe(&dev, &full_sample(1_000, 40.0, Default::default()), &[]);
    rec.observe(&dev, &full_sample(2_000, 80.0, Some(thermal)), &[]);
    rec.observe(&dev, &full_sample(3_000, 45.0, Some(thermal)), &[]);
    rec.observe(&dev, &full_sample(9_000, 60.0, Default::default()), &[]);
    rec.observe(&dev, &full_sample(11_000, 5.0, Default::default()), &[]);
    rec.flush();

    rec.record_events(&[
        Event {
            ts_ms: 5_000,
            device: dev.clone(),
            kind: EventKind::ThrottleStart,
            severity: Severity::Warning,
            confidence: Confidence::Fact,
            title: "GPU0 began throttling (thermal) — clocks 2520->1815 MHz".into(),
            evidence: "throttle bits: [thermal]; 84C".into(),
        },
        Event {
            ts_ms: 6_000,
            device: dev.clone(),
            kind: EventKind::VramPressure,
            severity: Severity::Warning,
            confidence: Confidence::Likely,
            title: "GPU0 VRAM 90% and climbing — likely full in ~5 min".into(),
            evidence: "slope".into(),
        },
    ]);

    let text = build_report(rec.store(), 0, 20_000).unwrap();

    // Header counts both events and splits fact vs inference.
    assert!(
        text.contains("1 facts, 1 inferences"),
        "header miscounts confidence:\n{text}"
    );
    assert!(
        text.starts_with("gpuviewer report —"),
        "missing header:\n{text}"
    );
    assert!(
        text.contains("GPU0 (Test GPU 9000)"),
        "device summary missing:\n{text}"
    );
    // 1m tier folds all five frames in the minute: (40+80+45+60+5)/5 = 46 → 46%. A broken
    // average (e.g. over bucket count vs present-count, or wrong tier) would not read 46.
    assert!(text.contains("util avg 46%"), "util average wrong:\n{text}");
    assert!(
        text.contains("util avg 46% / max 80%"),
        "util max wrong:\n{text}"
    );
    // One bucket had throttling (two throttled frames within it). Summing the per-bucket
    // sample counts would read 2 — the decoy that catches a count/sum mixup.
    assert!(
        text.contains("throttle buckets 1"),
        "throttle bucket count wrong:\n{text}"
    );
    // Event rows: a fact plainly, an inference flagged [likely].
    assert!(
        text.contains("WARN  [fact]") && text.contains("began throttling (thermal)"),
        "fact event row missing/mislabeled:\n{text}"
    );
    assert!(
        text.contains("[likely]") && text.contains("likely full in"),
        "inference row must be marked [likely]:\n{text}"
    );
    // Footer mentions retention.
    assert!(
        text.contains("retention:"),
        "missing retention footer:\n{text}"
    );

    drop(rec);
    cleanup(&path);
}

#[test]
fn report_empty_store_says_so() {
    let path = scratch_path();
    let (store, _) = SqliteStore::open(&path).unwrap();
    let text = build_report(&store, 0, 1_000_000).unwrap();
    assert!(
        text.contains("no recorded history in this window"),
        "empty store must say so exactly:\n{text}"
    );
    drop(store);
    cleanup(&path);
}

/// Seed one device with frames whose throttle state is `throttle` (each frame), then
/// return both report renderings.
fn report_with_throttle(throttle: Option<ThrottleReasons>) -> (String, serde_json::Value) {
    let path = scratch_path();
    let (store, _) = SqliteStore::open(&path).unwrap();
    let dev = DeviceId("0000:01:00.0".into());
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(24 << 30))
        .unwrap();
    for ts in [1_000, 2_000, 11_000, 21_000] {
        rec.observe(&dev, &full_sample(ts, 50.0, throttle), &[]);
    }
    rec.flush();
    let text = build_report(rec.store(), 0, 60_000).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&build_report_json(rec.store(), 0, 60_000).unwrap()).unwrap();
    drop(rec);
    cleanup(&path);
    (text, json)
}

/// A source that can never read the throttle bitmask (WDDM, Apple, NOT_SUPPORTED)
/// must not report "throttle buckets 0" — that is an all-clear nobody observed.
#[test]
fn report_says_unobservable_throttle_instead_of_zero() {
    let (text, json) = report_with_throttle(None);
    assert!(
        text.contains("throttle not observable on this source"),
        "unobservable throttle must say so:\n{text}"
    );
    assert!(!text.contains("throttle buckets 0"), "{text}");
    let d = &json["devices"][0];
    assert!(d["throttle_buckets"].is_null(), "{json}");
    assert_eq!(d["throttle_observed_buckets"], 0);
}

/// The observed all-clear still reads as a real zero.
#[test]
fn report_says_zero_throttle_when_observed_clear() {
    let (text, json) = report_with_throttle(Some(ThrottleReasons::default()));
    assert!(text.contains("throttle buckets 0"), "{text}");
    let d = &json["devices"][0];
    assert_eq!(d["throttle_buckets"], 0);
    assert!(d["throttle_observed_buckets"].as_u64().unwrap() > 0);
}

/// Schema v5 after the fact: a recorded ECC rise and the BAR1 peak reach both report
/// renderings; a source that never read them adds nothing to the text and `null`s to
/// the JSON (an absent ECC counter is not "0 errors").
#[test]
fn report_carries_recorded_ecc_and_bar1_and_omits_what_was_never_read() {
    let path = scratch_path();
    let (store, _) = SqliteStore::open(&path).unwrap();
    let dev = DeviceId("0000:01:00.0".into());
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(24 << 30))
        .unwrap();
    // Three minutes: the report prefers the 1m tier, whose buckets keep the max.
    for (ts, ecc) in [(1_000, 2), (61_000, 2), (121_000, 5)] {
        let mut s = full_sample(ts, 50.0, None);
        s.ecc_uncorrected = Some(ecc);
        s.bar1_used_bytes = Some(9 << 20);
        rec.observe(&dev, &s, &[]);
    }
    rec.flush();
    let text = build_report(rec.store(), 0, 180_000).unwrap();
    assert!(text.contains(", ECC uncorr. 2→5 (+3)"), "{text}");
    assert!(text.contains(", BAR1 peak 9 MiB"), "{text}");
    assert!(
        !text.contains("GTT") && !text.contains("ECC corr."),
        "{text}"
    );
    let json: serde_json::Value =
        serde_json::from_str(&build_report_json(rec.store(), 0, 180_000).unwrap()).unwrap();
    let d = &json["devices"][0];
    assert_eq!(
        (
            d["ecc_uncorrected_first"].clone(),
            d["ecc_uncorrected_max"].clone()
        ),
        (2.into(), 5.into())
    );
    assert_eq!(d["bar1_used_max_bytes"], 9u64 << 20);
    assert!(d["gtt_used_max_bytes"].is_null() && d["ecc_corrected_max"].is_null());
    drop(rec);
    cleanup(&path);
    // A source without the readings: no tail at all.
    let (text, json) = report_with_throttle(None);
    assert!(!text.contains("ECC") && !text.contains("BAR1"), "{text}");
    assert!(json["devices"][0]["ecc_uncorrected_max"].is_null());
}

/// Cycle-1 grading: `util avg` was an UNWEIGHTED mean of bucket averages (a 1-frame
/// partial bucket counted as much as a full one: 42% printed against a true 55.7%), and
/// `mem max` was the max of bucket AVERAGES, hiding a short spike. Both are numbers
/// shown as facts, in text and JSON.
#[test]
fn report_weights_util_by_frames_and_peaks_memory_by_max() {
    let path = scratch_path();
    let (store, _) = SqliteStore::open(&path).unwrap();
    let dev = DeviceId("0000:01:00.0".into());
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(24 << 30))
        .unwrap();
    // Minute 0: nine frames at 60%, one of them a 12 GiB spike over an 8 GiB baseline.
    for i in 0..9u64 {
        let mut s = full_sample(1_000 + i * 5_000, 60.0, Some(ThrottleReasons::default()));
        if i == 4 {
            s.mem_used_bytes = Some(12 << 30);
        }
        rec.observe(&dev, &s, &[]);
    }
    // Minute 1: one frame at 0% (the session's last second).
    rec.observe(
        &dev,
        &full_sample(61_000, 0.0, Some(ThrottleReasons::default())),
        &[],
    );
    rec.flush();
    let text = build_report(rec.store(), 0, 180_000).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&build_report_json(rec.store(), 0, 180_000).unwrap()).unwrap();
    drop(rec);
    cleanup(&path);
    let d = &json["devices"][0];
    // (9×60 + 1×0) / 10 = 54, never (60 + 0) / 2 = 30.
    let avg = d["util_avg_pct"].as_f64().unwrap();
    assert!(
        (avg - 54.0).abs() < 0.01,
        "weighted mean, got {avg}: {json}"
    );
    assert!(text.contains("util avg 54%"), "{text}");
    assert_eq!(d["mem_max_bytes"].as_u64(), Some(12 << 30), "{json}");
    assert!(text.contains("mem max 12.0 GiB"), "{text}");
}

/// Ship review (cycle 4, rows 3.1/3.2): the RTX 4090 Laptop's row remapper answers
/// without ECC, so a GeForce recording now holds "remapped rows 0". The digest prints
/// that count, tagged "(no ECC counter)" when the window recorded no ECC counter — a
/// zero there is the driver's count, not a memory-health check; beside ECC it is bare.
#[test]
fn report_tags_remapped_rows_recorded_without_ecc() {
    let geforce = report::HealthSummary {
        remapped_rows: Some(0),
        ..Default::default()
    };
    assert_eq!(geforce.text(), ", remapped rows 0 (no ECC counter)");
    let datacenter = report::HealthSummary {
        ecc_uncorr: Some((0, 0)),
        remapped_rows: Some(2),
        ..Default::default()
    };
    assert_eq!(datacenter.text(), ", ECC uncorr. 0, remapped rows 2");
}
