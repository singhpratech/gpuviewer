use super::{
    classify_driver_model_err, explicit_lib_path_for, field_temp_c, is_wsl, map_throttle,
    pstate_index, should_retry_v2, used_gpu_memory_bytes, windows_process_hint,
    windows_source_caveat, DriverModelClass, NvmlError, NvmlThrottle, PdhAttribution,
    PerformanceState, SampleValue, UsedGpuMemory,
};

#[test]
fn mig_state_reports_pending_only_when_it_differs() {
    use super::{mig_state, MigInstance};
    let inst = || {
        Some(vec![MigInstance {
            index: 0,
            name: Some("1g.10gb".into()),
            mem_used_bytes: Some(1),
            mem_total_bytes: Some(10),
        }])
    };
    let on = mig_state(1, 1, inst());
    assert!(on.enabled && on.pending_enabled.is_none());
    assert_eq!(on.instances.as_ref().map(Vec::len), Some(1));
    // Off now, on after the next reset: says so; an instance list is never claimed
    // for a GPU whose MIG mode is off.
    let flip = mig_state(0, 1, inst());
    assert_eq!((flip.enabled, flip.pending_enabled), (false, Some(true)));
    assert_eq!(flip.instances, None);
}

#[test]
fn nvlink_probe_stops_at_the_first_refused_link() {
    use super::nvlink_states;
    // No NVLink: link 0 refused → None, never an empty list.
    assert_eq!(nvlink_states(|_| None), None);
    // Two links, the second down; link 2 refused ends the probe.
    let v = nvlink_states(|l| match l {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    })
    .unwrap();
    assert_eq!(v.len(), 2);
    assert!(v[0].active && !v[1].active && v[1].link == 1);
    // Bounded by NVML's maximum even if every probe answers.
    assert_eq!(nvlink_states(|_| Some(true)).unwrap().len(), 18);
}

#[test]
fn error_cause_separates_not_supported_from_failures() {
    use super::error_cause;
    use crate::absence::cause;
    assert_eq!(error_cause(&NvmlError::NotSupported), None);
    assert_eq!(
        error_cause(&NvmlError::FailedToLoadSymbol("x".into())),
        Some(cause::DRIVER_TOO_OLD)
    );
    assert_eq!(error_cause(&NvmlError::GpuLost), Some(cause::QUERY_FAILED));
    assert_eq!(error_cause(&NvmlError::Unknown), Some(cause::QUERY_FAILED));
}

#[test]
fn pstate_maps_to_its_index_and_unknown_is_none() {
    assert_eq!(pstate_index(PerformanceState::Zero), Some(0));
    assert_eq!(pstate_index(PerformanceState::Eight), Some(8));
    assert_eq!(pstate_index(PerformanceState::Fifteen), Some(15));
    // NVML_PSTATE_UNKNOWN is no reading — never a guessed P-state.
    assert_eq!(pstate_index(PerformanceState::Unknown), None);
}

#[test]
fn memory_temp_field_accepts_every_value_type_and_refuses_junk() {
    assert_eq!(field_temp_c(&SampleValue::U32(78)), Some(78.0));
    assert_eq!(field_temp_c(&SampleValue::U64(80)), Some(80.0));
    assert_eq!(field_temp_c(&SampleValue::I64(81)), Some(81.0));
    assert_eq!(field_temp_c(&SampleValue::F64(79.5)), Some(79.5));
    // 0 is the "no sensor" filler some boards return; negatives and absurd values
    // are not temperatures.
    assert_eq!(field_temp_c(&SampleValue::U32(0)), None);
    assert_eq!(field_temp_c(&SampleValue::I64(-5)), None);
    assert_eq!(field_temp_c(&SampleValue::U32(4_000_000)), None);
    assert_eq!(field_temp_c(&SampleValue::F64(f64::NAN)), None);
}

#[test]
fn is_wsl_matches_real_kernel_release_strings() {
    // Current WSL2 naming and the WSL1-era capital-M variant must both match.
    assert!(is_wsl("5.15.167.4-microsoft-standard-WSL2"));
    assert!(is_wsl("4.4.0-19041-Microsoft"));
    // Regular distro kernels must not.
    assert!(!is_wsl("6.17.0-35-generic"));
    assert!(!is_wsl(""));
}

#[test]
fn throttle_sw_power_cap_maps_to_power_cap() {
    // The dominant cause on power-limited consumer parts (e.g. a 4090 Laptop) that rivals
    // skip — it must read as power_cap and nothing else.
    let r = map_throttle(NvmlThrottle::SW_POWER_CAP);
    assert!(r.power_cap);
    assert!(!r.thermal && !r.hw_slowdown && !r.sync_boost && !r.other);
}

#[test]
fn throttle_both_thermal_tiers_map_to_thermal() {
    // SW thermal (over operating temp) and HW thermal (the 2x brake) both → thermal.
    assert!(map_throttle(NvmlThrottle::SW_THERMAL_SLOWDOWN).thermal);
    assert!(map_throttle(NvmlThrottle::HW_THERMAL_SLOWDOWN).thermal);
    let both = map_throttle(NvmlThrottle::SW_THERMAL_SLOWDOWN | NvmlThrottle::HW_THERMAL_SLOWDOWN);
    assert!(both.thermal && !both.power_cap && !both.hw_slowdown);
}

#[test]
fn throttle_hw_slowdown_and_power_brake_map_to_hw_slowdown() {
    assert!(map_throttle(NvmlThrottle::HW_SLOWDOWN).hw_slowdown);
    assert!(map_throttle(NvmlThrottle::HW_POWER_BRAKE_SLOWDOWN).hw_slowdown);
    let both = map_throttle(NvmlThrottle::HW_SLOWDOWN | NvmlThrottle::HW_POWER_BRAKE_SLOWDOWN);
    assert!(both.hw_slowdown && !both.thermal && !both.power_cap);
}

#[test]
fn throttle_sync_boost_maps_to_sync_boost() {
    let r = map_throttle(NvmlThrottle::SYNC_BOOST);
    assert!(r.sync_boost);
    assert!(!r.thermal && !r.power_cap && !r.hw_slowdown && !r.other);
}

#[test]
fn throttle_clock_config_bits_map_to_other() {
    // Applications-clocks and display-clock settings are real limiters but are user/display
    // configuration, not a slowdown event — they belong in `other`, never thermal/power.
    let app = map_throttle(NvmlThrottle::APPLICATIONS_CLOCKS_SETTING);
    assert!(app.other);
    assert!(!app.thermal && !app.power_cap && !app.hw_slowdown && !app.sync_boost);
    let disp = map_throttle(NvmlThrottle::DISPLAY_CLOCK_SETTING);
    assert!(disp.other);
    assert!(!disp.thermal && !disp.power_cap && !disp.hw_slowdown && !disp.sync_boost);
}

#[test]
fn throttle_unknown_future_bit_maps_to_other() {
    // A bit NVML adds in a future driver that this build does not recognize must not be
    // silently dropped — tolerant decoding lands it in `other`. Pick a high bit not used
    // by any current reason.
    let future = NvmlThrottle::from_bits_retain(1 << 40);
    let r = map_throttle(future);
    assert!(
        r.other,
        "unrecognized bit must surface as other, not vanish"
    );
    assert!(!r.thermal && !r.power_cap && !r.hw_slowdown && !r.sync_boost);
}

#[test]
fn throttle_idle_and_none_set_nothing() {
    // Idle is not throttling, and NONE is the explicit "clocks unrestricted" sentinel.
    assert!(!map_throttle(NvmlThrottle::GPU_IDLE).any());
    assert!(!map_throttle(NvmlThrottle::NONE).any());
    assert!(!map_throttle(NvmlThrottle::empty()).any());
    // GPU_IDLE alongside a real reason must not mask that reason.
    let mixed = map_throttle(NvmlThrottle::GPU_IDLE | NvmlThrottle::SW_POWER_CAP);
    assert!(mixed.power_cap);
}

#[test]
fn throttle_combined_reasons_set_all_relevant() {
    // A power-capped card that is also thermally limited: both, plus other is clean.
    let r = map_throttle(NvmlThrottle::SW_POWER_CAP | NvmlThrottle::HW_THERMAL_SLOWDOWN);
    assert!(r.power_cap && r.thermal);
    assert!(!r.hw_slowdown && !r.sync_boost && !r.other);
}

// ---- Windows-path logic (pure functions — these tests run on every OS) ----

#[test]
fn lib_path_linux_tries_versioned_soname_first() {
    // Driver-only installs ship only the versioned soname; the unversioned .so symlink
    // comes with the CUDA toolkit. This pins the documented loading contract.
    assert_eq!(explicit_lib_path_for("linux"), Some("libnvidia-ml.so.1"));
}

#[test]
fn lib_path_windows_relies_on_system32_default_search() {
    // nvml.dll sits in System32 on R510+ drivers — already on the default loader
    // search path. No explicit path, and no probe of the legacy NVSMI directory.
    assert_eq!(explicit_lib_path_for("windows"), None);
}

#[test]
fn v2_process_list_retry_only_on_missing_v3_symbol() {
    // FailedToLoadSymbol is the pre-R510 "driver too old for _v3" signature — the only
    // error that earns the one-shot _v2 retry.
    assert!(should_retry_v2(&NvmlError::FailedToLoadSymbol(
        "nvmlDeviceGetComputeRunningProcesses_v3".into()
    )));
    // Everything else already means "no list this tick" — a retry would just repeat
    // the same failure (or worse, double-poll a dying device).
    assert!(!should_retry_v2(&NvmlError::NotSupported));
    assert!(!should_retry_v2(&NvmlError::DriverNotLoaded));
    assert!(!should_retry_v2(&NvmlError::GpuLost));
    assert!(!should_retry_v2(&NvmlError::Unknown));
    assert!(!should_retry_v2(&NvmlError::UnexpectedVariant(2)));
}

#[test]
fn wddm_per_process_memory_unavailable_is_none_never_zero() {
    // Under WDDM, NVML's usedGpuMemory is ALWAYS Unavailable (the Windows kernel owns
    // that accounting). The honest mapping is None — a fabricated 0 would render as
    // "this process uses no VRAM", exactly the lie the trust thesis forbids.
    assert_eq!(used_gpu_memory_bytes(&UsedGpuMemory::Unavailable), None);
    // A real reported value (Linux, TCC) passes through untouched.
    assert_eq!(
        used_gpu_memory_bytes(&UsedGpuMemory::Used(123_456_789)),
        Some(123_456_789)
    );
}

#[test]
fn driver_model_hint_wddm_names_only_a_source_that_delivers() {
    // With the PDH fill live, the hint may (and must) name Windows GPU performance
    // counters as the per-process source — that claim is now backed by the §2.4 join.
    let hint = windows_process_hint(DriverModelClass::Wddm, PdhAttribution::Available)
        .expect("WDDM must come with an explanation");
    assert!(
        hint.contains("WDDM") && hint.contains("NVML"),
        "hint must name the driver model and why NVML is not the source: {hint}"
    );
    // A failed LUID↔PCI match is an honest terminal state (§2.5): the hint must say
    // the data is UNAVAILABLE — never name a source nothing delivers.
    let hint = windows_process_hint(DriverModelClass::Wddm, PdhAttribution::NoLuidMatch)
        .expect("a failed match must be explained");
    assert!(
        hint.contains("unavailable") && hint.contains("match failed"),
        "failed match must read as unavailable, not as a working source: {hint}"
    );
    // No PDH at all (no WDDM 2.0 GPU/driver): same rule.
    let hint = windows_process_hint(DriverModelClass::Wddm, PdhAttribution::NoPdh)
        .expect("missing PDH must be explained");
    assert!(hint.contains("unavailable"), "{hint}");
}

#[test]
fn driver_model_hint_tcc_has_nothing_to_explain() {
    // TCC (non-display): NVML's per-process accounting works — a hint here would
    // wrongly disclaim data that is actually present.
    assert_eq!(
        windows_process_hint(DriverModelClass::Tcc, PdhAttribution::Available),
        None
    );
    assert_eq!(
        windows_process_hint(DriverModelClass::Tcc, PdhAttribution::NoPdh),
        None
    );
}

#[test]
fn driver_model_hint_unknown_model_is_flagged_not_fatal() {
    // Future MCDM (= 2, missing from nvml-wrapper 0.12's enum) must surface as an
    // honest "unknown model" hint — never a crash, never silence.
    let hint = windows_process_hint(DriverModelClass::UnknownVariant, PdhAttribution::Available)
        .expect("an unknown driver model must be flagged");
    assert!(
        hint.contains("unknown"),
        "hint must say the model is unknown: {hint}"
    );
}

#[test]
fn windows_source_caveat_names_the_real_memory_source() {
    // PDH attributable: VidMm dedicated usage is primary, driver view the fallback.
    let c = windows_source_caveat(PdhAttribution::Available).unwrap();
    assert!(c.contains("VidMm") && c.contains("PDH"), "{c}");
    // No PDH for this device: the number IS the driver's virtualized view — the
    // caveat must say so instead of borrowing the VidMm label (§2.3 "driver view").
    for pdh in [PdhAttribution::NoLuidMatch, PdhAttribution::NoPdh] {
        let c = windows_source_caveat(pdh).unwrap();
        assert!(
            c.contains("driver's view") && !c.contains("PDH"),
            "fallback caveat must label the driver view, not PDH: {c}"
        );
    }
}

#[test]
fn driver_model_classification_handles_mcdm_and_query_failure() {
    // UnexpectedVariant is NVML reporting a model newer than this build (MCDM = 2):
    // keep the device, flag the unknown model (§2.6).
    assert_eq!(
        classify_driver_model_err(&NvmlError::UnexpectedVariant(2)),
        DriverModelClass::UnknownVariant
    );
    // Any other query failure defaults to WDDM — the Windows default driver model,
    // and the case where a missing hint would leave an empty column unexplained.
    assert_eq!(
        classify_driver_model_err(&NvmlError::NotSupported),
        DriverModelClass::Wddm
    );
    assert_eq!(
        classify_driver_model_err(&NvmlError::Unknown),
        DriverModelClass::Wddm
    );
}

/// Cycle-2 grading: NVML's clocks-event duration counters (nvidia-smi's "Clocks Event
/// Reasons Counters") were never read. They are cumulative ns; the sample carries each
/// reason's share of the interval. A counter that went backwards (driver reload) or is
/// unread at either end is no reading, never a negative or a guess.
#[test]
fn clocks_event_counters_become_interval_shares() {
    use super::clocks_event_shares;
    let prev = [Some(1_000_000_000), Some(0), Some(5), None, Some(9)];
    // 1 s later: 250 ms of SW power cap, none of sync boost, thermal reset to 0.
    let cur = [Some(1_250_000_000), Some(0), Some(0), Some(7), Some(9)];
    let t = clocks_event_shares(&prev, &cur, 1000).unwrap();
    assert_eq!(t.sw_power_cap_pct, Some(25.0));
    assert_eq!(t.sync_boost_pct, Some(0.0));
    assert_eq!(t.sw_thermal_pct, None, "backwards counter");
    assert_eq!(t.hw_thermal_pct, None, "unread at the first end");
    assert_eq!(t.hw_power_brake_pct, Some(0.0));
    // Rounding past the interval clamps at 100.
    let over = [Some(3_000_000_000), Some(0), None, None, None];
    let t = clocks_event_shares(&prev, &over, 1000).unwrap();
    assert_eq!(t.sw_power_cap_pct, Some(100.0));
    // A zero-length interval or nothing readable is no reading at all.
    assert!(clocks_event_shares(&prev, &cur, 0).is_none());
    assert!(clocks_event_shares(&[None; 5], &[None; 5], 1000).is_none());
}

/// NVML threshold slots that read 0 (unset on some boards) are no reading.
#[test]
fn unset_thresholds_are_absent() {
    use super::threshold_c;
    assert_eq!(threshold_c(87), Some(87.0));
    assert_eq!(threshold_c(0), None);
    assert_eq!(threshold_c(u32::MAX), None);
}
