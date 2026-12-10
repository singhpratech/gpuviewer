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

use crate::model::{DeviceLimits, DynamicSample, ProcessSample, StaticInfo};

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
    /// Per process (NVIDIA, Linux): NVML returned no utilization sample for this pid
    /// since the last tick — it ran no GPU work in that window.
    pub const NO_UTIL_SAMPLE: &str = "no_util_sample";
    /// The process's `/proc` entry (or fdinfo) is unreadable to this user.
    pub const PROC_UNREADABLE: &str = "proc_unreadable";
    /// Intel: an hwmon energy counter exists, and is read as POWER on its one channel's
    /// scope — not re-labeled as whole-device energy.
    pub const ENERGY_AS_POWER: &str = "energy_as_power";
    /// AMD: `gpu_metrics` carries an energy accumulator whose unit is undocumented and
    /// differs by ASIC — present, but not converted rather than guessed.
    pub const UNIT_UNDOCUMENTED: &str = "unit_undocumented";

    /// Every code this build emits — the NDJSON spec must list each one (pinned by the
    /// contract suite).
    pub const ALL: [&str; 25] = [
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
        NO_UTIL_SAMPLE,
        PROC_UNREADABLE,
        ENERGY_AS_POWER,
        UNIT_UNDOCUMENTED,
    ];
}

/// `(display name, sample field)` for every per-tick device metric, display order.
pub const TABLE: [(&str, &str); 43] = [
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
    ("encoder sessions", "encoder_sessions"),
    ("clocks-event time", "clocks_event"),
    ("fb reserved", "mem_reserved_bytes"),
    ("thermal margin", "temp_margin_c"),
    ("pcie replays", "pcie_replay_count"),
    ("frame capture", "fbc_sessions"),
    ("requested clock", "requested_clock_mhz"),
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
pub const METRICS: [&str; 43] = col(TABLE, 0);
/// The sample field each of [`METRICS`] reads (same order).
pub const FIELDS: [&str; 43] = col(TABLE, 1);

/// The sample field a display metric reads (`"sm clock"` → `"sm_clock_mhz"`).
pub fn field_of(metric: &str) -> Option<&'static str> {
    TABLE.iter().find(|(m, _)| *m == metric).map(|(_, f)| *f)
}

/// Every per-tick device metric, by its display name, with whether `s` carries it.
/// Declaration order is display order.
pub fn metric_presence(s: &DynamicSample) -> [(&'static str, bool); 43] {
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
        s.encoder_sessions.is_some(),
        s.clocks_event.is_some_and(|c| !c.is_empty()),
        s.mem_reserved_bytes.is_some(),
        s.temp_margin_c.is_some(),
        s.pcie_replay_count.is_some(),
        s.fbc_sessions.is_some(),
        s.requested_clock_mhz.is_some(),
    ];
    let mut out = [("", false); 43];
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
    const NVIDIA_ONLY: [&str; 15] = [
        "fb reserved",
        "thermal margin",
        "pcie replays",
        "frame capture",
        "encoder sessions",
        "clocks-event time",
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
        "rc6" | "requested clock" => backend == "intel",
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
        ("intel", INTEGRATED) if hw || metric == "energy counter" => {
            "integrated GPU: no hwmon of its own (its temperature, power and energy are \
             the CPU package's)"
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
        ("amd", KEY_ABSENT) if metric == "energy counter" => {
            "no energy counter: amdgpu hwmon has none, and this card's gpu_metrics revision \
             carries no energy accumulator (or its firmware leaves it unset)"
        }
        ("intel", KEY_ABSENT) if metric == "energy counter" => {
            "this card's hwmon has no energy<N>_input counter on this kernel"
        }
        (_, KEY_ABSENT) => "the source answered, but this GPU/OS does not publish this reading",
        (_, ENERGY_AS_POWER) => {
            "the hwmon energy counter covers one channel's scope (card, or xe's GPU \
             package) — it is shown as power, not re-labeled as whole-device energy"
        }
        (_, UNIT_UNDOCUMENTED) => {
            "gpu_metrics carries an energy accumulator, but its unit is undocumented and \
             differs by ASIC — not converted rather than guessed"
        }
        ("nvidia", NOT_SUPPORTED) if metric == "engines" => {
            "NVML returned NOT_SUPPORTED for the JPEG and OFA engines on this board or \
             driver (graphics/compute is the util duty-cycle; encoder and decoder are \
             their own readings)"
        }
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
        (_, NO_UTIL_SAMPLE) => {
            "no NVML utilization sample for this process since the last tick — it ran no \
             GPU work in that window"
        }
        (_, PROC_UNREADABLE) => {
            "this process's /proc entry is unreadable here (another user's process under \
             hidepid, or it just exited)"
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
            "engines" => {
                "no JPEG/OFA engine reading: NVML NOT_SUPPORTED on this board, or a driver \
                 without the calls (graphics/compute is the util duty-cycle; encoder and \
                 decoder are their own readings)"
            }
            "fb reserved" => {
                "NVML's memory query (nvmlDeviceGetMemoryInfo_v2, R510+) did not answer on \
                 this driver"
            }
            "thermal margin" => {
                "NVML returned NOT_SUPPORTED for the thermal margin \
                 (nvmlDeviceGetMarginTemperature) on this board or driver"
            }
            "pcie replays" => "NVML returned NOT_SUPPORTED for the PCIe replay counter",
            "frame capture" => {
                "NVML returned NOT_SUPPORTED for frame-buffer-capture (NvFBC) statistics on \
                 this board or driver"
            }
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
            "encoder sessions" => {
                "NVML returned NOT_SUPPORTED for encoder statistics (no NVENC on this board, \
                 or this driver)"
            }
            "clocks-event time" => {
                "NVML returned none of the clocks-event (throttle) duration counters on this \
                 board/driver"
            }
            "nvlink" => "no NVLink on this board (NVML NOT_SUPPORTED on link 0)",
            "voltage" => "NVML has no public voltage query",
            _ => "NVML returned NOT_SUPPORTED for this board or driver",
        },
        "amd" => match metric {
            "energy counter" => {
                "no energy counter: amdgpu hwmon has none, and no decodable gpu_metrics node \
                 is readable here"
            }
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
            // No cause observed means no hwmon at all on a discrete card: the same
            // kernel gate as its temperatures (an iGPU and a present hwmon record theirs).
            "energy counter" => {
                "no Intel hwmon here: discrete cards need kernel 6.12+ (i915) / 6.15+ (xe)"
            }
            "requested clock" => {
                "no requested-frequency file (gt_cur_freq_mhz / freq0/cur_freq), or no \
                 actual-frequency file to show it beside"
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

// ---- static facts (StaticInfo + DeviceLimits) ---------------------------------------

/// `(display name, field)` for every once-queried threshold/limit, display order. The
/// field is the [`StaticInfo`]/[`crate::model::DeviceLimits`] member, and the key of
/// `DeviceLimits::absence`. "power limit range" reads `power_limit_min_mw` (min and max
/// ride together).
pub const STATIC_TABLE: [(&str, &str); 21] = [
    ("slowdown at", "temp_slowdown_c"),
    ("target temp", "temp_target_c"),
    ("max operating temp", "temp_max_op_c"),
    ("mem max temp", "temp_mem_max_op_c"),
    ("critical at", "temp_crit_c"),
    ("shutdown at", "temp_shutdown_c"),
    ("junction critical", "temp_junction_crit_c"),
    ("junction shutdown", "temp_junction_shutdown_c"),
    ("mem critical", "temp_mem_crit_c"),
    ("mem shutdown", "temp_mem_shutdown_c"),
    ("default power limit", "power_limit_default_mw"),
    ("power limit range", "power_limit_min_mw"),
    ("max mem clock", "max_mem_clock_mhz"),
    ("max video clock", "max_video_clock_mhz"),
    ("persistence mode", "persistence_mode"),
    ("compute mode", "compute_mode"),
    ("clock floor", "clock_floor_mhz"),
    ("efficient clock", "clock_efficient_mhz"),
    ("min clock cap", "clock_min_cap_mhz"),
    ("max clock cap", "clock_max_cap_mhz"),
    ("boost clock", "clock_boost_mhz"),
];

/// Every static threshold/limit by display name, with whether `i` carries it.
pub fn static_presence(i: &StaticInfo) -> [(&'static str, bool); 21] {
    let l = &i.limits;
    let present = [
        i.temp_slowdown_c.is_some(),
        l.temp_target_c.is_some(),
        l.temp_max_op_c.is_some(),
        l.temp_mem_max_op_c.is_some(),
        l.temp_crit_c.is_some(),
        l.temp_shutdown_c.is_some(),
        l.temp_junction_crit_c.is_some(),
        l.temp_junction_shutdown_c.is_some(),
        l.temp_mem_crit_c.is_some(),
        l.temp_mem_shutdown_c.is_some(),
        l.power_limit_default_mw.is_some(),
        l.power_limit_min_mw.is_some() || l.power_limit_max_mw.is_some(),
        l.max_mem_clock_mhz.is_some(),
        l.max_video_clock_mhz.is_some(),
        l.persistence_mode.is_some(),
        l.compute_mode.is_some(),
        l.clock_floor_mhz.is_some(),
        l.clock_efficient_mhz.is_some(),
        l.clock_min_cap_mhz.is_some(),
        l.clock_max_cap_mhz.is_some(),
        l.clock_boost_mhz.is_some(),
    ];
    let mut out = [("", false); 21];
    for (k, o) in out.iter_mut().enumerate() {
        *o = (STATIC_TABLE[k].0, present[k]);
    }
    out
}

/// Whether static `metric` is something `backend` could ever report (vendor-scoped like
/// [`applies`]; the mock plays every vendor).
pub fn static_applies(backend: &str, metric: &str) -> bool {
    const NVIDIA: [&str; 10] = [
        "target temp",
        "max operating temp",
        "mem max temp",
        "shutdown at",
        "default power limit",
        "power limit range",
        "max mem clock",
        "max video clock",
        "persistence mode",
        "compute mode",
    ];
    const AMD: [&str; 9] = [
        "critical at",
        "shutdown at",
        "junction critical",
        "junction shutdown",
        "mem critical",
        "mem shutdown",
        "default power limit",
        "power limit range",
        "max mem clock",
    ];
    const INTEL: [&str; 5] = [
        "clock floor",
        "efficient clock",
        "min clock cap",
        "max clock cap",
        "boost clock",
    ];
    match backend {
        "mock" => true,
        _ if metric == "slowdown at" => true,
        "nvidia" => NVIDIA.contains(&metric),
        "amd" => AMD.contains(&metric),
        "intel" => INTEL.contains(&metric),
        _ => false,
    }
}

/// Absent static facts of `i` that apply to `backend`, each with its reason. The mock
/// is scoped to the vendor it plays (its NVIDIA board lists no amdgpu thresholds).
pub fn static_absent_with_reasons(backend: &str, i: &StaticInfo) -> Vec<(&'static str, String)> {
    let scope = crate::readings::scope_backend(backend, i.vendor);
    static_presence(i)
        .into_iter()
        .filter(|&(m, ok)| !ok && static_applies(scope, m))
        .map(|(m, _)| (m, why_static_absent_in(backend, m, &i.limits)))
        .collect()
}

/// Why static `metric` is absent on `backend`: the cause observed at startup when one
/// was recorded, else the structural reason. AMD's "slowdown at" names the critical
/// threshold that IS shown instead, with its value.
pub fn why_static_absent_in(backend: &str, metric: &str, l: &DeviceLimits) -> String {
    let field = STATIC_TABLE
        .iter()
        .find(|(m, _)| *m == metric)
        .map(|(_, f)| *f);
    if let Some(t) = field
        .and_then(|f| l.absence_cause(f))
        .and_then(|code| cause_text(backend, metric, code))
    {
        return t.to_string();
    }
    if backend == "amd" && metric == "slowdown at" {
        let crit = l
            .temp_crit_c
            .or(l.temp_junction_crit_c)
            .map(|c| format!("; critical {c:.0} °C is shown below"))
            .unwrap_or_default();
        return format!(
            "amdgpu exposes no slowdown knee — its hwmon thresholds are critical \
             (temp*_crit) and shutdown (temp*_emergency){crit}"
        );
    }
    why_static_absent(backend, metric).to_string()
}

/// The structural reason a static fact is absent.
pub fn why_static_absent(backend: &str, metric: &str) -> &'static str {
    match (backend, metric) {
        ("nvidia", "mem max temp") => {
            "NVML returned NOT_SUPPORTED (boards without a memory temperature sensor — most \
             GeForce)"
        }
        ("nvidia", "persistence mode") => {
            "NVML returned NOT_SUPPORTED (persistence mode exists on Linux only)"
        }
        ("nvidia", _) => "NVML returned NOT_SUPPORTED for this board or driver",
        ("amd", "default power limit" | "power limit range") => {
            "no hwmon power1_cap_default / _min / _max on this card/kernel"
        }
        ("amd", "max mem clock") => "pp_dpm_mclk is not exposed on this card",
        ("amd", _) => "no hwmon temp*_crit / temp*_emergency file for this channel on this card",
        ("intel", "boost clock") => {
            "no boost-frequency file: i915 has gt_boost_freq_mhz, xe has none"
        }
        ("intel", "clock floor") => "no gt_RPn_freq_mhz / freq0/rpn_freq on this kernel",
        ("intel", "efficient clock") => "no gt_RP1_freq_mhz / freq0/rpe_freq on this kernel",
        ("intel", "min clock cap") => "no gt_min_freq_mhz / freq0/min_freq on this kernel",
        ("intel", "max clock cap") => "no gt_max_freq_mhz / freq0/max_freq on this kernel",
        ("intel", _) => "i915/xe expose no thermal slowdown threshold",
        ("wddm", _) => {
            "Windows' cross-vendor GPU surfaces (PDH/D3DKMT) expose no temperature threshold"
        }
        ("apple", _) => "no public or sudo-free source for a GPU temperature threshold on macOS",
        ("mock", _) => "the simulation does not model it",
        _ => "not reported by this source",
    }
}

// ---- per-process columns -------------------------------------------------------------

/// `(display name, ProcessSample field)` for the per-process columns a backend may leave
/// `None`. The field is the key of `ProcessSample::absence`.
pub const PROC_COLUMNS: [(&str, &str); 11] = [
    ("vram", "mem_bytes"),
    ("util", "util_pct"),
    ("cpu", "cpu_pct"),
    ("enc", "enc_pct"),
    ("dec", "dec_pct"),
    ("user", "user"),
    ("start time", "start_ms"),
    ("cmdline", "cmdline"),
    ("host mem", "host_mem_bytes"),
    ("gpu mem (system RAM)", "gpu_sysmem_bytes"),
    ("mem busy", "mem_bw_util_pct"),
];

/// Whether `p` carries the per-process column `field`.
pub fn proc_present(p: &ProcessSample, field: &str) -> bool {
    match field {
        "mem_bytes" => p.mem_bytes.is_some(),
        "util_pct" => p.util_pct.is_some(),
        "cpu_pct" => p.cpu_pct.is_some(),
        "enc_pct" => p.enc_pct.is_some(),
        "dec_pct" => p.dec_pct.is_some(),
        "user" => p.user.is_some(),
        "start_ms" => p.start_ms.is_some(),
        "cmdline" => p.cmdline.is_some(),
        "host_mem_bytes" => p.host_mem_bytes.is_some(),
        "gpu_sysmem_bytes" => p.gpu_sysmem_bytes.is_some(),
        "mem_bw_util_pct" => p.mem_bw_util_pct.is_some(),
        _ => false,
    }
}

/// Whether column `field` is one `backend` could ever fill (the video engines are
/// attributed per process by NVML on Linux only; system-RAM GPU memory by Intel
/// fdinfo only).
pub fn proc_applies(backend: &str, field: &str) -> bool {
    match field {
        "enc_pct" | "dec_pct" | "mem_bw_util_pct" => {
            matches!(backend, "nvidia" | "mock") && !cfg!(windows)
        }
        "gpu_sysmem_bytes" => matches!(backend, "intel" | "mock"),
        _ => backend != "apple",
    }
}

/// Why column `field` of process `p` is "—" on `backend`: the cause the backend observed
/// for this process when it recorded one, else the source's structural reason.
pub fn why_proc_absent(backend: &str, field: &str, p: &ProcessSample) -> &'static str {
    if let Some(t) = p
        .absence_cause(field)
        .and_then(|code| proc_cause_text(field, code))
    {
        return t;
    }
    if backend == "mock" {
        return "the simulation does not model it";
    }
    let host_meta = matches!(
        field,
        "cpu_pct" | "user" | "start_ms" | "cmdline" | "host_mem_bytes"
    );
    if host_meta {
        if cfg!(target_os = "linux") {
            return match field {
                "cpu_pct" => {
                    "CPU% is a rate between two readings (none yet), or /proc/<pid> is \
                     unreadable"
                }
                _ => {
                    "/proc/<pid> is unreadable (another user's process under hidepid, or it exited)"
                }
            };
        }
        return match field {
            "start_ms" => "the OS did not give this process's start time to this user",
            _ => "not read on this OS (no /proc)",
        };
    }
    match (backend, field) {
        ("nvidia", "mem_bytes") => {
            "NVML reports this process's memory as unavailable (normal under WDDM and WSL2, \
             and for MIG instances)"
        }
        ("nvidia", "util_pct" | "enc_pct" | "dec_pct" | "mem_bw_util_pct") if cfg!(windows) => {
            "no Windows GPU-engine (PDH) counter for this pid on this GPU"
        }
        ("nvidia", "util_pct" | "enc_pct" | "dec_pct" | "mem_bw_util_pct") => {
            "NVML gave no utilization sample for this process (it ran no GPU work since \
             the last tick, or the call is unsupported here)"
        }
        ("intel", "mem_bytes") => {
            "no device-local (VRAM) region in its fdinfo — on an integrated GPU its buffers \
             live in system RAM (see GPU mem (system RAM))"
        }
        ("intel", "gpu_sysmem_bytes") => {
            "no drm-resident-system0 key in its fdinfo (kernel 6.8+), or fdinfo unreadable"
        }
        ("intel" | "amd", "util_pct") => {
            "an interval reading from fdinfo engine counters — needs two samples, and the \
             counters (i915 5.19+ / xe 6.11+ / amdgpu 5.14+)"
        }
        ("amd", "mem_bytes") => "no drm-memory-vram key in its fdinfo on this kernel",
        ("wddm", "mem_bytes") => "no Windows GPU Process Memory (PDH) counter for this pid",
        ("wddm", "util_pct") => "no Windows GPU Engine (PDH) counter for this pid",
        ("mock", _) => "the simulation does not model it",
        _ => "not reported by this source",
    }
}

/// The text for a per-process observed cause `code` on column `field`.
fn proc_cause_text(field: &str, code: &str) -> Option<&'static str> {
    use cause::*;
    Some(match code {
        NO_UTIL_SAMPLE => {
            "no NVML utilization sample for this process since the last tick — it ran no \
             GPU work in that window"
        }
        FIRST_SAMPLE if field == "cpu_pct" => {
            "CPU% is a rate — the first reading has nothing to difference against"
        }
        FIRST_SAMPLE => "an interval reading — the first sample has no interval yet",
        PROC_UNREADABLE | NEEDS_PRIVILEGE => {
            "this process's /proc entry is unreadable here (another user's process under \
             hidepid, or it just exited)"
        }
        INTEGRATED => {
            "integrated GPU: no VRAM — its GPU buffers live in system RAM (see GPU mem \
             (system RAM))"
        }
        NOT_SUPPORTED => "the driver reports per-process utilization as not supported here",
        QUERY_FAILED => "the driver's per-process query failed this tick",
        _ => return None,
    })
}

/// One process's "—" columns that apply to `backend` (the mock scoped to the `vendor`
/// it plays), each with its reason — the process popups' "why —" lines.
pub fn proc_absent_reasons(
    backend: &str,
    vendor: crate::model::Vendor,
    p: &ProcessSample,
) -> Vec<(&'static str, &'static str)> {
    let scope = crate::readings::scope_backend(backend, vendor);
    PROC_COLUMNS
        .iter()
        .filter(|(_, f)| proc_applies(scope, f) && !proc_present(p, f))
        .map(|(name, f)| (*name, why_proc_absent(backend, f, p)))
        .collect()
}

/// Per-column absence over a process list: `(column, missing, total, [distinct reasons])`
/// for every applicable column with at least one "—" — `doctor`'s and `--once`'s "why"
/// lines.
pub fn proc_absences(
    backend: &str,
    vendor: crate::model::Vendor,
    procs: &[ProcessSample],
) -> Vec<(&'static str, usize, usize, Vec<&'static str>)> {
    let scope = crate::readings::scope_backend(backend, vendor);
    let mut out = Vec::new();
    for (name, field) in PROC_COLUMNS {
        if !proc_applies(scope, field) {
            continue;
        }
        let mut missing = 0;
        let mut why: Vec<&'static str> = Vec::new();
        for p in procs.iter().filter(|p| !proc_present(p, field)) {
            missing += 1;
            let w = why_proc_absent(backend, field, p);
            if !why.contains(&w) {
                why.push(w);
            }
        }
        if missing > 0 {
            out.push((name, missing, procs.len(), why));
        }
    }
    out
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
}
