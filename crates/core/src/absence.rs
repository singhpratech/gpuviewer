//! Why a metric is "—": the per-source reason a reading is absent, so every frontend can
//! say WHY instead of leaving a bare dash that reads as "broken".
//!
//! The reasons are STRUCTURAL facts about each source — what the driver interface does
//! not expose, or exposes only on some boards/kernels — written once here and shared by
//! `doctor`, the TUI info panel and the GUI. They never claim more than the source
//! documents: where a reading is absent for one of several possible reasons, the reason
//! names them all ("this board, or this driver"), never guesses which.
//!
//! Metric names are the ones `doctor` and the info panel list ([`METRICS`]).

use crate::model::DynamicSample;

/// Every per-tick device metric, by its display name, with whether `s` carries it.
/// Declaration order is display order.
pub fn metric_presence(s: &DynamicSample) -> [(&'static str, bool); 23] {
    [
        ("util", s.util_pct.is_some()),
        ("vram used", s.mem_used_bytes.is_some()),
        ("power", s.power_mw.is_some()),
        ("power limit", s.power_limit_mw.is_some()),
        ("temp", s.temp_c.is_some()),
        ("fan", s.fan_pct.is_some()),
        ("sm clock", s.sm_clock_mhz.is_some()),
        ("mem clock", s.mem_clock_mhz.is_some()),
        ("encoder", s.encoder_pct.is_some()),
        ("decoder", s.decoder_pct.is_some()),
        ("throttle reasons", s.throttle.is_some()),
        ("pcie gen", s.pcie_gen.is_some()),
        ("pcie width", s.pcie_width.is_some()),
        ("ecc", s.ecc_uncorrected.is_some()),
        ("mem busy", s.mem_bw_util_pct.is_some()),
        ("energy counter", s.energy_mj.is_some()),
        ("pstate", s.pstate.is_some()),
        ("fan rpm", s.fan_rpm.is_some()),
        ("junction temp", s.temp_junction_c.is_some()),
        ("mem temp", s.temp_mem_c.is_some()),
        ("voltage", s.voltage_mv.is_some()),
        ("engines", s.engines.is_some()),
        ("util engine", s.util_engine.is_some()),
    ]
}

/// The metric names [`metric_presence`] reports, in order.
pub const METRICS: [&str; 23] = [
    "util",
    "vram used",
    "power",
    "power limit",
    "temp",
    "fan",
    "sm clock",
    "mem clock",
    "encoder",
    "decoder",
    "throttle reasons",
    "pcie gen",
    "pcie width",
    "ecc",
    "mem busy",
    "energy counter",
    "pstate",
    "fan rpm",
    "junction temp",
    "mem temp",
    "voltage",
    "engines",
    "util engine",
];

/// Absent metrics of `s` (skipping `util engine`, which only WDDM headlines), each
/// with its reason for the source `backend` (`StaticInfo::backend`).
pub fn absent_with_reasons(backend: &str, s: &DynamicSample) -> Vec<(&'static str, &'static str)> {
    metric_presence(s)
        .into_iter()
        .filter(|&(m, ok)| !ok && m != "util engine")
        .map(|(m, _)| (m, why_absent(backend, m)))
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

/// Why `metric` is absent on `backend`. Unknown pairs get the honest generic reason.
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
            "ecc" => "ECC is off or not present on this board (consumer GeForce has none)",
            "junction temp" | "mem temp" => {
                "NVML exposes only the core temperature on this board/driver"
            }
            "energy counter" => "NVML's energy counter needs Volta or newer",
            _ => "NVML returned NOT_SUPPORTED for this board or driver",
        },
        "amd" => match metric {
            "energy counter" => "amdgpu hwmon has no cumulative energy counter",
            "pstate" => "amdgpu's DPM level is not a P-state on NVML's scale — not mapped",
            _ if hw => "no amdgpu hwmon channel for it on this card/kernel",
            "util" => "gpu_busy_percent is not exposed (APU or older kernel)",
            "mem busy" => "mem_busy_percent is not exposed (APUs and some boards)",
            "vram used" => "mem_info_vram_used is not exposed on this card",
            "sm clock" | "mem clock" => "pp_dpm_* clock tables are not exposed on this card",
            "encoder" | "decoder" => {
                "VCN activity is in gpu_metrics, but gpuviewer does not decode it yet"
            }
            "engines" => "amdgpu sysfs has no per-engine busy breakdown",
            "throttle reasons" => {
                "no decodable gpu_metrics node (APU, older kernel, or unknown revision)"
            }
            "ecc" => "RAS counters (datacenter parts only) are not decoded yet",
            "pcie gen" | "pcie width" => {
                "the card's link files describe its internal switch port, not the slot — \
                 not shown rather than misread"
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
                "no engine busy counters readable (needs i915 5.19+ / xe 6.11+ fdinfo, \
                 complete only with privileges)"
            }
            "encoder" | "decoder" => {
                "device-level video busy is behind the PMU privilege wall (per-process only)"
            }
            "mem clock" | "mem busy" => "no unprivileged sysfs for it on i915 or xe",
            "ecc" | "pstate" => "i915/xe expose no such counter",
            "pcie gen" | "pcie width" => {
                "the card's link files describe its internal switch port, not the slot — \
                 not shown rather than misread"
            }
            "throttle reasons" => "the GT throttle_reason files are absent on this kernel",
            _ => "not exposed by i915/xe sysfs on this kernel",
        },
        "wddm" => {
            "Windows' cross-vendor GPU counters (PDH/D3DKMT) do not expose it — by design, \
             not a fault"
        }
        "apple" => match metric {
            "fan" | "fan rpm" | "ecc" | "pcie gen" | "pcie width" => {
                "Apple Silicon has no such per-GPU reading"
            }
            _ => {
                "public Metal does not expose it; the private IOReport tier is off until \
                 verified on real hardware"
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
        assert!(why_absent("amd", "pcie gen").contains("switch port"));
        assert!(why_absent("nvidia", "fan").contains("fan"));
        assert_eq!(why_absent("other", "temp"), "not reported by this source");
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
}
