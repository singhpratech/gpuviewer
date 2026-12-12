use super::*;

#[test]
fn metric_names_match_the_presence_list() {
    let s = DynamicSample::default();
    let names: Vec<&str> = metric_presence(&s).iter().map(|(m, _)| *m).collect();
    assert_eq!(names, METRICS);
    assert_eq!(field_of("sm clock"), Some("sm_clock_mhz"));
    assert_eq!(field_of("nope"), None);
}

/// Every FIELDS entry names a real sample field: a typo would make an observed cause
/// unreachable. Checked against the serialized sample's keys.
#[test]
fn every_field_is_a_real_sample_key() {
    // Core has no serde_json; the Debug form lists every field name.
    let dbg = format!("{:?}", DynamicSample::default());
    for f in FIELDS {
        assert!(
            dbg.contains(&format!("{f}: ")),
            "{f} is not a DynamicSample field"
        );
    }
}

/// Flipping each field on flips exactly its own presence entry.
#[test]
fn presence_tracks_each_field() {
    let s = DynamicSample {
        rc6_pct: Some(99.0),
        gtt_used_bytes: Some(1),
        mig: Some(Default::default()),
        ..Default::default()
    };
    let p = metric_presence(&s);
    let on: Vec<&str> = p.iter().filter(|(_, ok)| *ok).map(|(m, _)| *m).collect();
    assert_eq!(on, ["gtt used", "rc6", "mig"]);
}

/// Every metric on every backend has a reason, and the specific ones are not the
/// generic fallback (a typo in a metric name would silently fall through).
#[test]
fn every_absence_has_a_reason_and_specific_arms_hit() {
    for b in ["nvidia", "amd", "intel", "wddm", "apple", "mock", "other"] {
        for m in METRICS {
            assert!(!why_absent(b, m).is_empty(), "{b}/{m}");
        }
    }
    assert!(why_absent("intel", "temp").contains("hwmon"));
    assert!(why_absent("intel", "vram used").contains("no VRAM"));
    assert!(why_absent("amd", "encoder").contains("VCN"));
    assert!(why_absent("nvidia", "fan").contains("fan"));
    assert_eq!(why_absent("other", "temp"), "not reported by this source");
}

/// The structural texts must never assert a cause that a running backend can
/// contradict (regrade rows 5/11): no "is off until verified" for Apple (Tiers B/C
/// are live), no "by design" for WDDM (ADAPTERPERFDATA is read), no bare "needs
/// 5.19+" for Intel util on any kernel, no "not exposed" for a GT that may be asleep.
#[test]
fn structural_texts_name_no_false_cause() {
    for m in METRICS {
        let a = why_absent("apple", m);
        assert!(!a.contains("off until"), "apple/{m}: {a}");
        let w = why_absent("wddm", m);
        assert!(!w.contains("by design"), "wddm/{m}: {w}");
    }
    let util = why_absent("intel", "util");
    assert!(
        util.contains("CAP_SYS_PTRACE") && util.contains("two samples"),
        "{util}"
    );
    assert!(!why_absent("intel", "sm clock").contains("not exposed by"));
}

fn with_cause(field: &str, code: &str) -> DynamicSample {
    let mut s = DynamicSample::default();
    s.note_absent(field, code);
    s
}

/// Each observed cause produces the text for THAT cause — the regression for the
/// regrade's false-cause findings.
#[test]
fn observed_causes_override_the_structural_reason() {
    let asleep = with_cause("sm_clock_mhz", cause::GT_ASLEEP);
    assert_eq!(
        why_absent_in("intel", "sm clock", &asleep),
        "GT asleep (RC6) — no clock while idle"
    );
    let unpriv = with_cause("util_pct", cause::NEEDS_PRIVILEGE);
    let t = why_absent_in("intel", "util", &unpriv);
    assert!(
        t.contains("only your own clients") && !t.contains("5.19"),
        "{t}"
    );
    let none = with_cause("engines", cause::NO_CLIENTS);
    assert!(why_absent_in("intel", "engines", &none).contains("no GPU clients"));
    let old = with_cause("util_pct", cause::KERNEL_TOO_OLD);
    assert!(why_absent_in("intel", "util", &old).contains("this kernel is older"));
    let b = with_cause("mem_used_bytes", cause::TIER_B_SILENT);
    assert!(why_absent_in("apple", "vram used", &b).contains("Tier B"));
    let c = with_cause("power_mw", cause::TIER_C_OFF);
    assert!(why_absent_in("apple", "power", &c).contains("unavailable on this Mac"));
    let mig = with_cause("util_pct", cause::MIG_ENABLED);
    assert!(why_absent_in("nvidia", "util", &mig).contains("MIG mode is on"));
    let opt = with_cause("pcie_tx_kb_s", cause::OPT_IN);
    assert!(why_absent_in("nvidia", "pcie throughput", &opt).contains("--pcie-throughput"));
    let igpu = with_cause("temp_c", cause::INTEGRATED);
    assert!(why_absent_in("intel", "temp", &igpu).starts_with("integrated GPU"));
    // An unknown code (newer collector, older viewer) falls back, never invents.
    let future = with_cause("temp_c", "some_future_code");
    assert_eq!(
        why_absent_in("intel", "temp", &future),
        why_absent("intel", "temp")
    );
    // A cause recorded for one field never leaks onto another.
    assert_eq!(
        why_absent_in("intel", "util", &asleep),
        why_absent("intel", "util")
    );
}

#[test]
fn grouping_folds_metrics_sharing_a_reason() {
    let s = DynamicSample {
        util_pct: Some(1.0),
        ..Default::default()
    };
    let g = absent_grouped("intel", &s);
    let hw = g.iter().find(|(r, _)| r.contains("hwmon")).unwrap();
    assert!(hw.1.contains(&"temp") && hw.1.contains(&"power"));
    assert!(
        !g.iter().any(|(_, ms)| ms.contains(&"util")),
        "present is not absent"
    );
    assert!(!g.iter().any(|(_, ms)| ms.contains(&"util engine")));
}

/// Cycle-2 grading: limits NVML exposes without root (power-limit range, target /
/// shutdown temperatures, max clocks, persistence/compute mode) had no row and no
/// absence entry. Each now has a presence slot and a reason on the vendors it
/// applies to — and AMD's "slowdown at" names the critical threshold shown instead.
#[test]
fn every_static_fact_has_a_slot_and_a_reason() {
    let info = StaticInfo {
        id: crate::DeviceId("x".into()),
        vendor: crate::Vendor::Amd,
        name: "x".into(),
        backend: "amd".into(),
        mem_total_bytes: None,
        power_limit_mw: None,
        max_sm_clock_mhz: None,
        temp_slowdown_c: None,
        driver_version: None,
        process_hint: None,
        source_caveat: None,
        pcie_max_gen: None,
        pcie_max_width: None,
        limits: crate::DeviceLimits {
            temp_crit_c: Some(100.0),
            ..Default::default()
        },
    };
    let names: Vec<&str> = static_presence(&info).iter().map(|(m, _)| *m).collect();
    let table: Vec<&str> = STATIC_TABLE.iter().map(|(m, _)| *m).collect();
    assert_eq!(names, table);
    let amd = static_absent_with_reasons("amd", &info);
    let slow = &amd.iter().find(|(m, _)| *m == "slowdown at").unwrap().1;
    assert!(
        slow.contains("no slowdown knee") && slow.contains("critical 100 °C"),
        "{slow}"
    );
    assert!(
        !amd.iter().any(|(m, _)| *m == "critical at"),
        "present is not absent"
    );
    assert!(
        !amd.iter().any(|(m, _)| *m == "persistence mode"),
        "NVIDIA-only"
    );
    let nv = static_absent_with_reasons("nvidia", &info);
    for m in [
        "target temp",
        "shutdown at",
        "power limit range",
        "compute mode",
    ] {
        assert!(nv.iter().any(|(x, w)| *x == m && !w.is_empty()), "{m}");
    }
    assert!(!nv.iter().any(|(m, _)| *m == "critical at"), "amdgpu-only");
    // An observed cause wins over the structural text.
    let mut i2 = info.clone();
    i2.backend = "nvidia".into();
    i2.limits.note_absent("temp_target_c", cause::QUERY_FAILED);
    assert!(why_static_absent_in("nvidia", "target temp", &i2.limits).contains("failed"));
}

/// Cycle-2 grading: a per-process "—" never said why. Every applicable column now
/// has a reason, the observed cause first (NVML's "no sample since the watermark").
#[test]
fn per_process_dashes_carry_a_reason() {
    let mut p = ProcessSample {
        pid: 7,
        ..Default::default()
    };
    p.note_absent("util_pct", cause::NO_UTIL_SAMPLE);
    assert!(why_proc_absent("nvidia", "util_pct", &p).contains("no NVML utilization sample"));
    let rows = proc_absences("nvidia", crate::Vendor::Nvidia, std::slice::from_ref(&p));
    assert!(rows
        .iter()
        .any(|(c, n, t, w)| *c == "util" && *n == 1 && *t == 1 && !w.is_empty()));
    assert!(
        !rows.iter().any(|(c, ..)| *c == "gpu mem (system RAM)"),
        "Intel-only"
    );
    let intel = proc_absences(
        "intel",
        crate::Vendor::Intel,
        std::slice::from_ref(&ProcessSample::default()),
    );
    let vram = intel.iter().find(|(c, ..)| *c == "vram").unwrap();
    assert!(vram.3[0].contains("system RAM"), "{:?}", vram.3);
    for b in ["nvidia", "amd", "intel", "wddm", "mock", "other"] {
        for (_, f) in PROC_COLUMNS {
            assert!(!why_proc_absent(b, f, &ProcessSample::default()).is_empty());
        }
    }
}

/// Vendor-specific readings are not listed as absent on other vendors.
#[test]
fn inapplicable_metrics_are_not_listed_as_absent() {
    let s = DynamicSample::default();
    let intel: Vec<&str> = absent_with_reasons("intel", &s)
        .iter()
        .map(|x| x.0)
        .collect();
    assert!(intel.contains(&"rc6"));
    assert!(!intel.contains(&"bar1 used") && !intel.contains(&"gtt used"));
    let nv: Vec<&str> = absent_with_reasons("nvidia", &s)
        .iter()
        .map(|x| x.0)
        .collect();
    assert!(nv.contains(&"bar1 used") && nv.contains(&"pcie throughput"));
    assert!(!nv.contains(&"pcie rx"), "rx rides with the throughput row");
    assert!(!nv.contains(&"rc6") && !nv.contains(&"media"));
    let amd: Vec<&str> = absent_with_reasons("amd", &s).iter().map(|x| x.0).collect();
    assert!(amd.contains(&"gtt used") && amd.contains(&"ecc corrected"));
}

/// Checklist 3.2/5.4: the chart legend's few words name the SAME cause as the 'i'
/// panel, per observed cause — a privilege wall or a sleeping GT is never "n/a on this
/// device" (the device has those readings).
#[test]
fn short_forms_follow_the_observed_cause() {
    let cases = [
        (
            "intel",
            "sm clock",
            "sm_clock_mhz",
            cause::GT_ASLEEP,
            "GT asleep (RC6)",
        ),
        (
            "intel",
            "util",
            "util_pct",
            cause::NEEDS_PRIVILEGE,
            "needs root (fdinfo)",
        ),
        (
            "intel",
            "engines",
            "engines",
            cause::NEEDS_PRIVILEGE,
            "needs root (fdinfo)",
        ),
        (
            "intel",
            "util",
            "util_pct",
            cause::CLIENT_CHURN,
            "client churn",
        ),
        (
            "intel",
            "util",
            "util_pct",
            cause::NO_CLIENTS,
            "no GPU clients",
        ),
        (
            "intel",
            "util",
            "util_pct",
            cause::KERNEL_TOO_OLD,
            "kernel too old",
        ),
        (
            "intel",
            "temp",
            "temp_c",
            cause::INTEGRATED,
            SHORT_NOT_ON_DEVICE,
        ),
        (
            "intel",
            "power",
            "power_mw",
            cause::FIRST_SAMPLE,
            "first sample",
        ),
        ("nvidia", "util", "util_pct", cause::MIG_ENABLED, "MIG on"),
        ("nvidia", "fan", "fan_pct", cause::NO_FAN, "no fan"),
        (
            "nvidia",
            "sm clock",
            "sm_clock_mhz",
            cause::QUERY_FAILED,
            "query failed",
        ),
        (
            "amd",
            "encoder",
            "encoder_pct",
            cause::COMBINED_IN_MEDIA,
            "in media",
        ),
        (
            "apple",
            "power",
            "power_mw",
            cause::TIER_C_OFF,
            "Tier C off",
        ),
        ("wddm", "temp", "temp_c", cause::PERFDATA_ZERO, "unreported"),
    ];
    for (backend, metric, field, code, want) in cases {
        let s = with_cause(field, code);
        assert_eq!(
            short_why_absent(backend, metric, Some(&s)),
            Some(want),
            "{backend}/{metric}/{code}"
        );
        // The short form names the cause the long text names.
        assert_eq!(
            why_absent_in(backend, metric, &s),
            cause_text(backend, metric, code).unwrap()
        );
    }
    // Without the observed cause the structural reason decides: the PMU wall for Intel
    // video, and NO single cause for Intel util (privilege, churn, or kernel).
    assert_eq!(
        short_why_absent("intel", "encoder", None),
        Some("behind PMU wall")
    );
    assert_eq!(short_why_absent("intel", "util", None), None);
    assert_eq!(short_why_absent("intel", "engines", None), None);
    // iGPU vs a dGPU on an old kernel is unknown without the observed cause.
    assert_eq!(short_why_absent("intel", "temp", None), None);
    // A cause on one field never leaks onto another; an unknown code falls back.
    let asleep = with_cause("sm_clock_mhz", cause::GT_ASLEEP);
    assert_eq!(short_why_absent("intel", "util", Some(&asleep)), None);
    let future = with_cause("encoder_pct", "some_future_code");
    assert_eq!(
        short_why_absent("intel", "encoder", Some(&future)),
        Some("behind PMU wall")
    );
    // A code whose long text does not exist for this backend falls back too (the
    // same gate as `why_absent_in`): NVIDIA never records NEEDS_PRIVILEGE.
    let odd = with_cause("util_pct", cause::NEEDS_PRIVILEGE);
    assert_eq!(
        why_absent_in("nvidia", "util", &odd),
        why_absent("nvidia", "util")
    );
    assert_eq!(
        short_why_absent("nvidia", "util", Some(&odd)),
        Some("not supported")
    );
}

/// Every emitted code has a short form, every short form fits a legend, and "n/a on
/// this device" is said structurally only where the device really has no such reading.
#[test]
fn short_forms_are_short_and_never_a_catch_all() {
    for code in cause::ALL {
        let s = short_cause(code).unwrap_or_else(|| panic!("{code} has no short form"));
        assert!(s.chars().count() <= 24, "{code}: {s}");
    }
    let mut on_device = Vec::new();
    for b in ["nvidia", "amd", "intel", "wddm", "apple", "mock", "other"] {
        for m in METRICS {
            if let Some(s) = short_why_absent(b, m, None) {
                assert!(s.chars().count() <= 24, "{b}/{m}: {s}");
                if s == SHORT_NOT_ON_DEVICE {
                    on_device.push(format!("{b}/{m}"));
                }
            }
        }
    }
    assert_eq!(
        on_device,
        [
            "apple/fan",
            "apple/pcie gen",
            "apple/pcie width",
            "apple/ecc",
            "apple/fan rpm"
        ],
        "the structural device-fact list"
    );
    assert_eq!(short_why_absent("other", "temp", None), None);
}

/// Checklist 5.4 (regression, real RTX 4090 Laptop): NVML answered the row-remapper
/// query with SUCCESS, but the board has no ECC counter, so gpuviewer withholds the
/// count. The reason the doctor / info panel / GUI show must name THAT gate — the old
/// structural text blamed "datacenter boards" for a reading the driver gave. A GeForce
/// sample: ECC unread, remapped rows and retired pages noted `NO_ECC` by the backend.
#[test]
fn a_withheld_remap_count_names_the_ecc_gate_not_the_hardware() {
    let mut s = DynamicSample::default();
    s.note_absent("remapped_rows", cause::NO_ECC);
    s.note_absent("retired_pages", cause::NO_ECC);
    let remap = why_absent_in("nvidia", "remapped rows", &s);
    assert!(
        remap.contains("NVML answers") && remap.contains("no readable ECC counter"),
        "{remap}"
    );
    assert!(!remap.contains("datacenter"), "{remap}");
    let retired = why_absent_in("nvidia", "retired pages", &s);
    // NO_ECC is noted only when NVML answered the query (nvidia.rs), so the text may say
    // so; a board whose page-retirement query is N/A gets NOT_SUPPORTED's text instead.
    assert!(
        retired.contains("no readable ECC counter") && !retired.contains("datacenter"),
        "{retired}"
    );
    assert_eq!(
        short_why_absent("nvidia", "remapped rows", Some(&s)),
        Some("no ECC counter")
    );
    // The doctor / info-panel list carries the same text.
    let listed = absent_with_reasons("nvidia", &s);
    assert!(listed.contains(&("remapped rows", remap)), "{listed:?}");
    // The code never leaks onto a metric it has no text for (falls back, never invents).
    let other = with_cause("fan_pct", cause::NO_ECC);
    assert_eq!(
        why_absent_in("nvidia", "fan", &other),
        why_absent("nvidia", "fan")
    );
}
