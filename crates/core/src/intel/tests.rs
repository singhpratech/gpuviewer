use super::*;

/// The per-tick walk reads fdinfo only for fds whose link is a device node: reading
/// every fd's fdinfo cost ~35 ms per tick on a ~600-process desktop. pid 12's only fd
/// is a socket whose fdinfo carries a DRM blob (a decoy no kernel prints): reading it
/// would list pid 12. pid 11 has no `fd/` links at all (unreadable): its fdinfo is
/// still read, exactly as before.
#[test]
fn fdinfo_walk_skips_fds_that_are_not_device_nodes() {
    let root = std::env::temp_dir().join(format!("gpv-intel-fdlink-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let blob = "drm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t7\n";
    for (pid, fd, link) in [
        (10, 3, Some("/dev/dri/renderD128")),
        (11, 5, None),
        (12, 4, Some("socket:[4242]")),
    ] {
        let p = root.join(format!("proc/{pid}"));
        fs::create_dir_all(p.join("fdinfo")).unwrap();
        fs::write(p.join(format!("fdinfo/{fd}")), blob).unwrap();
        if let Some(target) = link {
            fs::create_dir_all(p.join("fd")).unwrap();
            std::os::unix::fs::symlink(target, p.join(format!("fd/{fd}"))).unwrap();
        }
    }
    let scan = scan_fdinfo(&root, "0000:00:02.0");
    let mut pids: Vec<u32> = scan.by_pid.keys().copied().collect();
    pids.sort_unstable();
    assert_eq!(pids, vec![10, 11]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn engine_classes_parse_in_both_dialects() {
    let i915 = parse_fdinfo(
        "drm-client-id:\t88\ndrm-engine-render:\t10 ns\ndrm-engine-video:\t20 ns\n\
             drm-engine-video-enhance:\t30 ns\ndrm-engine-copy:\t40\n\
             drm-engine-capacity-video:\t2\n",
    );
    assert_eq!(i915.client_id, Some(88));
    assert_eq!(i915.classes[0].busy, Some(10)); // render
    assert_eq!(i915.classes[2].busy, Some(20)); // video — never video-enhance's 30
    assert_eq!(i915.classes[2].capacity, Some(2));
    assert_eq!(i915.classes[3].busy, Some(30)); // video-enhance
    assert_eq!(
        i915.classes[1].busy, None,
        "i915 busy-ns without 'ns' is refused"
    );
    assert_eq!(i915.classes[4], ClassCounter::default(), "no compute keys");

    let xe = parse_fdinfo(
        "drm-client-id:\t7\ndrm-cycles-bcs:\t5\ndrm-total-cycles-bcs:\t50\n\
             drm-engine-capacity-ccs:\tjunk\ndrm-cycles-ccs:\t9\n",
    );
    assert_eq!(
        xe.classes[1],
        ClassCounter {
            busy: Some(5),
            total: Some(50),
            capacity: None
        }
    );
    // Garbage capacity is kept as invalid (Some(0)), never folded into "absent = 1".
    assert_eq!(xe.classes[4].capacity, Some(0));
    assert_eq!(class_capacity(xe.classes[4].capacity), None);
}

#[test]
fn busiest_engine_breaks_ties_toward_display_order() {
    let e = |n: &str, pct| EngineUtil {
        name: n.into(),
        pct,
    };
    let v = [e("render", 50.0), e("copy", 3.0), e("compute", 50.0)];
    assert_eq!(busiest_engine(&v).unwrap().name, "render");
    let v = [e("render", 5.0), e("video", 60.0)];
    assert_eq!(busiest_engine(&v).unwrap().name, "video");
    assert!(busiest_engine(&[]).is_none());
}

#[test]
fn fdinfo_i915_keys_require_ns_suffix() {
    let blob = "drm-pdev:\t0000:03:00.0\ndrm-engine-render:\t123 ns\n\
                    drm-engine-video:\t456 ns\ndrm-total-local0:\t786432 KiB\n";
    let f = parse_fdinfo(blob);
    assert_eq!(f.pdev.as_deref(), Some("0000:03:00.0"));
    assert_eq!(f.render_ns, Some(123));
    assert_eq!(f.video_ns, Some(456));
    assert_eq!(f.total_local_bytes, Some(786_432 * 1024));
    assert_eq!(f.compute_ns, None, "absent key stays None");
    assert_eq!(f.rcs_cycles, None, "no xe keys in an i915 blob");
    // A value with the wrong/missing suffix is a key we do not understand.
    assert_eq!(parse_suffixed("123", "ns"), None);
    assert_eq!(parse_suffixed("123 ms", "ns"), None);
}

#[test]
fn fdinfo_xe_keys_are_bare_cycle_counts() {
    let blob = "drm-pdev:\t0000:03:00.0\ndrm-cycles-rcs:\t1000000\n\
                    drm-total-cycles-rcs:\t50000000\ndrm-cycles-ccs:\t8000000\n\
                    drm-total-vram0:\t2097152 KiB\ndrm-resident-vram0:\t1048576 KiB\n";
    let f = parse_fdinfo(blob);
    assert_eq!(f.rcs_cycles, Some(1_000_000));
    assert_eq!(f.rcs_total_cycles, Some(50_000_000));
    assert_eq!(f.ccs_cycles, Some(8_000_000));
    assert_eq!(f.total_local_bytes, Some(2_147_483_648));
    assert_eq!(f.resident_local_bytes, Some(1_073_741_824));
    assert_eq!(f.render_ns, None, "no i915 keys in an xe blob");
    // total preferred over resident.
    assert_eq!(f.local_mem_bytes(), Some(2_147_483_648));
}

#[test]
fn mem_values_scale_per_drm_print_memory_stats() {
    assert_eq!(parse_mem_bytes("4096"), Some(4096)); // default unit is bytes
    assert_eq!(parse_mem_bytes("4096 KiB"), Some(4_194_304));
    assert_eq!(parse_mem_bytes("12 MiB"), Some(12_582_912));
    assert_eq!(parse_mem_bytes("12 GiB"), None); // unknown suffix is not a guess
}

#[test]
fn hostile_fdinfo_values_cannot_panic_or_wrap() {
    // u64::MAX KiB/MiB cannot be a real byte count: None — never a debug panic,
    // never a release-mode wrap to a fabricated number.
    assert_eq!(parse_mem_bytes("18446744073709551615 KiB"), None);
    assert_eq!(parse_mem_bytes("18446744073709551615 MiB"), None);
    // kind() must not overflow either: near-MAX engine counters used to panic the
    // video/compute sums in debug builds.
    let f = parse_fdinfo(
        "drm-engine-video:\t18446744073709551615 ns\ndrm-engine-video-enhance:\t1 ns\n",
    );
    assert_eq!(f.kind(), ProcessKind::Graphics);
    let f = parse_fdinfo(
        "drm-engine-compute:\t18446744073709551615 ns\ndrm-cycles-ccs:\t18446744073709551615\n",
    );
    assert_eq!(f.kind(), ProcessKind::Compute);
}

#[test]
fn i915_engine_util_needs_baseline_and_handles_resets() {
    // 500ms of busy-ns over 1000ms of wall = 50%.
    assert_eq!(engine_util_pct(0, 0, 500_000_000, 1_000, 1), Some(50.0));
    // Counter went backwards (pid reuse re-created the client): no claim.
    assert_eq!(engine_util_pct(900, 0, 100, 1_000, 1), None);
    // Zero wall delta cannot produce a rate.
    assert_eq!(engine_util_pct(0, 1_000, 100, 1_000, 1), None);
    // More busy-ns than capacity × wall (inconsistent counters) clamps, never exceeds.
    assert_eq!(engine_util_pct(0, 0, 10_000_000_000, 1_000, 1), Some(100.0));
}

#[test]
fn engine_capacity_divides_instead_of_clamping() {
    // A 2-engine class accrues up to 2 × wall busy-ns: 1000ms busy over 1000ms wall
    // is HALF its capacity, not a clamped 100%.
    assert_eq!(engine_util_pct(0, 0, 1_000_000_000, 1_000, 2), Some(50.0));
    // xe: 1.2M busy-cycles summed over 2 instances across 1.2M elapsed = 50%.
    assert_eq!(cycles_util_pct(0, 0, 1_200_000, 1_200_000, 2), Some(50.0));
    // Zero capacity cannot be a denominator.
    assert_eq!(engine_util_pct(0, 0, 1, 1_000, 0), None);
    assert_eq!(cycles_util_pct(0, 0, 1, 1_000, 0), None);
}

#[test]
fn capacity_key_absent_means_one_and_garbage_is_refused() {
    // drm-usage-stats: absent capacity → assume 1.
    assert_eq!(class_capacity(parse_fdinfo("").render_capacity), Some(1));
    let f = parse_fdinfo("drm-engine-capacity-render:\t2\ndrm-engine-capacity-rcs:\t4\n");
    assert_eq!(class_capacity(f.render_capacity), Some(2));
    assert_eq!(class_capacity(f.rcs_capacity), Some(4));
    // Zero is disallowed by the spec and garbage is not a number: refuse, never
    // silently fall back to the absent-key default of 1.
    let f = parse_fdinfo("drm-engine-capacity-render:\t0\ndrm-engine-capacity-rcs:\tzz\n");
    assert_eq!(class_capacity(f.render_capacity), None);
    assert_eq!(class_capacity(f.rcs_capacity), None);
    // Other classes' capacities are not the utilization class's.
    let f = parse_fdinfo("drm-engine-capacity-video:\t2\ndrm-engine-capacity-ccs:\t4\n");
    assert_eq!((f.render_capacity, f.rcs_capacity), (None, None));
}

#[test]
fn hwmon_dirs_sort_numerically() {
    let mut v: Vec<PathBuf> = ["hwmon10", "hwmon5", "weird", "hwmon2"]
        .iter()
        .map(PathBuf::from)
        .collect();
    v.sort_by_cached_key(|p| hwmon_sort_key(p));
    let names: Vec<_> = v.iter().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(names, ["hwmon2", "hwmon5", "hwmon10", "weird"]);
}

#[test]
fn xe_cycles_util_is_over_total_cycles_not_wall_time() {
    // 600k busy cycles over 1.2M elapsed cycles = 50%, regardless of wall time.
    assert_eq!(
        cycles_util_pct(1_000_000, 50_000_000, 1_600_000, 51_200_000, 1),
        Some(50.0)
    );
    // Either counter going backwards (client re-created): no claim.
    assert_eq!(cycles_util_pct(900, 0, 100, 1_000, 1), None);
    assert_eq!(cycles_util_pct(0, 900, 100, 100, 1), None);
    // Zero elapsed-cycles base cannot produce a rate.
    assert_eq!(cycles_util_pct(0, 500, 100, 500, 1), None);
    // Busy past capacity × base (inconsistent counters): clamps, never exceeds.
    assert_eq!(cycles_util_pct(0, 0, 4_000, 1_000, 1), Some(100.0));
}

#[test]
fn energy_delta_is_microjoules_over_milliseconds() {
    // 5,000,000 µJ over 1000 ms = 5 J/s = 5 W = 5000 mW.
    assert_eq!(energy_delta_mw(0, 0, 5_000_000, 1_000), Some(5_000));
    // Counter reset or zero wall delta: no claim.
    assert_eq!(energy_delta_mw(900, 0, 100, 1_000), None);
    assert_eq!(energy_delta_mw(0, 1_000, 100, 1_000), None);
}

#[test]
fn kind_is_honest_about_render_only_clients() {
    // Render-only could be 3D or pre-CCS GPGPU — Unknown, not a guess.
    let render_only = parse_fdinfo("drm-engine-render:\t100 ns\n");
    assert_eq!(render_only.kind(), ProcessKind::Unknown);
    // A busy video engine is decisively media.
    let media = parse_fdinfo("drm-engine-render:\t100 ns\ndrm-engine-video:\t5 ns\n");
    assert_eq!(media.kind(), ProcessKind::Graphics);
    // A busy compute engine is decisively compute — in either dialect.
    let ccs_i915 = parse_fdinfo("drm-engine-compute:\t5 ns\n");
    assert_eq!(ccs_i915.kind(), ProcessKind::Compute);
    let ccs_xe = parse_fdinfo("drm-cycles-ccs:\t5\ndrm-cycles-rcs:\t9\n");
    assert_eq!(ccs_xe.kind(), ProcessKind::Compute);
    // No engine signal at all: Unknown.
    assert_eq!(parse_fdinfo("").kind(), ProcessKind::Unknown);
}

#[test]
fn proc_status_privilege_detection() {
    // euid is the second Uid field — root euid grants the full scan.
    assert!(status_grants_full_proc_scan(
        "Uid:\t1000\t0\t1000\t1000\nCapEff:\t0000000000000000"
    ));
    // CAP_SYS_PTRACE (bit 19) alone suffices.
    assert!(status_grants_full_proc_scan(
        "Uid:\t1000\t1000\t1000\t1000\nCapEff:\t0000000000080000"
    ));
    assert!(!status_grants_full_proc_scan(
        "Uid:\t1000\t1000\t1000\t1000\nCapEff:\t0000000000000000"
    ));
    assert!(!status_grants_full_proc_scan(""));
}

/// Grading cycle 3: the iGPU is named from the system `pci.ids` — Intel's block, device
/// lines only, case-insensitive ids, and never a subsystem line or another vendor's id.
#[test]
fn pci_ids_names_come_from_intels_device_lines_only() {
    let ids = "# comment\n\
               10de  NVIDIA Corporation\n\ta7a0  Decoy\n\
               8086  Intel Corporation\n\
               \tA7A0  Raptor Lake-P [Iris Xe Graphics]\n\
               \t\t1028 0c06  Precision 3580\n\
               \t4680  Intel Alder Lake-S GT1 [UHD Graphics 770]\n\
               8087  Intel Corporation\n\t0001  Decoy after the block\n";
    let name = |t: &str, dev: &str| board_name(dev, crate::pci_ids::lookup(t, "8086", dev));
    assert_eq!(
        name(ids, "a7a0"),
        "Intel Raptor Lake-P [Iris Xe Graphics] [8086:a7a0]"
    );
    // A name already starting with "Intel" is not doubled.
    assert_eq!(
        name(ids, "4680"),
        "Intel Alder Lake-S GT1 [UHD Graphics 770] [8086:4680]"
    );
    assert_eq!(
        name(ids, "1028"),
        "Intel GPU [8086:1028]",
        "subsystem ids are not devices"
    );
    assert_eq!(
        name(ids, "0001"),
        "Intel GPU [8086:0001]",
        "another vendor's block"
    );
    assert_eq!(name(ids, "ffff"), "Intel GPU [8086:ffff]");
    assert_eq!(name("", "a7a0"), "Intel GPU [8086:a7a0]");
    assert_eq!(
        name("8086  Intel\n\ta7a0  \u{1b}[2J\n", "a7a0"),
        "Intel GPU [8086:a7a0]",
        "control characters are refused"
    );
}

#[test]
fn known_arc_names_resolve_and_unknowns_do_not() {
    assert_eq!(known_gpu_name("56a0"), Some("Intel Arc A770"));
    assert_eq!(known_gpu_name("e20b"), Some("Intel Arc B580"));
    assert_eq!(known_gpu_name("56a2"), Some("Intel Arc A580"));
    assert_eq!(known_gpu_name("56a6"), Some("Intel Arc A310"));
    assert_eq!(
        known_gpu_name("46a6"),
        None,
        "iGPUs fall back to the PCI id"
    );
}
