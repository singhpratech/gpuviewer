//! Why a metric is "—": the reason a reading is absent, so every frontend can say WHY
//! instead of leaving a bare dash that reads as "broken".
//!
//! Two layers, and the first one wins:
//! 1. **Observed causes.** A backend that SAW why a reading is missing this tick records
//!    it on the sample ([`DynamicSample::note_absent`]: field name → a [`cause`] code) —
//!    an Intel GT asleep in RC6, a fdinfo view that is incomplete because the run is
//!    unprivileged, an Apple tier that did not answer, an NVML call that failed with
//!    something other than NOT_SUPPORTED. [`why_absent_in`] turns the code into text.
//! 2. **Structural reasons.** Otherwise the reason is a fact about the source ([`why_absent`]),
//!    written so it never names a false cause: where a reading can be absent for several
//!    reasons the text names them all ("this board, or this driver"), never guesses one.
//!
//! Metric names are the ones `doctor` and the info panel list ([`METRICS`]); each maps to
//! the sample field it reads ([`FIELDS`]), which is also the key of the observed-cause map.

use crate::model::DynamicSample;

/// Runtime cause codes a backend records with [`DynamicSample::note_absent`]. They travel
/// on the NDJSON stream (`sample.absence`) and are an OPEN set: an unknown code falls back
/// to the structural reason.
pub mod cause {
    /// Intel: the actual-frequency file reads 0 — the GT is power-gated (RC6).
    pub const GT_ASLEEP: &str = "gt_asleep";
    /// A complete per-client view needs root/CAP_SYS_PTRACE; this run is unprivileged.
    pub const NEEDS_PRIVILEGE: &str = "needs_privilege";
    /// The (complete) client scan found no DRM client of this device.
    pub const NO_CLIENTS: &str = "no_clients";
    /// A client opened or closed the device during the interval.
    pub const CLIENT_CHURN: &str = "client_churn";
    /// Clients were visible but printed no engine counters.
    pub const NO_ENGINE_COUNTERS: &str = "no_engine_counters";
    /// The running kernel is older than the interface needs.
    pub const KERNEL_TOO_OLD: &str = "kernel_too_old";
    /// An interval reading on its first sample (needs two).
    pub const FIRST_SAMPLE: &str = "first_sample";
    /// An integrated GPU: no hwmon, VRAM or PCIe link of its own.
    pub const INTEGRATED: &str = "integrated";
    /// Apple Tier B (IOKit PerformanceStatistics) did not answer this tick.
    pub const TIER_B_SILENT: &str = "tier_b_silent";
    /// Apple Tier C (IOReport) is not available on this machine.
    pub const TIER_C_OFF: &str = "tier_c_off";
    /// Apple Tier C is open but produced no reading this tick.
    pub const TIER_C_NO_READING: &str = "tier_c_no_reading";
    /// The tier/source answered, but without this key.
    pub const KEY_ABSENT: &str = "key_absent";
    /// The driver said NOT_SUPPORTED.
    pub const NOT_SUPPORTED: &str = "not_supported";
    /// The driver call failed with an error other than NOT_SUPPORTED.
    pub const QUERY_FAILED: &str = "query_failed";
    /// The driver's library lacks the entry point (older driver).
    pub const DRIVER_TOO_OLD: &str = "driver_too_old";
    /// NVIDIA: MIG mode is on, which makes device-level utilization unsupported.
    pub const MIG_ENABLED: &str = "mig_enabled";
    /// Sampling is off unless opted into (its cost is real).
    pub const OPT_IN: &str = "opt_in";
    /// Windows: the driver does not answer D3DKMT ADAPTERPERFDATA.
    pub const PERFDATA_UNAVAILABLE: &str = "perfdata_unavailable";
    /// Windows: ADAPTERPERFDATA answered but left this field 0 (unreported).
    pub const PERFDATA_ZERO: &str = "perfdata_zero";
    /// AMD: VCN reports encode and decode as one figure (`media_pct`), never split.
    pub const COMBINED_IN_MEDIA: &str = "combined_in_media";
    /// NVIDIA: NVML counts zero fans on this board — an observed fact, not the
    /// ambiguous NOT_SUPPORTED a fan read would otherwise return.
    pub const NO_FAN: &str = "no_fan";

    /// Every code this build emits — the NDJSON spec must list each one (pinned by the
    /// contract suite).
    pub const ALL: [&str; 21] = [
        GT_ASLEEP,
        NEEDS_PRIVILEGE,
        NO_CLIENTS,
        CLIENT_CHURN,
        NO_ENGINE_COUNTERS,
        KERNEL_TOO_OLD,
        FIRST_SAMPLE,
        INTEGRATED,
        TIER_B_SILENT,
        TIER_C_OFF,
        TIER_C_NO_READING,
        KEY_ABSENT,
        NOT_SUPPORTED,
        QUERY_FAILED,
        DRIVER_TOO_OLD,
        MIG_ENABLED,
        OPT_IN,
        PERFDATA_UNAVAILABLE,
        PERFDATA_ZERO,
        COMBINED_IN_MEDIA,
        NO_FAN,
    ];
}

/// `(display name, sample field)` for every per-tick device metric, display order.
pub const TABLE: [(&str, &str); 36] = [
    ("util", "util_pct"),
    ("vram used", "mem_used_bytes"),
    ("power", "power_mw"),
    ("power limit", "power_limit_mw"),
    ("temp", "temp_c"),
    ("fan", "fan_pct"),
    ("sm clock", "sm_clock_mhz"),
    ("mem clock", "mem_clock_mhz"),
    ("encoder", "encoder_pct"),
    ("decoder", "decoder_pct"),
    ("throttle reasons", "throttle"),
    ("pcie gen", "pcie_gen"),
    ("pcie width", "pcie_width"),
    ("ecc", "ecc_uncorrected"),
    ("mem busy", "mem_bw_util_pct"),
    ("energy counter", "energy_mj"),
    ("pstate", "pstate"),
    ("fan rpm", "fan_rpm"),
    ("junction temp", "temp_junction_c"),
    ("mem temp", "temp_mem_c"),
    ("voltage", "voltage_mv"),
    ("engines", "engines"),
    ("util engine", "util_engine"),
    ("ecc corrected", "ecc_corrected"),
    ("retired pages", "retired_pages"),
    ("remapped rows", "remapped_rows"),
    ("bar1 used", "bar1_used_bytes"),
    ("gtt used", "gtt_used_bytes"),
    ("graphics clock", "graphics_clock_mhz"),
    ("video clock", "video_clock_mhz"),
    ("pcie throughput", "pcie_tx_kb_s"),
    ("media", "media_pct"),
    ("rc6", "rc6_pct"),
    ("mig", "mig"),
    ("nvlink", "nvlink"),
    ("pcie rx", "pcie_rx_kb_s"),
];

const fn col<const N: usize>(t: [(&'static str, &'static str); N], i: usize) -> [&'static str; N] {
    let mut out = [""; N];
    let mut k = 0;
    while k < N {
        out[k] = if i == 0 { t[k].0 } else { t[k].1 };
        k += 1;
    }
    out
}

/// The metric names [`metric_presence`] reports, in order.
pub const METRICS: [&str; 36] = col(TABLE, 0);
/// The sample field each of [`METRICS`] reads (same order).
pub const FIELDS: [&str; 36] = col(TABLE, 1);

/// The sample field a display metric reads (`"sm clock"` → `"sm_clock_mhz"`).
pub fn field_of(metric: &str) -> Option<&'static str> {
    TABLE.iter().find(|(m, _)| *m == metric).map(|(_, f)| *f)
}

/// Every per-tick device metric, by its display name, with whether `s` carries it.
/// Declaration order is display order.
pub fn metric_presence(s: &DynamicSample) -> [(&'static str, bool); 36] {
    let present = [
        s.util_pct.is_some(),
        s.mem_used_bytes.is_some(),
        s.power_mw.is_some(),
        s.power_limit_mw.is_some(),
        s.temp_c.is_some(),
        s.fan_pct.is_some(),
        s.sm_clock_mhz.is_some(),
        s.mem_clock_mhz.is_some(),
        s.encoder_pct.is_some(),
        s.decoder_pct.is_some(),
        s.throttle.is_some(),
        s.pcie_gen.is_some(),
        s.pcie_width.is_some(),
        s.ecc_uncorrected.is_some(),
        s.mem_bw_util_pct.is_some(),
        s.energy_mj.is_some(),
        s.pstate.is_some(),
        s.fan_rpm.is_some(),
        s.temp_junction_c.is_some(),
        s.temp_mem_c.is_some(),
        s.voltage_mv.is_some(),
        s.engines.is_some(),
        s.util_engine.is_some(),
        s.ecc_corrected.is_some(),
        s.retired_pages.is_some(),
        s.remapped_rows.is_some(),
        s.bar1_used_bytes.is_some(),
        s.gtt_used_bytes.is_some(),
        s.graphics_clock_mhz.is_some(),
        s.video_clock_mhz.is_some(),
        s.pcie_tx_kb_s.is_some(),
        s.media_pct.is_some(),
        s.rc6_pct.is_some(),
        s.mig.is_some(),
        s.nvlink.is_some(),
        s.pcie_rx_kb_s.is_some(),
    ];
    let mut out = [("", false); 36];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (METRICS[i], present[i]);
    }
    out
}

/// Whether `metric` is a reading `backend` could ever provide. Vendor-specific readings
/// (NVIDIA BAR1, AMD GTT, Intel RC6, …) are not listed as "absent" on other vendors:
/// "no BAR1 on an Intel iGPU" is noise, not information. The mock simulates all three
/// vendors under one backend name, so every metric applies to it.
pub fn applies(backend: &str, metric: &str) -> bool {
    const NVIDIA_ONLY: [&str; 9] = [
        "retired pages",
        "remapped rows",
        "bar1 used",
        "graphics clock",
        "video clock",
        "pcie throughput",
        "pcie rx",
        "mig",
        "nvlink",
    ];
    if backend == "mock" {
        return true;
    }
    if NVIDIA_ONLY.contains(&metric) {
        return backend == "nvidia";
    }
    match metric {
        "gtt used" | "media" => backend == "amd",
        "rc6" => backend == "intel",
        "ecc corrected" => matches!(backend, "nvidia" | "amd"),
        // Only WDDM headlines an engine.
        "util engine" => false,
        _ => true,
    }
}

/// How many readings `backend` could ever provide — the denominator for "N of M
/// readings unavailable" ("pcie rx" rides with "pcie throughput", so it is not counted
/// twice; vendor-specific readings of other vendors are not counted at all).
pub fn applicable_count(backend: &str) -> usize {
    METRICS
        .iter()
        .filter(|&&m| m != "pcie rx" && applies(backend, m))
        .count()
}

/// Absent metrics of `s` that apply to `backend`, each with its reason — the observed
/// cause when the backend recorded one, else the source's structural reason.
pub fn absent_with_reasons(backend: &str, s: &DynamicSample) -> Vec<(&'static str, &'static str)> {
    metric_presence(s)
        .into_iter()
        // "pcie rx" rides with "pcie throughput" (one opt-in, one reason).
        .filter(|&(m, ok)| !ok && m != "pcie rx" && applies(backend, m))
        .map(|(m, _)| (m, why_absent_in(backend, m, s)))
        .collect()
}

/// The same list grouped by reason, first-appearance order: `[(reason, [metrics])]` —
/// compact enough for a narrow panel ("temp, fan, power: no hwmon on this iGPU").
pub fn absent_grouped(backend: &str, s: &DynamicSample) -> Vec<(&'static str, Vec<&'static str>)> {
    let mut out: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    for (m, why) in absent_with_reasons(backend, s) {
        match out.iter_mut().find(|(r, _)| *r == why) {
            Some((_, ms)) => ms.push(m),
            None => out.push((why, vec![m])),
        }
    }
    out
}

/// Why `metric` is absent from `s` on `backend`: the cause the backend observed this
/// tick when it recorded one (and the code is known here), else [`why_absent`].
pub fn why_absent_in(backend: &str, metric: &str, s: &DynamicSample) -> &'static str {
    field_of(metric)
        .and_then(|f| s.absence_cause(f))
        .and_then(|code| cause_text(backend, metric, code))
        .unwrap_or_else(|| why_absent(backend, metric))
}

const HWMON_METRICS: [&str; 8] = [
    "power",
    "power limit",
    "temp",
    "fan",
    "fan rpm",
    "junction temp",
    "mem temp",
    "voltage",
];

/// The text for an observed cause `code`, worded for `backend`/`metric`. `None` for a
/// code this build does not know (an open set on the wire) — the caller falls back to
/// the structural reason rather than inventing one.
pub fn cause_text(backend: &str, metric: &str, code: &str) -> Option<&'static str> {
    use cause::*;
    let hw = HWMON_METRICS.contains(&metric);
    Some(match (backend, code) {
        (_, GT_ASLEEP) => "GT asleep (RC6) — no clock while idle",
        (_, NO_FAN) => {
            "NVML counts 0 fans on this board (passively cooled, or cooled by the chassis)"
        }
        ("intel", NEEDS_PRIVILEGE) => {
            "a device figure needs every client's fdinfo — only your own clients are \
             visible (run as root or with CAP_SYS_PTRACE)"
        }
        ("amd", NEEDS_PRIVILEGE) => {
            "a device-level split needs every client's fdinfo — only your own clients \
             are visible (run as root or with CAP_SYS_PTRACE)"
        }
        (_, NO_CLIENTS) => "no GPU clients: nothing has this GPU open right now",
        (_, CLIENT_CHURN) => {
            "a client opened or closed the GPU during the interval — refused rather than \
             understated"
        }
        (_, NO_ENGINE_COUNTERS) => {
            "the GPU's clients print no engine busy counters (the driver did not expose them)"
        }
        ("intel", KERNEL_TOO_OLD) => {
            "fdinfo engine counters need i915 5.19+ / xe 6.11+, and this kernel is older"
        }
        (_, KERNEL_TOO_OLD) => "this kernel is older than the interface needs",
        (_, FIRST_SAMPLE) => "an interval reading — the first sample has no interval yet",
        ("intel", INTEGRATED) if hw => {
            "integrated GPU: no hwmon of its own (its temperature and power are the CPU \
             package's)"
        }
        (_, INTEGRATED) => match metric {
            "vram used" => "integrated GPU: no VRAM — it shares system RAM",
            "pcie gen" | "pcie width" => "integrated GPU: on-die, no PCIe link of its own",
            _ => "integrated GPU: no such reading of its own",
        },
        (_, TIER_B_SILENT) => "IOKit PerformanceStatistics (Tier B) did not answer this tick",
        (_, TIER_C_OFF) => {
            "IOReport (Tier C) is unavailable on this Mac (library or GPU channels missing)"
        }
        (_, TIER_C_NO_READING) => {
            "IOReport (Tier C) gave no reading this tick (interval readings need two \
             samples)"
        }
        (_, KEY_ABSENT) => "the source answered, but this GPU/OS does not publish this reading",
        ("nvidia", NOT_SUPPORTED) => "NVML returned NOT_SUPPORTED for this board or driver",
        (_, NOT_SUPPORTED) => "the driver reports this reading as not supported",
        ("nvidia", QUERY_FAILED) => {
            "the NVML call failed this tick (an error other than NOT_SUPPORTED)"
        }
        (_, QUERY_FAILED) => "the driver query failed this tick",
        ("nvidia", DRIVER_TOO_OLD) => "this driver's NVML lacks the call (older driver)",
        (_, DRIVER_TOO_OLD) => "the driver lacks the call (older driver)",
        (_, MIG_ENABLED) => {
            "MIG mode is on: NVML reports utilization per MIG instance only (needs DCGM), \
             not for the whole GPU"
        }
        (_, OPT_IN) => {
            "off by default — each NVML read blocks ~20 ms; enable with --pcie-throughput \
             or pcie_throughput = true"
        }
        (_, PERFDATA_UNAVAILABLE) => {
            "the driver does not answer D3DKMT ADAPTERPERFDATA (WDDM 2.4+ drivers that \
             implement it only)"
        }
        (_, PERFDATA_ZERO) => {
            "the driver answers D3DKMT ADAPTERPERFDATA but leaves this field 0 (unreported)"
        }
        (_, COMBINED_IN_MEDIA) => {
            "VCN reports encode and decode as one combined figure (see media) — never split"
        }
        _ => return None,
    })
}

/// Why `metric` is absent on `backend`, from the source's structure alone (no runtime
/// observation). Unknown pairs get the honest generic reason. Never names a single cause
/// where several are possible.
pub fn why_absent(backend: &str, metric: &str) -> &'static str {
    let hw = HWMON_METRICS.contains(&metric);
    match backend {
        "nvidia" => match metric {
            "fan" | "fan rpm" => {
                "NVML reports no fan on this board (passively cooled, laptop, or datacenter)"
            }
            "util" | "mem busy" | "encoder" | "decoder" => {
                "NVML returned NOT_SUPPORTED (normal with MIG enabled, and on some boards)"
            }
            "engines" => "NVML has no per-engine busy breakdown beyond util/enc/dec",
            "ecc" | "ecc corrected" => {
                "ECC is off or not present on this board (consumer GeForce has none)"
            }
            "junction temp" | "mem temp" => {
                "NVML exposes only the core temperature on this board/driver"
            }
            "energy counter" => "NVML's energy counter needs Volta or newer",
            "retired pages" => {
                "page retirement needs ECC memory (pre-Ampere datacenter boards); this board \
                 has no readable ECC counter or does not retire pages"
            }
            "remapped rows" => {
                "row remapping needs ECC memory (Ampere+ datacenter boards); this board has \
                 no readable ECC counter or does not remap rows"
            }
            "pcie throughput" | "pcie rx" => {
                "not sampled unless opted in (--pcie-throughput: each read blocks ~20 ms), \
                 or NVML returned NOT_SUPPORTED"
            }
            "mig" => "no MIG support on this GPU (A100/H100-class datacenter parts only)",
            "nvlink" => "no NVLink on this board (NVML NOT_SUPPORTED on link 0)",
            "voltage" => "NVML has no public voltage query",
            _ => "NVML returned NOT_SUPPORTED for this board or driver",
        },
        "amd" => match metric {
            "energy counter" => "amdgpu hwmon has no cumulative energy counter",
            "pstate" => "amdgpu's DPM level is not a P-state on NVML's scale — not mapped",
            _ if hw => "no amdgpu hwmon channel for it on this card/kernel",
            "util" => "gpu_busy_percent is not exposed (APU or older kernel)",
            "mem busy" => "mem_busy_percent is not exposed (APUs and some boards)",
            "vram used" => "mem_info_vram_used is not exposed on this card",
            "gtt used" => "mem_info_gtt_used is not exposed on this card/kernel",
            "sm clock" | "mem clock" => "pp_dpm_* clock tables are not exposed on this card",
            "encoder" | "decoder" => {
                "VCN reports encode and decode as one combined figure (media), when \
                 gpu_metrics exposes it — never split into two"
            }
            "media" => "gpu_metrics exposes no multimedia (VCN/UVD) activity on this card/firmware",
            "engines" => "amdgpu sysfs has no per-engine busy breakdown",
            "throttle reasons" => {
                "no decodable gpu_metrics node (APU, older kernel, or unknown revision)"
            }
            "ecc" | "ecc corrected" => {
                "no RAS ECC counters (ras/umc_err_count) on this card — consumer Radeons \
                 have none"
            }
            "pcie gen" | "pcie width" => {
                "no slot link readable: an APU has none, and an unrecognized bridge \
                 topology is not guessed at"
            }
            _ => "not exposed by amdgpu sysfs on this card/kernel",
        },
        "intel" => match metric {
            "fan" => "Intel hwmon fans report RPM only (see fan rpm) — no percent to derive",
            _ if hw => {
                "no Intel hwmon here: integrated GPUs have none; discrete needs kernel 6.12+ \
                 (i915) / 6.15+ (xe)"
            }
            "vram used" => {
                "no device-wide VRAM-used counter (integrated GPUs have no VRAM; xe has no \
                 sysfs for it)"
            }
            "util" | "engines" => {
                "no complete engine-busy view: it needs every client's fdinfo (root or \
                 CAP_SYS_PTRACE), two samples over a steady client set, and i915 5.19+ / \
                 xe 6.11+"
            }
            "encoder" | "decoder" => {
                "device-level video busy is behind the PMU privilege wall (per-process only)"
            }
            "mem clock" | "mem busy" => "no unprivileged sysfs for it on i915 or xe",
            "sm clock" => {
                "no actual-frequency file (gt_act_freq_mhz / freq0/act_freq) on this kernel"
            }
            "energy counter" => {
                "the hwmon energy counter is turned into power on one channel's scope, not \
                 re-labeled as device energy"
            }
            "rc6" => "no RC6/idle residency file (rc6_residency_ms / gtidle) on this kernel",
            "ecc" | "pstate" => "i915/xe expose no such counter",
            "pcie gen" | "pcie width" => {
                "the card's link files describe its internal switch port, not the slot — \
                 not shown rather than misread"
            }
            "throttle reasons" => "the GT throttle_reason files are absent on this kernel",
            _ => "not exposed by i915/xe sysfs on this kernel",
        },
        "wddm" => match metric {
            "temp" | "fan rpm" | "mem clock" => {
                "not in this driver's D3DKMT ADAPTERPERFDATA answer (unimplemented or \
                 unreported)"
            }
            "power" => {
                "D3DKMT ADAPTERPERFDATA reports power only as a share of an unstated \
                 maximum, not watts — not converted"
            }
            _ => {
                "Windows' cross-vendor GPU surfaces (PDH/D3DKMT) do not expose it, and \
                 gpuviewer links no vendor SDK"
            }
        },
        "apple" => match metric {
            "fan" | "fan rpm" | "ecc" | "pcie gen" | "pcie width" => {
                "Apple Silicon has no such per-GPU reading"
            }
            "util" => {
                "neither IOKit PerformanceStatistics (Tier B) nor IOReport residency \
                 (Tier C) gave a reading"
            }
            "vram used" | "engines" => "IOKit PerformanceStatistics (Tier B) did not provide it",
            "power" | "sm clock" => "IOReport (Tier C) did not provide it",
            "mem clock" => "unified memory: no separately clocked VRAM",
            _ => {
                "no public or sudo-free source on macOS (temperature, fan and throttle live \
                 behind private SMC keys)"
            }
        },
        "mock" => "the simulation does not model it",
        _ => "not reported by this source",
    }
}

#[cfg(test)]
mod tests {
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
}
