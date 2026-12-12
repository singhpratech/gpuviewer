use super::parse::*;
use super::*;

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/ioreport/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {path}: {e}"))
}

/// The CF copy-out guard: buffers are sized EXACTLY from the reported count, and a
/// count past the bound (or negative) refuses the collection instead of clamping —
/// a clamp sized the buffers below what `CFDictionaryGetKeysAndValues` then wrote.
#[test]
fn cf_copy_len_is_exact_or_refuses() {
    assert_eq!(cf_copy_len(0), Some(0));
    assert_eq!(cf_copy_len(7), Some(7));
    assert_eq!(cf_copy_len(MAX_CF_ITEMS as isize), Some(MAX_CF_ITEMS));
    assert_eq!(
        cf_copy_len(MAX_CF_ITEMS as isize + 1),
        None,
        "never a clamp"
    );
    assert_eq!(cf_copy_len(isize::MAX), None);
    assert_eq!(cf_copy_len(-1), None);
    assert_eq!(cf_copy_len(isize::MIN), None);
}

/// The real FFI path over synthetic dictionaries: a normal one copies out every
/// pair; one ABOVE the bound is refused (`None`) — before this fix it was copied
/// into buffers clamped to the bound, writing past their end.
#[cfg(all(feature = "apple", target_os = "macos"))]
#[test]
fn number_pairs_refuses_an_oversized_dictionary_without_writing_past_its_buffers() {
    use core_foundation::base::TCFType;
    use core_foundation::dictionary::CFMutableDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;

    let build = |n: usize| {
        let mut d: CFMutableDictionary<CFString, CFNumber> = CFMutableDictionary::new();
        for i in 0..n {
            d.set(CFString::new(&format!("k{i}")), CFNumber::from(i as i64));
        }
        d
    };
    let small = build(3);
    // SAFETY: a live CFDictionary for the duration of the call.
    let mut got = unsafe { cf::number_pairs(small.as_concrete_TypeRef().cast()) }
        .expect("a normal dictionary is read");
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        got,
        vec![("k0".into(), 0.0), ("k1".into(), 1.0), ("k2".into(), 2.0)]
    );

    let big = build(MAX_CF_ITEMS + 10);
    // SAFETY: as above.
    let got = unsafe { cf::number_pairs(big.as_concrete_TypeRef().cast()) };
    assert!(got.is_none(), "an oversized dictionary reads as absent");
}

#[test]
fn device_id_is_stable_slug_of_chip_name() {
    assert_eq!(device_id_for("Apple M2 Max").0, "apple:m2-max");
    assert_eq!(device_id_for("Apple M1").0, "apple:m1");
    // GitHub's paravirt runner device name (design §4.5) — must not collide shapes.
    assert_eq!(
        device_id_for("Apple Paravirtual device").0,
        "apple:paravirtual-device"
    );
    // Degenerate names still produce a usable, prefixed id.
    assert_eq!(device_id_for("").0, "apple:unknown");
    assert_eq!(device_id_for("  --  ").0, "apple:unknown");
    // The apple: shape must never look like a PCI BDF (dedupe refusal relies on it).
    assert!(
        !device_id_for("Apple M3 Pro").0.contains(':')
            || device_id_for("Apple M3 Pro").0.starts_with("apple:")
    );
}

#[test]
fn process_hint_blames_the_os_not_the_app() {
    // Load-bearing copy (§4.2): the user must read "the OS forbids this".
    assert!(PROCESS_HINT.contains("macOS"));
    assert!(PROCESS_HINT.contains("does not expose"));
    assert!(PROCESS_HINT.contains("device-level"));
}

#[test]
fn tier_a_caveat_follows_the_hardwares_unified_memory_answer() {
    // Unified (or unanswered): the full label — budget, not VRAM, and why.
    for unified in [Some(true), None] {
        let c = tier_a_source_caveat(unified);
        assert!(c.contains("working-set budget"), "{c}");
        assert!(c.contains("unified memory"), "{c}");
    }
    // The hardware explicitly answered "not unified": the budget label stands but
    // the unified-memory rationale must not — the wording follows the hardware's
    // answer, never our assumption about it.
    let c = tier_a_source_caveat(Some(false));
    assert!(c.contains("working-set budget"), "{c}");
    assert!(!c.contains("unified"), "{c}");
}

#[test]
fn energy_unit_labels_decode_and_unknown_unit_is_none() {
    assert_eq!(energy_unit("mJ"), Some(EnergyUnit::Millijoules));
    assert_eq!(energy_unit(" uJ "), Some(EnergyUnit::Microjoules));
    assert_eq!(energy_unit("µJ"), Some(EnergyUnit::Microjoules));
    assert_eq!(energy_unit("nJ"), Some(EnergyUnit::Nanojoules));
    // Unknown unit: refuse, don't guess (a wrong unit is a silent 1000× lie).
    assert_eq!(energy_unit("J"), None);
    assert_eq!(energy_unit("mW"), None);
    assert_eq!(energy_unit(""), None);
}

#[test]
fn power_math_converts_mj_uj_nj_to_milliwatts() {
    // 5000 mJ over 1 s = 5 W = 5000 mW — same answer through every unit label.
    assert_eq!(
        power_mw_from_energy(5_000, EnergyUnit::Millijoules, 1_000),
        Some(5_000)
    );
    assert_eq!(
        power_mw_from_energy(5_000_000, EnergyUnit::Microjoules, 1_000),
        Some(5_000)
    );
    assert_eq!(
        power_mw_from_energy(5_000_000_000, EnergyUnit::Nanojoules, 1_000),
        Some(5_000)
    );
    // Sub-watt readings keep precision through the f64 path.
    assert_eq!(
        power_mw_from_energy(250, EnergyUnit::Millijoules, 2_000),
        Some(125)
    );
}

#[test]
fn power_math_refuses_zero_interval_and_survives_huge_deltas() {
    assert_eq!(
        power_mw_from_energy(5_000, EnergyUnit::Millijoules, 0),
        None
    );
    // A garbage-huge delta saturates instead of wrapping or panicking.
    assert_eq!(
        power_mw_from_energy(u64::MAX, EnergyUnit::Millijoules, 1),
        Some(u32::MAX)
    );
    assert_eq!(
        power_mw_from_energy(0, EnergyUnit::Nanojoules, 1_000),
        Some(0)
    );
}

#[test]
fn gpu_energy_channel_matching_handles_die_prefixes_and_skips_decoys() {
    let single = parse_channels(&fixture("channels-m2.txt"));
    let gpu: Vec<&ChannelDesc> = single.iter().filter(|c| is_gpu_energy_channel(c)).collect();
    assert_eq!(
        gpu.len(),
        1,
        "exactly one GPU energy channel on a single die"
    );
    assert_eq!(gpu[0].channel, "GPU Energy");
    assert_eq!(energy_unit(&gpu[0].unit), Some(EnergyUnit::Millijoules));

    // Ultra: two dies, DIE_N_ prefixes — contains-matching finds both.
    let ultra = parse_channels(&fixture("channels-m2-ultra.txt"));
    let dies: Vec<&str> = ultra
        .iter()
        .filter(|c| is_gpu_energy_channel(c))
        .map(|c| c.channel.as_str())
        .collect();
    assert_eq!(dies, vec!["DIE_0_GPU Energy", "DIE_1_GPU Energy"]);

    // A future chip reporting nJ decodes by its own label, never by assumption.
    let nj = parse_channels(&fixture("channels-m4-nj.txt"));
    let gpu_nj: Vec<&ChannelDesc> = nj.iter().filter(|c| is_gpu_energy_channel(c)).collect();
    assert_eq!(gpu_nj.len(), 1);
    assert_eq!(energy_unit(&gpu_nj[0].unit), Some(EnergyUnit::Nanojoules));
}

/// The one REAL capture in the fixture set (macos-15 CI guest, design §4.5). Its job
/// is to keep the Tier C selectors honest against a machine nobody hand-wrote: on the
/// paravirt GPU neither selector matches anything, so None is the CORRECT reading
/// there, not a parser bug. If a future runner image starts exposing these channels
/// this test fails loudly — which is the signal to tighten the CI assertions to match
/// reality rather than keep asserting None (§4.5's explicit instruction).
#[test]
fn real_paravirt_capture_exposes_no_tier_c_gpu_channels() {
    let chans = parse_channels(&fixture("channels-paravirt-macos15.txt"));
    assert_eq!(chans.len(), 116, "verbatim capture: 116 channels");

    let energy: Vec<&str> = chans
        .iter()
        .filter(|c| is_gpu_energy_channel(c))
        .map(|c| c.channel.as_str())
        .collect();
    assert!(
        energy.is_empty(),
        "paravirt guest exposes no GPU energy channel, got {energy:?}"
    );

    let ph: Vec<&str> = chans
        .iter()
        .filter(|c| is_gpu_perf_states_channel(c))
        .map(|c| c.channel.as_str())
        .collect();
    assert!(
        ph.is_empty(),
        "paravirt guest exposes no GPUPH residency channel, got {ph:?}"
    );

    // Tier B is a different story and must not be lumped in with Tier C: the
    // Internal Statistics group IS present, and it is where macOS memory comes from.
    let internal: Vec<&str> = chans
        .iter()
        .filter(|c| c.group == "Internal Statistics")
        .map(|c| c.channel.as_str())
        .collect();
    assert!(
        internal.contains(&"In use system memory"),
        "Tier B memory channel is present on the guest, got {internal:?}"
    );
}

#[test]
fn gpuph_channel_requires_exact_group_and_subgroup() {
    let chans = parse_channels(&fixture("channels-m2.txt"));
    let ph: Vec<&ChannelDesc> = chans
        .iter()
        .filter(|c| is_gpu_perf_states_channel(c))
        .collect();
    // The fixture carries a decoy GPUPH under the wrong subgroup — exactly one match.
    assert_eq!(ph.len(), 1);
    assert_eq!(ph[0].subgroup, "GPU Performance States");

    let ultra = parse_channels(&fixture("channels-m2-ultra.txt"));
    let dies: Vec<&str> = ultra
        .iter()
        .filter(|c| is_gpu_perf_states_channel(c))
        .map(|c| c.channel.as_str())
        .collect();
    assert_eq!(dies, vec!["DIE_0_GPUPH", "DIE_1_GPUPH"]);
}

#[test]
fn residency_math_computes_active_fraction_from_fixture() {
    let states = parse_states(&fixture("gpuph-m2.txt"));
    assert_eq!(states.len(), 6, "fixture carries OFF + five P-states");
    // OFF=600k of 1M total ticks → 40% active.
    let util = util_pct_from_residency(&states).expect("fixture has ticks");
    assert!((util - 40.0).abs() < 0.01, "got {util}");
}

#[test]
fn residency_math_is_none_when_total_is_zero() {
    // No ticks at all is a blind spot, not 0% — None, never a fabricated idle GPU.
    let empty: Vec<(String, u64)> = vec![];
    assert_eq!(util_pct_from_residency(&empty), None);
    let zeros = vec![("OFF".to_string(), 0), ("P1".to_string(), 0)];
    assert_eq!(util_pct_from_residency(&zeros), None);
}

#[test]
fn idle_state_names_match_macmon_inventory() {
    assert!(is_idle_state("OFF"));
    assert!(is_idle_state("off"));
    assert!(is_idle_state("IDLE"));
    assert!(is_idle_state("IDLE2"));
    assert!(!is_idle_state("P1"));
    // Unknown future names count as ACTIVE: fabricating idleness is the worse error.
    assert!(!is_idle_state("TURBO"));
}

#[test]
fn weighted_freq_weights_active_states_from_fixtures() {
    let states = parse_states(&fixture("gpuph-m2.txt"));
    let raw = parse_hex(&fixture("voltage-states9-m2.hex")).expect("valid hex fixture");
    let dvfs = parse_voltage_states(&raw);
    // The fixture blob stores Hz and leads with an all-zero row — both normalized away.
    assert_eq!(dvfs, vec![444, 612, 808, 1064, 1398]);
    // Hand-computed: Σ(ticks·MHz)/Σticks = 319_300_000 / 400_000 ≈ 798.25 → 798.
    assert_eq!(weighted_freq_mhz(&states, &dvfs), Some(798));
}

#[test]
fn weighted_freq_refuses_dvfs_state_count_mismatch() {
    let states = parse_states(&fixture("gpuph-m2.txt"));
    // 4-entry table against 5 active states: pairing by guesswork is forbidden.
    assert_eq!(weighted_freq_mhz(&states, &[444, 612, 808, 1064]), None);
    assert_eq!(weighted_freq_mhz(&states, &[]), None);
    assert_eq!(weighted_freq_mhz(&[], &[444]), None);
}

#[test]
fn weighted_freq_is_zero_when_gpu_measured_fully_idle() {
    // All ticks on OFF, P-states present-but-zero: 0 MHz is a measurement.
    let states = vec![
        ("OFF".to_string(), 1_000_000u64),
        ("P1".to_string(), 0),
        ("P2".to_string(), 0),
    ];
    assert_eq!(weighted_freq_mhz(&states, &[444, 612]), Some(0));
}

#[test]
fn voltage_states9_decoder_normalizes_hz_khz_and_drops_zero_rows() {
    // Hz fixture covered in weighted_freq test; this one is the synthetic kHz/MHz mix.
    let raw = parse_hex(&fixture("voltage-states9-khz-synthetic.hex")).expect("valid hex");
    assert_eq!(parse_voltage_states(&raw), vec![389, 722, 998]);
    // Truncated trailing bytes are ignored, not misread.
    assert_eq!(parse_voltage_states(&[0x01, 0x02, 0x03]), Vec::<u32>::new());
    // Malformed hex text refuses to decode at all.
    assert_eq!(parse_hex("zz"), None);
    assert_eq!(parse_hex("abc"), None); // odd digit count
}

#[test]
fn perf_stats_every_key_optional_and_decoy_keys_ignored() {
    // Empty dictionary (paravirt guest, future lockdown): total absence, no error.
    assert_eq!(perf_stats_from_pairs(&[]), PerfStats::default());

    let pairs = vec![
        ("Device Utilization %".to_string(), 37.0),
        // Decoy: real key on some chips, answers a different question — must not map.
        ("Device Utilization at cur p-state".to_string(), 99.0),
        ("In use system memory".to_string(), 3_221_225_472.0),
        // Decoy: allocation is not usage — mapping it would overstate.
        ("Alloc system memory".to_string(), 9_999_999_999.0),
        // Intel-era key that must never be assumed (or matched) on Apple Silicon.
        ("Temperature(C)".to_string(), 55.0),
    ];
    let stats = perf_stats_from_pairs(&pairs);
    assert_eq!(stats.device_util_pct, Some(37.0));
    assert_eq!(stats.renderer_util_pct, None, "absent key stays None");
    assert_eq!(stats.tiler_util_pct, None);
    assert_eq!(stats.in_use_system_memory_bytes, Some(3 << 30));
}

#[test]
fn perf_stats_negative_values_are_garbage_not_zero() {
    let pairs = vec![
        ("Device Utilization %".to_string(), -1.0),
        ("In use system memory".to_string(), -4096.0),
        ("Renderer Utilization %".to_string(), f64::NAN),
    ];
    let stats = perf_stats_from_pairs(&pairs);
    // A negative reading is a broken interface, not a 0% GPU — None, never clamped.
    assert_eq!(stats.device_util_pct, None);
    assert_eq!(stats.in_use_system_memory_bytes, None);
    assert_eq!(stats.renderer_util_pct, None);
}

#[test]
fn channel_fixture_lines_roundtrip() {
    // The probe emits to_line(); fixtures are committed verbatim; from_line reads
    // them back — the three must agree or probe output can't become fixtures.
    let c = ChannelDesc {
        group: "Energy Model".into(),
        subgroup: String::new(),
        channel: "DIE_0_GPU Energy".into(),
        unit: "mJ".into(),
    };
    assert_eq!(ChannelDesc::from_line(&c.to_line()), Some(c.clone()));
    // Non-channel lines (comments, residency lines, junk) parse to nothing.
    assert_eq!(ChannelDesc::from_line("# comment"), None);
    assert_eq!(ChannelDesc::from_line("state|OFF|123"), None);
    assert_eq!(ChannelDesc::from_line("channel|too|few"), None);
}

#[test]
fn perf_stats_fixture_lines_parse_and_skip_junk() {
    let pairs = parse_perf_stat_lines(
        "# comment\nstat|Device Utilization %|12\n\nstat|Odd|key|with|pipes|5\n\
             stat|Not a number|abc\nchannel|Energy Model||GPU Energy|mJ\nstat|Float|0.5\n",
    );
    assert_eq!(
        pairs,
        vec![
            ("Device Utilization %".to_string(), 12.0),
            // Keys may carry `|`; the value is always the LAST field.
            ("Odd|key|with|pipes".to_string(), 5.0),
            ("Float".to_string(), 0.5),
        ]
    );
}

#[test]
fn perf_stats_m1_fixture_maps_every_tier_b_metric() {
    let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m1.txt")));
    assert_eq!(s.device_util_pct, Some(23.0));
    assert_eq!(s.renderer_util_pct, Some(21.0));
    assert_eq!(s.tiler_util_pct, Some(7.0));
    // In-use, not allocation, and not the "(driver)" variant (which reads 0 there).
    assert_eq!(s.in_use_system_memory_bytes, Some(1_610_612_736));
    assert_eq!(s.alloc_system_memory_bytes, Some(2_147_483_648));
    let engines = s.engines().expect("both engine keys present");
    let named: Vec<(&str, f32)> = engines.iter().map(|e| (e.name.as_str(), e.pct)).collect();
    assert_eq!(named, vec![("Renderer", 21.0), ("Tiler", 7.0)]);
}

#[test]
fn perf_stats_m2_idle_zeros_are_readings_and_decoy_is_ignored() {
    let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m2.txt")));
    // 0% is a measured idle GPU — Some(0), never folded into absence.
    assert_eq!(
        s.device_util_pct,
        Some(0.0),
        "the p-state decoy (87) must not map"
    );
    assert_eq!(s.renderer_util_pct, Some(0.0));
    assert_eq!(s.in_use_system_memory_bytes, Some(402_653_184));
}

#[test]
fn perf_stats_m3_keeps_100_and_refuses_out_of_range() {
    let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m3.txt")));
    assert_eq!(s.device_util_pct, Some(100.0), "100 is the inclusive bound");
    assert_eq!(
        s.tiler_util_pct, None,
        "250% is garbage: None, never clamped"
    );
    // One engine unreadable: the other is still an honest, independent reading.
    let engines = s.engines().expect("renderer still present");
    assert_eq!(engines.len(), 1);
    assert_eq!(engines[0].name, "Renderer");
    assert_eq!(s.in_use_system_memory_bytes, Some(12 << 30));
}

#[test]
fn perf_stats_paravirt_transcription_has_memory_but_no_util() {
    let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture(
        "perfstats-paravirt-macos15.txt",
    )));
    // The 2026-08-09 addendum: memory IS readable on the CI guest, util is not.
    assert_eq!(s.in_use_system_memory_bytes, Some(35_195_904));
    assert_eq!(s.alloc_system_memory_bytes, Some(28_278_784));
    assert_eq!(s.device_util_pct, None);
    assert_eq!(
        s.engines(),
        None,
        "no engine keys: None, never an empty list"
    );
    // Combined with an absent Tier C (no GPU channels on the guest — see the real
    // channel capture), the published sample is memory-only.
    let c = combine(Some(&s), None);
    assert_eq!(c.util_pct, None);
    assert_eq!(c.mem_used_bytes, Some(35_195_904));
    assert_eq!(c.power_mw, None);
    assert_eq!(c.sm_clock_mhz, None);
    assert_eq!(c.engines, None);
}

fn m2_tier_c() -> TierCReading {
    let raw: Vec<(String, i64)> = parse_states(&fixture("gpuph-m2.txt"))
        .into_iter()
        .map(|(n, t)| (n, t as i64))
        .collect();
    let dvfs = parse_voltage_states(
        &parse_hex(&fixture("voltage-states9-m2.hex")).expect("valid hex fixture"),
    );
    let energy = [EnergyReading {
        unit: "mJ".into(),
        delta: 4_200,
    }];
    tier_c_reading(&energy, &[raw], &dvfs, 1_000)
}

#[test]
fn tier_c_reading_from_m2_fixtures() {
    let c = m2_tier_c();
    assert_eq!(c.power_mw, Some(4_200), "4200 mJ over 1 s = 4.2 W");
    let u = c.residency_util_pct.expect("ticks present");
    assert!((u - 40.0).abs() < 0.01, "{u}");
    assert_eq!(c.freq_mhz, Some(798));
}

#[test]
fn absence_causes_name_the_tier_that_did_not_answer() {
    use crate::absence::cause;
    fn get(v: &[(&'static str, &'static str)], f: &str) -> Option<&'static str> {
        v.iter().find(|(k, _)| *k == f).map(|x| x.1)
    }
    // Both tiers live and answering: nothing absent → no causes at all.
    let b = PerfStats {
        device_util_pct: Some(40.0),
        in_use_system_memory_bytes: Some(1 << 30),
        renderer_util_pct: Some(30.0),
        tiler_util_pct: Some(5.0),
        ..Default::default()
    };
    let c = TierCReading {
        power_mw: Some(4_000),
        residency_util_pct: Some(41.0),
        freq_mhz: Some(900),
    };
    let t = combine(Some(&b), Some(&c));
    assert!(absence_causes(Some(&b), true, Some(&c), &t).is_empty());

    // Tier B silent this tick, Tier C live but on its first (interval-less) tick.
    let t = combine(None, None);
    let v = absence_causes(None, true, None, &t);
    assert_eq!(get(&v, "mem_used_bytes"), Some(cause::TIER_B_SILENT));
    assert_eq!(get(&v, "util_pct"), Some(cause::TIER_B_SILENT));
    assert_eq!(get(&v, "power_mw"), Some(cause::TIER_C_NO_READING));
    assert_eq!(get(&v, "sm_clock_mhz"), Some(cause::TIER_C_NO_READING));

    // IOReport unavailable on this machine: power/clock say so — and Tier B, which
    // answered without a memory key, is not blamed as silent.
    let no_mem = PerfStats {
        device_util_pct: Some(10.0),
        ..Default::default()
    };
    let t = combine(Some(&no_mem), None);
    let v = absence_causes(Some(&no_mem), false, None, &t);
    assert_eq!(get(&v, "power_mw"), Some(cause::TIER_C_OFF));
    assert_eq!(get(&v, "mem_used_bytes"), Some(cause::KEY_ABSENT));
    assert_eq!(get(&v, "util_pct"), None, "util was read");

    // Tier C answered but without a clock (no DVFS table): the key is absent, the
    // tier is not "off".
    let c_no_clock = TierCReading {
        power_mw: Some(3_000),
        ..Default::default()
    };
    let t = combine(Some(&b), Some(&c_no_clock));
    let v = absence_causes(Some(&b), true, Some(&c_no_clock), &t);
    assert_eq!(get(&v, "sm_clock_mhz"), Some(cause::KEY_ABSENT));
    assert_eq!(get(&v, "power_mw"), None);
}

#[test]
fn combine_prefers_tier_b_util_and_falls_back_to_residency() {
    let b = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m1.txt")));
    let c = m2_tier_c();
    let both = combine(Some(&b), Some(&c));
    assert_eq!(both.util_pct, Some(23.0), "Tier B Device Utilization wins");
    assert_eq!(both.mem_used_bytes, Some(1_610_612_736));
    assert_eq!(both.power_mw, Some(4_200));
    assert_eq!(both.sm_clock_mhz, Some(798));
    assert!(both.engines.is_some());

    // A chip without `Device Utilization %` (the CI guest's shape): residency fallback.
    let no_util = PerfStats {
        in_use_system_memory_bytes: Some(1),
        ..PerfStats::default()
    };
    let fb = combine(Some(&no_util), Some(&c));
    let u = fb.util_pct.expect("residency fallback");
    assert!((u - 40.0).abs() < 0.01);

    // Neither tier: total absence, never a zero.
    assert_eq!(combine(None, None), Combined::default());
}

#[test]
fn ultra_dies_sum_energy_and_merge_residency() {
    let die = |off: i64, p1: i64, p2: i64| {
        vec![
            ("OFF".to_string(), off),
            ("P1".to_string(), p1),
            ("P2".to_string(), p2),
        ]
    };
    let energy = [
        EnergyReading {
            unit: "mJ".into(),
            delta: 3_000,
        },
        // A second die reporting nJ: each die's own label is honored.
        EnergyReading {
            unit: "nJ".into(),
            delta: 2_000_000_000,
        },
    ];
    let c = tier_c_reading(
        &energy,
        &[die(500, 300, 200), die(700, 100, 200)],
        &[500, 1000],
        1_000,
    );
    assert_eq!(c.power_mw, Some(5_000), "3 W + 2 W across both dies");
    // Merged: OFF 1200, P1 400, P2 400 of 2000 → 40% active; (400·500+400·1000)/800.
    let u = c.residency_util_pct.expect("ticks");
    assert!((u - 40.0).abs() < 0.01, "{u}");
    assert_eq!(c.freq_mhz, Some(750));
}

#[test]
fn merge_residencies_refuses_mismatched_dies() {
    let a = vec![("OFF".to_string(), 1u64), ("P1".to_string(), 2)];
    let b = vec![("OFF".to_string(), 1u64), ("P2".to_string(), 2)];
    assert_eq!(
        merge_residencies(&[a.clone(), b]),
        None,
        "different state names"
    );
    assert_eq!(
        merge_residencies(&[a.clone(), vec![]]),
        None,
        "different lengths"
    );
    assert_eq!(merge_residencies(&[]), None, "nothing observed");
    assert_eq!(merge_residencies(std::slice::from_ref(&a)), Some(a));
}

#[test]
fn gpu_power_is_all_or_nothing_across_dies() {
    let ok = EnergyReading {
        unit: "mJ".into(),
        delta: 1_000,
    };
    assert_eq!(gpu_power_mw(std::slice::from_ref(&ok), 1_000), Some(1_000));
    // No channel: unobserved, never 0 W.
    assert_eq!(gpu_power_mw(&[], 1_000), None);
    // One die with an unknown unit poisons the sum (a half-Ultra is a silent lie).
    let bad_unit = EnergyReading {
        unit: "J".into(),
        delta: 1,
    };
    assert_eq!(gpu_power_mw(&[ok.clone(), bad_unit], 1_000), None);
    // A negative delta is a broken interface, not negative power.
    let negative = EnergyReading {
        unit: "mJ".into(),
        delta: -5,
    };
    assert_eq!(gpu_power_mw(&[ok.clone(), negative], 1_000), None);
    assert_eq!(gpu_power_mw(&[ok], 0), None, "zero-length interval");
}

#[test]
fn negative_residency_ticks_blank_util_and_clock() {
    let raw = vec![("OFF".to_string(), 10i64), ("P1".to_string(), -1)];
    assert_eq!(residencies_from_raw(&raw), None);
    let c = tier_c_reading(&[], &[raw], &[500], 1_000);
    assert_eq!(c, TierCReading::default(), "every Tier C field None");
}

#[test]
fn blind_residency_interval_is_no_clock_not_zero_mhz() {
    let zeros = vec![("OFF".to_string(), 0u64), ("P1".to_string(), 0)];
    assert_eq!(weighted_freq_mhz(&zeros, &[500]), None);
    let c = tier_c_reading(
        &[],
        &[vec![("OFF".to_string(), 0i64), ("P1".to_string(), 0)]],
        &[500],
        1_000,
    );
    assert_eq!(c.residency_util_pct, None);
    assert_eq!(c.freq_mhz, None);
}

#[test]
fn down_state_is_idle_like_macmon() {
    assert!(is_idle_state("DOWN"));
    let states = vec![("DOWN".to_string(), 500u64), ("P1".to_string(), 500)];
    assert_eq!(util_pct_from_residency(&states), Some(50.0));
}

#[test]
fn source_caveat_joins_private_labels_only_when_a_private_tier_is_live() {
    // Tier A only: exactly the old label, nothing about private interfaces.
    assert_eq!(source_caveat(Some(true), false, false), MEM_TOTAL_CAVEAT);
    // Tier B live: private-interface caveat, memory-used label, unverified note.
    let b = source_caveat(Some(true), true, false);
    assert!(b.starts_with(MEM_TOTAL_CAVEAT), "{b}");
    assert!(b.contains(SOURCE_CAVEAT), "{b}");
    assert!(b.contains(MEM_USED_CAVEAT_UNIFIED), "{b}");
    assert!(b.contains("not VRAM"), "{b}");
    assert!(b.contains(UNVERIFIED_NOTE), "{b}");
    // Tier C only: no memory-used label (Tier C reports no memory).
    let c = source_caveat(None, false, true);
    assert!(
        c.contains(SOURCE_CAVEAT) && c.contains(UNVERIFIED_NOTE),
        "{c}"
    );
    assert!(!c.contains("memory used"), "{c}");
    // Hardware said "not unified": no unified-memory claim anywhere.
    let d = source_caveat(Some(false), true, true);
    assert!(!d.contains("unified"), "{d}");
    assert!(d.contains(MEM_USED_CAVEAT_SYSTEM), "{d}");
}

/// macOS-only, REAL backend (design §4.5): runs on the macos-15 paravirt runner in CI
/// and on a real Apple Silicon Mac via `cargo test -p gpuviewer-core --lib
/// apple_backend_real -- --nocapture`. It asserts honest OUTCOMES, never hardware
/// values: every reading is `None` or inside its physical range, nothing panics, and
/// the caveat matches what answered. It also PRINTS everything it read (`stat|…`
/// lines in the fixture form, then one line per tick) so the CI log is ground truth
/// that can be committed as a fixture.
#[cfg(all(feature = "apple", target_os = "macos"))]
#[test]
fn apple_backend_real_readings_are_honest() {
    use crate::backend::GpuBackend;
    let Ok(mut b) = AppleBackend::init() else {
        // No Metal device (headless CI oddity): absence is a normal outcome — the
        // registry would skip to the mock. Nothing further to assert.
        println!("apple-ci|no Metal device — backend skipped");
        return;
    };
    let devs = b.devices();
    assert_eq!(devs.len(), 1, "Apple Silicon has exactly one GPU");
    assert!(devs[0].0.starts_with("apple:"));

    let info = b.static_info(&devs[0]).expect("static info for own device");
    let (tier_b, tier_c) = b.private_tiers_live();
    println!(
            "apple-ci|device|{}|{}|unified={:?}|budget={:?}|tier_b={tier_b}|tier_c={tier_c}|max_clock={:?}",
            info.name,
            info.id,
            b.unified_memory(),
            info.mem_total_bytes,
            info.max_sm_clock_mhz
        );
    assert!(!info.name.is_empty(), "paravirt device still has a name");
    assert_eq!(
        info.process_hint.as_deref(),
        Some(PROCESS_HINT),
        "the OS-prohibition explainer must always ship"
    );
    let caveat = info
        .source_caveat
        .clone()
        .expect("Apple always ships a caveat");
    assert_eq!(caveat, source_caveat(b.unified_memory(), tier_b, tier_c));
    if tier_b || tier_c {
        assert!(caveat.contains(SOURCE_CAVEAT), "{caveat}");
        assert!(caveat.contains(UNVERIFIED_NOTE), "{caveat}");
    }
    if let Some(max) = info.max_sm_clock_mhz {
        assert!((1..=10_000).contains(&max), "DVFS max {max} MHz");
    }

    match b.raw_perf_stats() {
        Some(pairs) => {
            for (k, v) in &pairs {
                println!("stat|{k}|{v}");
            }
        }
        None => println!("apple-ci|no PerformanceStatistics dictionary"),
    }

    for tick in 0..3 {
        if tick > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1_000));
        }
        let s = b
            .refresh_dynamic(&devs[0])
            .expect("dynamic refresh never errors");
        let engines = s.engines.as_ref().map(|e| {
            e.iter()
                .map(|x| format!("{}={}", x.name, x.pct))
                .collect::<Vec<_>>()
        });
        println!(
                "apple-ci|tick={tick}|util={:?}|engines={engines:?}|mem_used={:?}|power_mw={:?}|clock_mhz={:?}",
                s.util_pct, s.mem_used_bytes, s.power_mw, s.sm_clock_mhz
            );
        assert!(s.ts_ms > 0);
        if let Some(u) = s.util_pct {
            assert!(u.is_finite() && (0.0..=100.0).contains(&u), "util {u}");
        }
        if let Some(engines) = &s.engines {
            assert!(
                !engines.is_empty(),
                "no engines is None, never an empty list"
            );
            for e in engines {
                assert!(e.name == "Renderer" || e.name == "Tiler", "{}", e.name);
                assert!(e.pct.is_finite() && (0.0..=100.0).contains(&e.pct), "{e:?}");
            }
        }
        if let Some(m) = s.mem_used_bytes {
            assert!(m > 0 && m < (1u64 << 40), "mem_used {m}");
        }
        if let Some(p) = s.power_mw {
            assert!(p < 500_000, "GPU power {p} mW is beyond any Apple SoC");
        }
        if let Some(f) = s.sm_clock_mhz {
            assert!(f <= 10_000, "clock {f} MHz");
            if let Some(max) = info.max_sm_clock_mhz {
                assert!(f <= max, "weighted clock {f} above the DVFS max {max}");
            }
        }
        if tick == 0 {
            // Tier C is an interval measurement: the first tick has no interval.
            assert_eq!(s.power_mw, None, "first tick cannot have a power delta");
            assert_eq!(s.sm_clock_mhz, None, "first tick cannot have residency");
        }
        // Never filled on macOS without a public source (§4.4).
        assert!(s.temp_c.is_none() && s.fan_pct.is_none());
        assert!(s.energy_mj.is_none() && s.mem_clock_mhz.is_none());
        // Throttle is unobservable on this source: None, never an asserted all-false.
        assert_eq!(s.throttle, None);

        // The CI guest, as captured 2026-08-09 (design addendum): Tier B memory is
        // readable, utilization keys and every Tier C GPU channel are absent. If the
        // runner image changes, recapture and tighten to the new reality (§4.5).
        if info.name.contains("Paravirtual") {
            assert!(
                tier_b,
                "the guest's IOAccelerator publishes PerformanceStatistics"
            );
            assert!(!tier_c, "the guest exposes no GPU IOReport channels");
            assert!(
                s.mem_used_bytes.is_some(),
                "guest In use system memory reads"
            );
            assert_eq!(s.util_pct, None, "guest has no utilization source");
            assert_eq!(s.power_mw, None);
            assert_eq!(s.sm_clock_mhz, None);
        }
    }

    let procs = b.refresh_processes(&devs[0]).expect("process refresh");
    assert!(procs.is_empty(), "per-process is OS-prohibited on macOS");

    // Wrong device id is DeviceNotFound, not a panic or a wrong device's data.
    let bogus = crate::model::DeviceId("apple:not-this-one".into());
    assert!(b.static_info(&bogus).is_err());
    assert!(b.refresh_dynamic(&bogus).is_err());
}

/// Grading cycle 3, row 8: an Apple Silicon reporter — the platform labeled "live but
/// unverified" — could not hand back a fixture (only the unshipped macos_probe example
/// wrote `channel|`, nothing wrote `stat|` or the DVFS hex). `doctor --capture` writes
/// all three, and what it writes parses back to the very values it was given — over the
/// committed fixtures, so a capture is committable as-is.
#[test]
fn capture_files_round_trip_through_the_fixture_parsers() {
    let chans = parse_channels(&fixture("channels-m2.txt"));
    let stats = parse_perf_stat_lines(&fixture("perfstats-m1.txt"));
    let dvfs = parse_hex(&fixture("voltage-states9-m2.hex")).unwrap();
    assert!(!chans.is_empty() && !stats.is_empty() && !dvfs.is_empty());
    let files = capture::files_from("test header", Some(&chans), Some(&stats), Some(&dvfs));
    let get = |p: &str| {
        files
            .iter()
            .find(|f| f.path == p)
            .unwrap_or_else(|| panic!("{p}"))
            .contents
            .clone()
    };
    assert_eq!(parse_channels(&get(capture::CHANNELS_FILE)), chans);
    assert_eq!(parse_perf_stat_lines(&get(capture::PERFSTATS_FILE)), stats);
    assert_eq!(parse_hex(&get(capture::DVFS_FILE)).unwrap(), dvfs);
    assert_eq!(
        parse_voltage_states(&parse_hex(&get(capture::DVFS_FILE)).unwrap()),
        parse_voltage_states(&dvfs)
    );
    // A fractional statistic, and a key holding a pipe, survive too.
    let frac = vec![("Odd key|with pipe".to_string(), 0.5)];
    let t = capture::perfstats_text("h", Some(&frac));
    assert_eq!(parse_perf_stat_lines(&t), frac);
}

/// A source that did not answer still gets its file, saying so, and parses as empty —
/// never as a made-up reading. A newline inside a name cannot split a line.
#[test]
fn capture_records_absence_and_never_splits_a_line() {
    let files = capture::files_from("h", None, None, None);
    assert_eq!(files.len(), 3);
    for f in &files {
        assert!(
            f.contents.contains("# absent: "),
            "{}: {}",
            f.path,
            f.contents
        );
    }
    assert!(parse_channels(&files[0].contents).is_empty());
    assert!(parse_perf_stat_lines(&files[1].contents).is_empty());
    assert_eq!(parse_hex(&files[2].contents), Some(Vec::new()));
    let hostile = vec![ChannelDesc {
        group: "Energy\nModel".into(),
        subgroup: String::new(),
        channel: "GPU Energy".into(),
        unit: "mJ".into(),
    }];
    let t = capture::channels_text("h", Some(&hostile));
    let back = parse_channels(&t);
    assert_eq!(back.len(), 1, "{t}");
    assert_eq!(back[0].group, "Energy?Model");
    assert!(capture::channels_text("h", Some(&[])).contains("# absent: "));
}

/// macOS CI leg (and a real Mac): the live capture runs, writes the three files, and
/// every line it writes is one the parsers accept. Printed, so the CI log is a fixture.
#[cfg(all(feature = "apple", target_os = "macos"))]
#[test]
fn apple_live_capture_writes_parseable_fixtures() {
    let files = crate::os_capture::files();
    assert_eq!(files.len(), 3);
    for f in &files {
        println!("== {} ==\n{}", f.path, f.contents);
        for line in f.contents.lines().filter(|l| !l.starts_with('#')) {
            let ok = ChannelDesc::from_line(line).is_some()
                || !parse_perf_stat_lines(line).is_empty()
                || parse_hex(line).is_some();
            assert!(ok, "{}: unparseable line {line:?}", f.path);
        }
    }
}
