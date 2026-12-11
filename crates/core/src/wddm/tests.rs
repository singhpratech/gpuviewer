use super::adapters::{bdf_string, synthetic_device_id, vendor_of};
use super::image_basename;
use super::pdh::{
    adapter_bytes, device_util, engtype_util, item_value_is_trustworthy, parse_instance,
    per_pid_bytes, per_pid_util, status_is_normal_absence, InstanceLuid, ParsedInstance,
    PdhSnapshot, PDH_CSTATUS_INVALID_DATA, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_NO_COUNTER,
    PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_NO_OBJECT, PDH_INVALID_DATA, PDH_MORE_DATA, PDH_NO_DATA,
    PDH_OK, PDH_QUERY_PERF_DATA_TIMEOUT,
};
use crate::model::Vendor;

// ---- counter-instance grammar (string fixtures — these run on every OS) ----

#[test]
fn parse_engine_instance_full_form() {
    // The canonical \GPU Engine(*) instance shape, as Task Manager's data source
    // emits it on real Windows 10/11 machines.
    let p = parse_instance("pid_1234_luid_0x00000000_0x0000C739_phys_0_eng_3_engtype_3D")
        .expect("canonical engine instance must parse");
    assert_eq!(p.pid, Some(1234));
    assert_eq!(p.luid, Some(InstanceLuid(0x0000_0000, 0x0000_C739)));
    assert_eq!(p.phys, Some(0));
    assert_eq!(p.eng, Some(3));
    assert_eq!(p.engtype.as_deref(), Some("3D"));
    assert_eq!(p.part, None);
}

#[test]
fn parse_process_memory_instance_without_engine_tokens() {
    // \GPU Process Memory(*) instances carry pid+luid+phys but no eng/engtype.
    let p = parse_instance("pid_8232_luid_0x00000000_0x0000C32D_phys_0")
        .expect("process-memory instance must parse");
    assert_eq!(p.pid, Some(8232));
    assert_eq!(p.luid, Some(InstanceLuid(0, 0x0000_C32D)));
    assert_eq!(p.phys, Some(0));
    assert_eq!(p.eng, None);
    assert_eq!(p.engtype, None);
}

#[test]
fn parse_adapter_memory_instance_has_no_pid() {
    // \GPU Adapter Memory(*) instances are device-level: luid+phys only.
    let p = parse_instance("luid_0x00000000_0x0000C32D_phys_0")
        .expect("adapter-memory instance must parse");
    assert_eq!(p.pid, None);
    assert_eq!(p.luid, Some(InstanceLuid(0, 0x0000_C32D)));
    assert_eq!(p.phys, Some(0));
}

#[test]
fn parse_part_token_and_multi_word_engtype() {
    // The optional part_N token, and an engtype containing an underscore: engtype is
    // "rest of string", underscores preserved — the engtype set is open (§3.2) and a
    // parser that split it would silently rename future engine types.
    let p =
        parse_instance("pid_4_luid_0x00000000_0x0000ABCD_phys_0_part_1_eng_2_engtype_Video_Decode")
            .expect("part + multi-token engtype must parse");
    assert_eq!(p.part, Some(1));
    assert_eq!(p.eng, Some(2));
    assert_eq!(p.engtype.as_deref(), Some("Video_Decode"));
}

#[test]
fn parse_is_keyword_driven_not_positional() {
    // Decoy for a positional parser: tokens reordered. The grammar is keyword-driven
    // (§3.2), so this still parses — a parser that assumed pid-first would read the
    // luid bytes as a pid here.
    let p = parse_instance("luid_0x00000000_0x0000C739_pid_77_phys_0")
        .expect("keyword-driven grammar must accept reordered tokens");
    assert_eq!(p.pid, Some(77));
    assert_eq!(p.luid, Some(InstanceLuid(0, 0xC739)));
}

#[test]
fn parse_rejects_malformed_decoys() {
    // Each decoy is a string a wrong code path would happily mis-parse. Refusing to
    // guess means the instance counts as unattributed — never a wrong attribution.
    for (decoy, why) in [
        ("", "empty string"),
        ("_Total", "classic non-GPU PDH instance name"),
        ("Processor Information", "non-GPU object instance"),
        ("pid_12x4_luid_0x0_0x1_phys_0", "non-numeric pid"),
        ("pid_1234_luid_0x00000000", "luid missing its second DWORD"),
        (
            "pid_1234_luid_00000000_0000C739_phys_0",
            "luid parts without 0x prefix",
        ),
        ("pid_luid_0x0_0x1", "keyword where a value belongs"),
        (
            "pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_",
            "empty engtype",
        ),
        ("pid_1234_bogus_7", "unknown keyword"),
        (
            "pid_1234_luid_0x123456789_0x1_phys_0",
            "luid DWORD wider than 32 bits",
        ),
        ("___", "nothing but separators"),
    ] {
        assert_eq!(
            parse_instance(decoy),
            None,
            "must reject: {why} ({decoy:?})"
        );
    }
}

#[test]
fn luid_matching_verifies_both_parts_in_either_order() {
    // The printed HighPart/LowPart order is inferred from observation, not
    // documented — so matching accepts either order but always verifies BOTH parts.
    let l = InstanceLuid(0x0000_0000, 0x0000_C739);
    assert!(l.matches(0, 0xC739), "observed order must match");
    assert!(
        InstanceLuid(0x0000_C739, 0x0000_0000).matches(0, 0xC739),
        "swapped printed order must also match (both parts verified)"
    );
    assert!(!l.matches(0, 0xC740), "one wrong part must not match");
    assert!(!l.matches(1, 0xC739), "one wrong part must not match");
    // HighPart is a signed LONG: a negative bit-pattern must round-trip.
    assert!(InstanceLuid(0xFFFF_FFFF, 0x10).matches(-1, 0x10));
}

// ---- aggregation math (scripted snapshots — any OS) ----

/// Engine-utilization reading fixture: (pid, luid, eng, engtype, value).
fn eng(pid: u32, luid: (u32, u32), engn: u32, ty: &str, v: f64) -> (ParsedInstance, f64) {
    (
        ParsedInstance {
            pid: Some(pid),
            luid: Some(InstanceLuid(luid.0, luid.1)),
            phys: Some(0),
            part: None,
            eng: Some(engn),
            engtype: Some(ty.into()),
        },
        v,
    )
}

/// Memory reading fixture: (pid or device-level, luid, bytes).
fn memr(pid: Option<u32>, luid: (u32, u32), v: f64) -> (ParsedInstance, f64) {
    (
        ParsedInstance {
            pid,
            luid: Some(InstanceLuid(luid.0, luid.1)),
            phys: Some(0),
            ..Default::default()
        },
        v,
    )
}

const LUID_A: (u32, u32) = (0, 0xC739);
const LUID_B: (u32, u32) = (0, 0xBEEF);

#[test]
fn device_util_headline_is_busiest_engine_after_pid_sum() {
    // eng0/3D: 30+25=55 across two pids; eng1/Copy: 70 — headline must be the
    // busiest single ENGINE (Task-Manager-comparable), not the busiest pid or a
    // device-wide sum.
    let readings = vec![
        eng(1, LUID_A, 0, "3D", 30.0),
        eng(2, LUID_A, 0, "3D", 25.0),
        eng(1, LUID_A, 1, "Copy", 70.0),
    ];
    let h = device_util(&readings, 0, 0xC739).expect("matching instances → headline");
    assert_eq!(h.engtype, "Copy");
    assert_eq!(h.pct, 70.0);
}

#[test]
fn device_util_preserves_nocap100_sums_over_100() {
    // PDH_FMT_NOCAP100 semantics: a per-engine sum across pids may exceed 100 from
    // sampling skew. Capping would be a silent lie (§3.2) — the value passes through.
    let readings = vec![eng(1, LUID_A, 0, "3D", 60.0), eng(2, LUID_A, 0, "3D", 55.0)];
    let h = device_util(&readings, 0, 0xC739).unwrap();
    assert_eq!(h.pct, 115.0, "NOCAP100 sums must not be clamped to 100");
}

#[test]
fn luid_grouping_excludes_other_adapters() {
    // A second adapter's 99%-busy engine must not leak into adapter A's headline.
    let readings = vec![eng(1, LUID_A, 0, "3D", 40.0), eng(9, LUID_B, 0, "3D", 99.0)];
    let h = device_util(&readings, 0, 0xC739).unwrap();
    assert_eq!(h.pct, 40.0);
    // And adapter B sees only its own.
    let h = device_util(&readings, 0, 0xBEEF).unwrap();
    assert_eq!(h.pct, 99.0);
}

#[test]
fn unmatched_luid_instances_are_unattributed() {
    // No reading matches the queried adapter: everything is "unattributed" — None /
    // empty, never a guessed attribution (§3.2).
    let readings = vec![eng(1, LUID_A, 0, "3D", 40.0)];
    assert_eq!(device_util(&readings, 7, 0x1234), None);
    assert!(per_pid_util(&readings, 7, 0x1234).is_empty());
    let mem = vec![memr(Some(1), LUID_A, 1024.0)];
    assert!(per_pid_bytes(&mem, 7, 0x1234).is_empty());
    assert_eq!(adapter_bytes(&mem, 7, 0x1234), None);
}

#[test]
fn engtype_sums_for_encoder_decoder_and_absent_is_none() {
    let readings = vec![
        // Two VideoEncode engines: eng4 sums to 30+20=50, eng5 holds 60 → max 60.
        eng(1, LUID_A, 4, "VideoEncode", 30.0),
        eng(2, LUID_A, 4, "VideoEncode", 20.0),
        eng(3, LUID_A, 5, "VideoEncode", 60.0),
        eng(1, LUID_A, 0, "3D", 90.0),
    ];
    assert_eq!(
        engtype_util(&readings, 0, 0xC739, "VideoEncode"),
        Some(60.0)
    );
    // Engtype matching is by name, case-insensitively — the set is open (§3.2).
    assert_eq!(
        engtype_util(&readings, 0, 0xC739, "videoencode"),
        Some(60.0)
    );
    // No VideoDecode engine on this GPU: None, never a fabricated 0 (§3.4).
    assert_eq!(engtype_util(&readings, 0, 0xC739, "VideoDecode"), None);
}

#[test]
fn per_pid_util_is_max_across_engines_and_names_the_busiest() {
    let readings = vec![
        eng(1, LUID_A, 0, "3D", 30.0),
        eng(1, LUID_A, 1, "Copy", 70.0),
        eng(2, LUID_A, 6, "Cuda", 15.0),
    ];
    let m = per_pid_util(&readings, 0, 0xC739);
    let p1 = &m[&1];
    // Max-across-engines is the Task-Manager-comparable number; the engine name
    // travels with it so the UI can say WHICH engine made the claim.
    assert_eq!(p1.pct, 70.0);
    assert_eq!(p1.busiest_engtype, "Copy");
    assert!(!p1.compute_hint);
    // Cuda/Compute engtype presence is the (heuristic-only) compute upgrade signal.
    assert!(m[&2].compute_hint);
}

#[test]
fn per_pid_dedicated_bytes_join_by_pid() {
    let readings = vec![
        memr(Some(8232), LUID_A, 1_073_741_824.0),
        memr(Some(444), LUID_A, 52_428_800.0),
        memr(Some(8232), LUID_B, 999.0), // other adapter — excluded
    ];
    let m = per_pid_bytes(&readings, 0, 0xC739);
    assert_eq!(m.get(&8232), Some(&1_073_741_824));
    assert_eq!(m.get(&444), Some(&52_428_800));
    assert_eq!(m.len(), 2);
}

#[test]
fn adapter_bytes_sums_this_adapters_instances_only() {
    // Linked adapters can expose one instance per phys for the same LUID — they sum.
    let a_phys1 = {
        let mut r = memr(None, LUID_A, 1_000.0);
        r.0.phys = Some(1);
        r
    };
    let readings = vec![
        memr(None, LUID_A, 2_147_483_648.0),
        a_phys1,
        memr(None, LUID_B, 7.0),
    ];
    assert_eq!(adapter_bytes(&readings, 0, 0xC739), Some(2_147_484_648));
}

#[test]
fn absent_counters_yield_empty_aggregation() {
    // THE GPU-less CI runner case (§3.2): no GPU Engine object exists, the snapshot
    // is honestly empty, and every aggregate is None/empty — a normal outcome a
    // future refactor must not turn into an error.
    let snap = PdhSnapshot::default();
    assert_eq!(device_util(&snap.engine_util, 0, 0xC739), None);
    assert_eq!(
        engtype_util(&snap.engine_util, 0, 0xC739, "VideoEncode"),
        None
    );
    assert!(per_pid_util(&snap.engine_util, 0, 0xC739).is_empty());
    assert!(per_pid_bytes(&snap.proc_dedicated, 0, 0xC739).is_empty());
    assert_eq!(adapter_bytes(&snap.adapter_dedicated, 0, 0xC739), None);
}

#[test]
fn pdh_absence_status_codes_are_normal_outcomes() {
    // The §3.2 absence-is-normal table, pinned: each code maps to None + at most one
    // self-honesty event upstream — never an error.
    for code in [
        PDH_CSTATUS_NO_OBJECT,       // no WDDM 2.0 GPU — GPU-less CI runners
        PDH_CSTATUS_NO_COUNTER,      // object without this counter
        PDH_CSTATUS_NO_INSTANCE,     // nothing currently touches the GPU
        PDH_NO_DATA,                 // first collection
        PDH_CSTATUS_INVALID_DATA,    // per-item first-sample
        PDH_INVALID_DATA,            // query-level first-sample
        PDH_QUERY_PERF_DATA_TIMEOUT, // transient provider miss, NOT device_lost
    ] {
        assert!(
            status_is_normal_absence(code),
            "0x{code:08X} is a normal absence, not an error"
        );
    }
    // Success and "more data" are not absences — a classifier that swallowed them
    // would hide real values.
    assert!(!status_is_normal_absence(PDH_OK));
    assert!(!status_is_normal_absence(PDH_MORE_DATA));
    // Per-item trust gate: only VALID (0) and NEW_DATA pass.
    assert!(item_value_is_trustworthy(PDH_OK));
    assert!(item_value_is_trustworthy(PDH_CSTATUS_NEW_DATA));
    assert!(!item_value_is_trustworthy(PDH_CSTATUS_INVALID_DATA));
}

// ---- identity (any OS) ----

#[test]
fn bdf_string_matches_collector_normalization() {
    // Must be byte-identical to what normalize_pci_id produces from NVML's form —
    // that equality IS the cross-backend dedupe (§2.5). Domain is the literal 0000:
    // D3DKMT has no domain field and client Windows is effectively domain 0.
    assert_eq!(bdf_string(1, 0, 0).as_deref(), Some("0000:01:00.0"));
    // Lowercase hex, zero-padded 2/2/1 — same shape as sysfs/NVML-normalized ids.
    assert_eq!(bdf_string(0x0A, 2, 0).as_deref(), Some("0000:0a:02.0"));
    assert_eq!(bdf_string(0xFF, 0x1F, 7).as_deref(), Some("0000:ff:1f.7"));
    // Values a PCI BDF cannot express mean the thunk returned something we do not
    // understand — None (synthetic fallback), never a fabricated plausible address.
    assert_eq!(bdf_string(0x100, 0, 0), None);
    assert_eq!(bdf_string(0, 0x20, 0), None);
    assert_eq!(bdf_string(0, 0, 8), None);
}

#[test]
fn synthetic_id_refuses_pci_shape() {
    // The fallback id must NOT parse as a PCI address: normalize_pci_id requires a
    // hex first segment, and "wddm" is not hex — so the collector never dedupes it
    // (listing a device twice beats wrongly merging two, §3.1).
    let id = synthetic_device_id(0x10DE, 0x2684, 0);
    assert_eq!(id, "wddm:10de:2684:0");
    let first_segment = id.split(':').next().unwrap();
    assert!(
        first_segment.bytes().any(|b| !b.is_ascii_hexdigit()),
        "first segment must not be pure hex, or it could dedupe as PCI: {id}"
    );
}

#[test]
fn vendor_of_maps_pci_vendor_ids() {
    assert_eq!(vendor_of(0x10DE), Vendor::Nvidia);
    assert_eq!(vendor_of(0x1002), Vendor::Amd);
    assert_eq!(vendor_of(0x8086), Vendor::Intel);
    // 0x1414 (Microsoft) adapters are software and skipped before vendor mapping;
    // anything unrecognized renders as the honest generic "GPU".
    assert_eq!(vendor_of(0x1414), Vendor::Unknown);
    assert_eq!(vendor_of(0xABCD), Vendor::Unknown);
}

#[test]
fn adapter_perfdata_decodes_units_and_refuses_unreported_zeros() {
    use super::adapters::{decode_perf, PerfData};
    use crate::absence::cause;
    // Full answer: deci-°C → °C, Hz → MHz, a real fan RPM.
    let r = decode_perf(Some(&PerfData {
        temperature_deci_c: 655,
        fan_rpm: 1_420,
        memory_frequency_hz: 1_250_000_000,
        max_fan_rpm: Some(3_300),
    }));
    assert_eq!(
        (r.temp_c, r.fan_rpm, r.mem_clock_mhz),
        (Some(65.5), Some(1_420), Some(1_250))
    );
    assert!(r.causes.is_empty());
    // A zero-RPM board at idle: 0 IS a reading when the caps report a fan.
    let r = decode_perf(Some(&PerfData {
        temperature_deci_c: 400,
        fan_rpm: 0,
        memory_frequency_hz: 0,
        max_fan_rpm: Some(3_300),
    }));
    assert_eq!(r.fan_rpm, Some(0));
    assert_eq!(r.mem_clock_mhz, None);
    assert_eq!(r.causes, vec![("mem_clock_mhz", cause::PERFDATA_ZERO)]);
    // An iGPU driver that answers with zeros: nothing is claimed, each zero named.
    let r = decode_perf(Some(&PerfData::default()));
    assert_eq!((r.temp_c, r.fan_rpm, r.mem_clock_mhz), (None, None, None));
    assert_eq!(r.causes.len(), 3);
    assert!(r.causes.iter().all(|(_, c)| *c == cause::PERFDATA_ZERO));
    // No answer at all: the cause says the driver does not implement it.
    let r = decode_perf(None);
    assert_eq!((r.temp_c, r.fan_rpm, r.mem_clock_mhz), (None, None, None));
    assert!(r
        .causes
        .iter()
        .all(|(_, c)| *c == cause::PERFDATA_UNAVAILABLE));
    // Garbage words are refused, never clamped.
    let r = decode_perf(Some(&PerfData {
        temperature_deci_c: u32::MAX,
        fan_rpm: u32::MAX,
        memory_frequency_hz: u64::MAX,
        max_fan_rpm: Some(3_000),
    }));
    assert_eq!((r.temp_c, r.fan_rpm, r.mem_clock_mhz), (None, None, None));
}

#[test]
fn image_basename_trims_both_separator_kinds() {
    // Same trim rule as nvidia.rs: Windows paths use `\`, other sources may use `/`.
    assert_eq!(image_basename(r"C:\Windows\System32\dwm.exe"), "dwm.exe");
    assert_eq!(image_basename("/usr/bin/python3"), "python3");
    assert_eq!(image_basename("bare.exe"), "bare.exe");
    // A path ending in a separator must not yield an empty name — nor keep the whole
    // path (a cut NVML name once kept the user's home directory).
    assert_eq!(image_basename(r"C:\odd\"), "odd");
    assert_eq!(image_basename(r"C:\Users\alice\proj\"), "proj");
    assert_eq!(image_basename(r"C:\Users\alice\app.exe"), "app.exe");
    assert_eq!(image_basename(r"\"), r"\");
}
