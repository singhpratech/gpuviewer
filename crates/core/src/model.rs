//! Core data model. Every metric is `Option<T>`: absence (`NOT_SUPPORTED`, missing sysfs
//! file, privilege wall) is a normal per-metric outcome, never an error.

use serde::{Deserialize, Serialize};

/// Stable device identity. For PCI devices this is the PCI address (`0000:01:00.0`) so the
/// same physical GPU dedupes across backends; platform devices (Apple) use a platform key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Apple,
    Unknown,
}

impl Vendor {
    pub fn label(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
            Vendor::Apple => "Apple",
            Vendor::Unknown => "GPU",
        }
    }
}

/// Queried once per device at startup (nvtop's `populate_static_info` split).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StaticInfo {
    pub id: DeviceId,
    pub vendor: Vendor,
    pub name: String,
    pub backend: String,
    pub mem_total_bytes: Option<u64>,
    pub power_limit_mw: Option<u32>,
    pub max_sm_clock_mhz: Option<u32>,
    /// Temperature at which the driver starts thermal slowdown, if exposed.
    pub temp_slowdown_c: Option<f32>,
    pub driver_version: Option<String>,
    /// One-line explanation of why the process list may be incomplete or absent (WSL2
    /// driver limitation, privilege wall); `None` when there is nothing to explain.
    pub process_hint: Option<String>,
    /// Mandatory honesty label for sources whose numbers need qualification to be read
    /// correctly (design cross-platform.md §5.4): macOS's `mem_total_bytes` is a
    /// unified-memory working-set budget, not VRAM; WDDM's `util_pct` is the busiest
    /// engine's scheduler duty-cycle, not whole-device capacity. Surfaced by the TUI and
    /// report, and on the NDJSON stream inside the additive per-device `info` object (the
    /// GUI's only source for it). `None` when the source needs no caveat. `serde(default)`
    /// so older serialized infos still decode.
    #[serde(default)]
    pub source_caveat: Option<String>,
    /// Highest PCIe link generation this device AND its slot support together (NVML
    /// `nvmlDeviceGetMaxPcieLinkGeneration` — a Gen4 card in a Gen3 slot reports 3). The
    /// baseline the link-degraded inference compares against; `None` where unexposed.
    /// Only NVML fills it: AMD/Intel sysfs link files describe the card's internal switch
    /// port on most dGPUs, not the slot link, and would make the comparison a lie.
    #[serde(default)]
    pub pcie_max_gen: Option<u32>,
    /// Widest PCIe link (lanes) NVML reports for the device and slot. Shown, never
    /// judged: on a laptop RTX 4090 it read x16 while the board runs x8 under load by
    /// design, so it is not a trustworthy baseline (see `events.rs` pcie_link_events).
    #[serde(default)]
    pub pcie_max_width: Option<u32>,
    /// The device's configured limits and thresholds beyond the headline ones above —
    /// power-limit range, the temperature thresholds the driver acts on, the top memory/
    /// video clocks, persistence and compute mode. Read once at startup (like the rest of
    /// `StaticInfo`); every field `None` where the source does not expose it, with an
    /// observed cause in [`DeviceLimits::absence`] when the query failed for a reason the
    /// structural text would not name. `serde(default)` for older streams.
    #[serde(default)]
    pub limits: DeviceLimits,
}

/// See [`StaticInfo::limits`]. Each threshold names the sensor it applies to, in the
/// source's own terms: NVIDIA's are the GPU core sensor's; amdgpu's are per hwmon channel
/// (edge / junction / mem). A threshold is what the DRIVER reports — never a datasheet
/// figure filled in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceLimits {
    /// The board's default power limit, milliwatts (NVML; amdgpu `power1_cap_default`).
    #[serde(default)]
    pub power_limit_default_mw: Option<u32>,
    /// The lowest power limit the driver accepts, milliwatts.
    #[serde(default)]
    pub power_limit_min_mw: Option<u32>,
    /// The highest power limit the driver accepts, milliwatts.
    #[serde(default)]
    pub power_limit_max_mw: Option<u32>,
    /// NVIDIA's GPU target temperature — the one `nvidia-smi -q` prints as "GPU Target
    /// Temperature" (`GPS_CURR`; the acoustic target `ACOUSTIC_CURR` where a board sets
    /// that instead), °C.
    #[serde(default)]
    pub temp_target_c: Option<f32>,
    /// NVIDIA's max operating temperature (`GPU_MAX`): above it the GPU may be held
    /// below base clocks, °C.
    #[serde(default)]
    pub temp_max_op_c: Option<f32>,
    /// NVIDIA's memory max operating temperature (`MEM_MAX`), °C.
    #[serde(default)]
    pub temp_mem_max_op_c: Option<f32>,
    /// The temperature at which the hardware shuts down: NVIDIA's `SHUTDOWN` threshold;
    /// amdgpu's edge `temp1_emergency` ("ASIC shutdown" in the amdgpu hwmon docs), °C.
    #[serde(default)]
    pub temp_shutdown_c: Option<f32>,
    /// amdgpu's edge critical limit (`temp1_crit`), °C — the driver's "critical max",
    /// not a slowdown point and not the shutdown point (that is `temp1_emergency`).
    #[serde(default)]
    pub temp_crit_c: Option<f32>,
    /// amdgpu junction (hotspot) critical / shutdown (`temp2_crit` / `temp2_emergency`).
    #[serde(default)]
    pub temp_junction_crit_c: Option<f32>,
    #[serde(default)]
    pub temp_junction_shutdown_c: Option<f32>,
    /// amdgpu memory critical / shutdown (`temp3_crit` / `temp3_emergency`).
    #[serde(default)]
    pub temp_mem_crit_c: Option<f32>,
    #[serde(default)]
    pub temp_mem_shutdown_c: Option<f32>,
    /// Highest memory clock the device reports, MHz (NVML max clock; amdgpu's top
    /// `pp_dpm_mclk` level).
    #[serde(default)]
    pub max_mem_clock_mhz: Option<u32>,
    /// Highest video-engine clock, MHz (NVML).
    #[serde(default)]
    pub max_video_clock_mhz: Option<u32>,
    /// NVIDIA persistence mode (the driver stays loaded with no client). Linux only;
    /// Windows has no such mode (NOT_SUPPORTED → `None`).
    #[serde(default)]
    pub persistence_mode: Option<bool>,
    /// NVIDIA compute mode: "default", "exclusive process", "exclusive thread" or
    /// "prohibited" (who may create a compute context).
    #[serde(default)]
    pub compute_mode: Option<String>,
    /// Intel: the GT's hardware floor, RPn (i915 `gt_RPn_freq_mhz`, xe `rpn_freq`), MHz.
    /// (RP0, the hardware ceiling, is [`StaticInfo::max_sm_clock_mhz`].) (0.3.2, additive.)
    #[serde(default)]
    pub clock_floor_mhz: Option<u32>,
    /// Intel: the efficient frequency — i915 `gt_RP1_freq_mhz`, xe `rpe_freq` (RPe), MHz.
    #[serde(default)]
    pub clock_efficient_mhz: Option<u32>,
    /// Intel: the user-settable minimum cap the driver holds the GT above (i915
    /// `gt_min_freq_mhz`, xe `min_freq`), MHz — a setting, not a hardware limit.
    #[serde(default)]
    pub clock_min_cap_mhz: Option<u32>,
    /// Intel: the user-settable maximum cap (i915 `gt_max_freq_mhz`, xe `max_freq`), MHz.
    /// Below RP0 it is a quiet cause of a slower GPU.
    #[serde(default)]
    pub clock_max_cap_mhz: Option<u32>,
    /// Intel i915: the boost frequency the driver requests when a client waits on the GPU
    /// (`gt_boost_freq_mhz`), MHz. xe has no such file.
    #[serde(default)]
    pub clock_boost_mhz: Option<u32>,
    /// Observed causes for absent limits: field name → [`crate::absence::cause`] code,
    /// like [`DynamicSample::absence`]. `None` when nothing was observed.
    #[serde(default)]
    pub absence: Option<std::collections::BTreeMap<String, String>>,
}

impl DeviceLimits {
    /// Record that `field` is absent for the observed cause `code`.
    pub fn note_absent(&mut self, field: &str, code: &str) {
        self.absence
            .get_or_insert_with(Default::default)
            .insert(field.to_string(), code.to_string());
    }

    /// The observed cause recorded for `field`, if any.
    pub fn absence_cause(&self, field: &str) -> Option<&str> {
        self.absence.as_ref()?.get(field).map(String::as_str)
    }
}

/// Share of the last interval the clocks were held down by each clocks-event reason, %
/// — from NVML's cumulative per-reason counters (nvidia-smi's "Clocks Event Reasons
/// Counters"), differenced between two ticks. The bitmask in [`DynamicSample::throttle`]
/// says WHETHER a reason is active at the instant of the read; this says HOW MUCH of the
/// interval it held the clocks. Each `None` where the counter is unreadable, on the first
/// sample (needs two), or after a counter reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClocksEventTime {
    #[serde(default)]
    pub sw_power_cap_pct: Option<f32>,
    #[serde(default)]
    pub sync_boost_pct: Option<f32>,
    #[serde(default)]
    pub sw_thermal_pct: Option<f32>,
    #[serde(default)]
    pub hw_thermal_pct: Option<f32>,
    #[serde(default)]
    pub hw_power_brake_pct: Option<f32>,
}

impl ClocksEventTime {
    /// True when no counter produced a reading.
    pub fn is_empty(&self) -> bool {
        self.sw_power_cap_pct.is_none()
            && self.sync_boost_pct.is_none()
            && self.sw_thermal_pct.is_none()
            && self.hw_thermal_pct.is_none()
            && self.hw_power_brake_pct.is_none()
    }
}

/// Decoded throttle/clocks-event reasons. Decoding is tolerant: unknown future bits land in
/// `other` instead of failing (NVML renamed/extended these bits across versions).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleReasons {
    pub thermal: bool,
    pub power_cap: bool,
    pub hw_slowdown: bool,
    pub sync_boost: bool,
    pub other: bool,
}

impl ThrottleReasons {
    /// True if any *performance-limiting* reason is active (idle is not throttling).
    pub fn any(&self) -> bool {
        self.thermal || self.power_cap || self.hw_slowdown || self.sync_boost || self.other
    }

    pub fn labels(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.thermal {
            v.push("thermal");
        }
        if self.power_cap {
            v.push("power cap");
        }
        if self.hw_slowdown {
            v.push("hw slowdown");
        }
        if self.sync_boost {
            v.push("sync boost");
        }
        if self.other {
            v.push("other");
        }
        v
    }
}

/// One engine's busy share, for sources that expose per-engine utilization: Intel
/// (render/video/video-enhance/compute/copy, both the i915 and xe dialects — a complete
/// split), Apple Tier B, and NVIDIA's JPEG and OFA (optical-flow) engines, which NVML
/// reports per engine beside the separate encoder/decoder figures (graphics/compute is
/// one device duty-cycle there, `util_pct`, so the NVIDIA list is never a complete
/// split). AMD and WDDM emit `None`. Like the headline `util_pct`, `pct` is a duty-cycle
/// (time the engine had work), not capacity.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EngineUtil {
    /// The engine's name as the source reports it ("render", "video", "3D", "Copy"…) —
    /// never normalized across vendors: different engines are different things.
    pub name: String,
    /// Busy percentage of this one engine, 0..100.
    pub pct: f32,
}

/// One per-tick sample of a device (nvtop's `refresh_dynamic_info` split).
///
/// `Default` is all-`None` (and `ts_ms` 0) — "observed nothing", never "observed zero";
/// it exists so construction sites can spell only what they actually read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DynamicSample {
    /// Unix millis; one timestamp per collection frame (charts jitter otherwise).
    pub ts_ms: u64,
    pub util_pct: Option<f32>,
    /// Name of the engine whose busy% `util_pct` reports, when utilization is an
    /// engine-headline rather than a whole-device number (Windows WDDM: the busiest
    /// single engine, Task-Manager-comparable — the name makes the headline
    /// self-explaining: "Copy 97%" reads differently from "3D 97%"). `None` where
    /// utilization is device-wide. `serde(default)` for frames recorded before this
    /// field existed.
    #[serde(default)]
    pub util_engine: Option<String>,
    pub mem_used_bytes: Option<u64>,
    pub power_mw: Option<u32>,
    pub temp_c: Option<f32>,
    pub fan_pct: Option<f32>,
    pub sm_clock_mhz: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub encoder_pct: Option<f32>,
    pub decoder_pct: Option<f32>,
    /// `Some(reasons)` only when the source can actually observe throttling (NVML
    /// clocks-event bitmask, AMD `gpu_metrics`, Intel `throttle_reason_*` sysfs).
    /// **`None` means "unobservable", never "not throttling"** — sources with no
    /// throttle interface (Windows WDDM counters, macOS) must not assert the all-false
    /// negative as fact (design cross-platform.md §5.4). `serde(default)` so frames
    /// recorded before this change deserialize (missing field → `None`).
    #[serde(default)]
    pub throttle: Option<ThrottleReasons>,
    /// The power limit the driver is enforcing right now, milliwatts. Read per tick (not
    /// once at startup) because it changes under a running workload — `nvidia-smi -pl`,
    /// a vendor control panel, a datacenter power-capping policy — and a lowered cap is
    /// a quiet cause of a slower run. `None` where unexposed. `serde(default)` for older
    /// recordings.
    #[serde(default)]
    pub power_limit_mw: Option<u32>,
    /// Current PCIe link generation (1–6). NVIDIA drops the link speed at idle to save
    /// power, so a low value on an idle GPU is normal — only a low value under load is a
    /// story. `None` where unexposed (see [`StaticInfo::pcie_max_gen`] for why only NVML
    /// fills it).
    #[serde(default)]
    pub pcie_gen: Option<u32>,
    /// Current PCIe link width, lanes.
    #[serde(default)]
    pub pcie_width: Option<u32>,
    /// Uncorrectable ECC memory errors since the driver loaded (NVML volatile counter).
    /// `None` on parts without ECC or with ECC disabled — most consumer GeForce boards —
    /// never `0`: "no ECC to count" is not "zero errors".
    #[serde(default)]
    pub ecc_uncorrected: Option<u64>,
    /// Memory-controller busy %, 0..100 (NVML `utilization.memory`): the fraction of the
    /// sample period device memory was being read or written. A duty-cycle like
    /// `util_pct`, not bandwidth saturation. `None` where unexposed. `serde(default)` for
    /// older recordings and streams.
    #[serde(default)]
    pub mem_bw_util_pct: Option<f32>,
    /// Cumulative device energy counter, millijoules since the driver loaded (NVML
    /// `nvmlDeviceGetTotalEnergyConsumption`). Only deltas between two samples of the SAME
    /// session mean anything — the counter resets with the driver. This is DEVICE energy:
    /// per-process energy is not measurable, and any per-process figure built from it
    /// must be labeled "device energy while it ran". `None` where unexposed.
    #[serde(default)]
    pub energy_mj: Option<u64>,
    /// Performance state, 0..=15 (P0 = maximum performance, P15 = minimum), as the
    /// driver reports it. `None` where the source has no P-state notion.
    #[serde(default)]
    pub pstate: Option<u8>,
    /// Fan speed in RPM, where a tachometer reading is exposed (AMD/Intel hwmon
    /// `fan1_input`). Distinct from `fan_pct`, which is the commanded duty — a source may
    /// report either, both, or neither. `None` where unexposed (and on fanless parts).
    #[serde(default)]
    pub fan_rpm: Option<u32>,
    /// Junction (hotspot) temperature, °C — the hottest on-die sensor (AMD
    /// `temp2_input` "junction"). `temp_c` stays the edge/core reading. `None` where
    /// unexposed.
    #[serde(default)]
    pub temp_junction_c: Option<f32>,
    /// Memory (VRAM/HBM) temperature, °C. `None` where unexposed — on most consumer
    /// NVIDIA boards NVML does not report it.
    #[serde(default)]
    pub temp_mem_c: Option<f32>,
    /// Core voltage, millivolts (AMD hwmon `in0_input`). `None` where unexposed.
    #[serde(default)]
    pub voltage_mv: Option<u32>,
    /// Per-engine busy %, for sources that expose engines separately (see
    /// [`EngineUtil`] — today the Intel backend only). `None` means "this source offers
    /// no per-engine split here" — never an empty list standing in for "unknown", and
    /// never a claim the device has a single engine. `serde(default)` for older
    /// recordings and streams.
    #[serde(default)]
    pub engines: Option<Vec<EngineUtil>>,
    /// Correctable (single-bit) ECC memory errors since the driver loaded: NVML's volatile
    /// counter, or the `ce:` count of amdgpu's `ras/umc_err_count`. `None` on parts
    /// without ECC/RAS or with it disabled — never `0` for "no ECC". (0.3.0, additive.)
    #[serde(default)]
    pub ecc_corrected: Option<u64>,
    /// Memory pages the NVIDIA driver has retired (both causes summed: multiple
    /// single-bit errors, and double-bit errors). Pre-Ampere datacenter parts; Ampere and
    /// newer remap rows instead (see `remapped_rows`). `None` where unsupported.
    #[serde(default)]
    pub retired_pages: Option<u64>,
    /// Whether a page retirement is waiting for the next driver reload to take effect.
    #[serde(default)]
    pub retired_pages_pending: Option<bool>,
    /// NVIDIA row remapping (Ampere+ datacenter parts): rows remapped for correctable
    /// and uncorrectable errors, a remap pending a GPU reset, and a remap that failed.
    /// `None` where unsupported (every GeForce board).
    #[serde(default)]
    pub remapped_rows: Option<RemappedRows>,
    /// BAR1 aperture in use, bytes (NVML) — the CPU-visible window into device memory.
    /// NOT VRAM: a full BAR1 blocks mappings while VRAM still has room.
    #[serde(default)]
    pub bar1_used_bytes: Option<u64>,
    /// BAR1 aperture size, bytes.
    #[serde(default)]
    pub bar1_total_bytes: Option<u64>,
    /// GTT (system memory mapped for the GPU) in use, bytes — amdgpu
    /// `mem_info_gtt_used`. NOT VRAM, never summed into `mem_used_bytes`.
    #[serde(default)]
    pub gtt_used_bytes: Option<u64>,
    /// GTT size, bytes (`mem_info_gtt_total`).
    #[serde(default)]
    pub gtt_total_bytes: Option<u64>,
    /// Graphics clock, MHz (NVML `NVML_CLOCK_GRAPHICS`; usually equal to the SM clock).
    #[serde(default)]
    pub graphics_clock_mhz: Option<u32>,
    /// Video (encode/decode engine) clock, MHz (NVML `NVML_CLOCK_VIDEO`).
    #[serde(default)]
    pub video_clock_mhz: Option<u32>,
    /// PCIe transmit throughput, KB/s exactly as NVML reports it (a byte counter over a
    /// 20 ms window inside the call). OPT-IN: each read blocks ~20 ms per direction, so
    /// it is `None` unless enabled (`--pcie-throughput` / `pcie_throughput = true`).
    #[serde(default)]
    pub pcie_tx_kb_s: Option<u32>,
    /// PCIe receive throughput, KB/s — same source, cost and opt-in as `pcie_tx_kb_s`.
    #[serde(default)]
    pub pcie_rx_kb_s: Option<u32>,
    /// Multimedia (video) engine busy %, encode AND decode combined — AMD `gpu_metrics`
    /// `average_mm_activity` (UVD/VCN). VCN does not split encode from decode, so this
    /// is deliberately NOT spread over `encoder_pct`/`decoder_pct`. `None` where unexposed.
    #[serde(default)]
    pub media_pct: Option<f32>,
    /// Share of the last interval the GT spent power-gated asleep, % — Intel RC6
    /// residency (i915 `gt/gt0/rc6_residency_ms`) or xe `gtidle/idle_residency_ms`. 100
    /// means the GPU slept the whole interval. `None` on the first sample (needs two
    /// readings) and where unexposed.
    #[serde(default)]
    pub rc6_pct: Option<f32>,
    /// MIG (Multi-Instance GPU) state — DEVICE-LEVEL only: the mode, plus each instance's
    /// memory. Per-instance utilization is not exposed by NVML (it needs DCGM), so none
    /// is claimed. `None` on GPUs without MIG support (every consumer board).
    #[serde(default)]
    pub mig: Option<MigState>,
    /// NVLink links this GPU has, with whether each is up. `None` on boards without
    /// NVLink (NVML NOT_SUPPORTED on link 0) — never an empty list for "no NVLink".
    #[serde(default)]
    pub nvlink: Option<Vec<NvLinkState>>,
    /// Active video-encoder sessions (NVML `nvmlDeviceGetEncoderStats`). `Some(0)` is an
    /// observed "no session". `None` where unexposed.
    #[serde(default)]
    pub encoder_sessions: Option<u32>,
    /// Average encode frame rate across the active sessions. `None` while no session
    /// runs (NVML reports 0, which is "nothing to average", not "0 fps").
    #[serde(default)]
    pub encoder_fps: Option<u32>,
    /// Average encode latency across the active sessions, µs; `None` like `encoder_fps`.
    #[serde(default)]
    pub encoder_latency_us: Option<u32>,
    /// Share of the last interval each clocks-event reason held the clocks (see
    /// [`ClocksEventTime`]). `None` where no counter is readable.
    #[serde(default)]
    pub clocks_event: Option<ClocksEventTime>,
    /// The source's OWN names for the limiters active right now, finer than the
    /// [`ThrottleReasons`] buckets: Intel's `PL1`/`PL2`/`PL4`/`RATL`/`VR TDC`/`VR thermal
    /// alert`/`PROCHOT`/`thermal`, NVIDIA's clocks-event bits (`SW power cap`,
    /// `applications clocks setting`, …). `Some([])` is an observed "none active";
    /// `None` where `throttle` is `None` or the source names no finer reason. (0.3.2.)
    #[serde(default)]
    pub throttle_detail: Option<Vec<String>>,
    /// NVIDIA: framebuffer memory the driver reserves for itself, bytes (NVML
    /// `nvmlMemory_v2_t::reserved`). Neither used by a process nor free: total minus used
    /// overstates free VRAM by this much. `None` where unexposed. (0.3.2, additive.)
    #[serde(default)]
    pub mem_reserved_bytes: Option<u64>,
    /// NVIDIA: NVML's thermal margin, °C (`nvmlDeviceGetMarginTemperature` — nvidia-smi's
    /// "GPU T.Limit Temp"): the distance to the driver's current thermal limit, which can
    /// sit BELOW the slowdown threshold (RTX 4090 Laptop: 87 °C target vs 97 °C slowdown).
    /// Negative past it. `None` where unexposed (older drivers lack the call).
    #[serde(default)]
    pub temp_margin_c: Option<f32>,
    /// NVIDIA: PCIe link-level replays (retransmissions) since the driver loaded
    /// (`nvmlDeviceGetPcieReplayCounter`). A count that keeps rising is a link-health
    /// problem (riser, slot, signal integrity). `None` where unexposed.
    #[serde(default)]
    pub pcie_replay_count: Option<u64>,
    /// NVIDIA: active frame-buffer-capture (NvFBC) sessions (`nvmlDeviceGetFBCStats`).
    /// `Some(0)` is an observed "none". `None` where unexposed.
    #[serde(default)]
    pub fbc_sessions: Option<u32>,
    /// Average capture rate across the active FBC sessions; `None` while none runs
    /// (nothing to average, never "0 fps").
    #[serde(default)]
    pub fbc_fps: Option<u32>,
    /// Average capture latency across the active FBC sessions, µs; `None` like `fbc_fps`.
    #[serde(default)]
    pub fbc_latency_us: Option<u32>,
    /// Intel: the frequency the driver is REQUESTING for the GT (i915 `gt_cur_freq_mhz`,
    /// xe `cur_freq`), MHz — beside the measured `sm_clock_mhz`. Only while the GT is
    /// awake: a request to a power-gated GT is not a clock. `None` otherwise. (0.3.2.)
    #[serde(default)]
    pub requested_clock_mhz: Option<u32>,
    /// Why some absent metrics of THIS sample are absent, as the backend observed it at
    /// runtime: sample field name (`"sm_clock_mhz"`) → cause code (`"gt_asleep"`). Only
    /// causes a backend actually observed are listed; a metric missing here falls back to
    /// its source's structural reason in [`crate::absence`]. Codes are an open set (a
    /// consumer must tolerate unknown ones). `None` when nothing was observed.
    #[serde(default)]
    pub absence: Option<std::collections::BTreeMap<String, String>>,
}

/// NVIDIA row-remapping counters (`nvmlDeviceGetRemappedRows`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemappedRows {
    /// Rows remapped because of correctable errors.
    pub correctable: u32,
    /// Rows remapped because of uncorrectable errors.
    pub uncorrectable: u32,
    /// A remap is pending: it takes effect at the next GPU reset.
    pub pending: bool,
    /// A remap failed — the board has run out of spare rows for some bank.
    pub failed: bool,
}

/// MIG mode and instances of one physical GPU (device-level only).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MigState {
    /// MIG mode is on now.
    pub enabled: bool,
    /// MIG mode after the next GPU reset, when it differs from now — `None` when the
    /// pending mode equals the current one or is unreadable.
    #[serde(default)]
    pub pending_enabled: Option<bool>,
    /// The MIG devices (GPU instance × compute instance) NVML lists, with memory only.
    /// `None` when MIG is off or the listing failed — never `[]` standing in for unknown.
    #[serde(default)]
    pub instances: Option<Vec<MigInstance>>,
}

/// One MIG device as NVML lists it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MigInstance {
    /// NVML's MIG device index on its parent GPU.
    pub index: u32,
    /// The profile name NVML reports ("NVIDIA A100 1g.5gb"), when readable.
    pub name: Option<String>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
}

/// One NVLink link's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvLinkState {
    /// Link index, 0-based.
    pub link: u32,
    /// The link is up.
    pub active: bool,
}

impl DynamicSample {
    /// Record that `field` (a sample field name, e.g. `"sm_clock_mhz"`) is absent for
    /// the runtime cause `code` (see [`crate::absence::cause`]). Overwrites an earlier
    /// cause for the same field: the last observation wins.
    pub fn note_absent(&mut self, field: &str, code: &str) {
        self.absence
            .get_or_insert_with(Default::default)
            .insert(field.to_string(), code.to_string());
    }

    /// The runtime cause code recorded for `field`, if any.
    pub fn absence_cause(&self, field: &str) -> Option<&str> {
        self.absence.as_ref()?.get(field).map(String::as_str)
    }
}

/// `Default` is `Unknown` — the only kind that asserts nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessKind {
    Compute,
    Graphics,
    Both,
    #[default]
    Unknown,
}

impl ProcessKind {
    /// nvidia-smi-style short code for the TUI process table.
    pub fn label(self) -> &'static str {
        match self {
            ProcessKind::Compute => "C",
            ProcessKind::Graphics => "G",
            ProcessKind::Both => "C+G",
            ProcessKind::Unknown => "?",
        }
    }

    /// Prose form for event evidence ("new compute client", not "new C client").
    pub fn prose(self) -> &'static str {
        match self {
            ProcessKind::Compute => "compute",
            ProcessKind::Graphics => "graphics",
            ProcessKind::Both => "compute+graphics",
            ProcessKind::Unknown => "unknown-type",
        }
    }
}

/// Per-process attribution (nvtop's `refresh_running_processes` split).
///
/// `Default` is pid 0 / empty name / `Unknown` kind / every metric `None`, for
/// construction sites (mostly tests) that spell only what they set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    pub pid: u32,
    pub name: String,
    pub kind: ProcessKind,
    pub mem_bytes: Option<u64>,
    pub util_pct: Option<f32>,
    /// Process CPU usage as % of one core (100.0 = one full core); `None` when unknown.
    /// `serde(default)` so frames recorded before this field existed still deserialize.
    #[serde(default)]
    pub cpu_pct: Option<f32>,
    /// Container identity if the process runs in one (e.g. `docker:1a2b3c4d5e6f`);
    /// `None` for host processes or when unknown. `serde(default)` for old recordings.
    #[serde(default)]
    pub container: Option<String>,
    /// The process's command line ("python train.py --cfg big"), argv0 reduced to its
    /// basename and secret-looking argument values redacted at capture
    /// ([`crate::proc_meta::parse_cmdline`]). `None` when unreadable (another user's
    /// process without privilege, a kernel thread, Windows/macOS today). `serde(default)`
    /// for older recordings.
    #[serde(default)]
    pub cmdline: Option<String>,
    /// Owning user's name (resolved from the process's uid). `None` when unreadable or
    /// unresolvable — never a guessed name. `serde(default)` for older recordings.
    #[serde(default)]
    pub user: Option<String>,
    /// Process start time, wall-clock unix ms (from the OS's own record of the process,
    /// e.g. `/proc/<pid>/stat` starttime + boot time) — NOT when gpuviewer first saw it,
    /// so a process older than the session is never implied to have started with it.
    /// `None` when unreadable. `serde(default)` for older recordings.
    #[serde(default)]
    pub start_ms: Option<u64>,
    /// Parent process id (`/proc/<pid>/stat` field 4) — the process-tree view's edge.
    /// `None` when unreadable (another user's process under `hidepid`, Windows/macOS
    /// today). `serde(default)` for older streams.
    #[serde(default)]
    pub ppid: Option<u32>,
    /// HOST (CPU-side) resident memory of the process, bytes (`/proc/<pid>/statm`
    /// resident pages × page size) — nvtop's HOST MEM. Never GPU memory, never summed
    /// into it. `None` when unreadable.
    #[serde(default)]
    pub host_mem_bytes: Option<u64>,
    /// This process's share of the video ENCODER, percent (NVML per-process utilization
    /// samples, Linux). Weak semantics under concurrency, like `util_pct`. `None` where no
    /// source attributes the encoder per process (every backend but NVIDIA on Linux).
    #[serde(default)]
    pub enc_pct: Option<f32>,
    /// Video DECODER share, percent — same source and caveats as `enc_pct`.
    #[serde(default)]
    pub dec_pct: Option<f32>,
    /// This process's share of the GPU's MEMORY BANDWIDTH (the memory controller's busy
    /// time), percent — NVML's per-process utilization samples' `memUtil` (Linux),
    /// nvitop's %GMBW: the per-process half of the device's `mem_bw_util_pct`. Same
    /// weak-under-concurrency caveats as `util_pct`; not memory USED (that is
    /// `mem_bytes`). `None` where no source attributes it (every backend but NVIDIA on
    /// Linux). `serde(default)` for older streams. (0.3.2.)
    #[serde(default)]
    pub mem_bw_util_pct: Option<f32>,
    /// GPU buffers this process has resident in SYSTEM RAM, bytes — Intel fdinfo
    /// `drm-resident-system0` (kernel 6.8+). On an integrated GPU that is where all of
    /// its GPU memory lives. NEVER VRAM and never summed into `mem_bytes`: it is shown
    /// as "GPU mem (system RAM)". `None` where the source has no such region.
    #[serde(default)]
    pub gpu_sysmem_bytes: Option<u64>,
    /// Why some of this process's columns are absent, as the backend observed it:
    /// column field name (`"util_pct"`) → [`crate::absence::cause`] code. A column
    /// missing here falls back to [`crate::absence::why_proc_absent`]. `None` when
    /// nothing was observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absence: Option<std::collections::BTreeMap<String, String>>,
}

impl ProcessSample {
    /// Record that column `field` is absent for the observed cause `code`.
    pub fn note_absent(&mut self, field: &str, code: &str) {
        self.absence
            .get_or_insert_with(Default::default)
            .insert(field.to_string(), code.to_string());
    }

    /// The observed cause recorded for `field`, if any.
    pub fn absence_cause(&self, field: &str) -> Option<&str> {
        self.absence.as_ref()?.get(field).map(String::as_str)
    }
}

/// One per-tick sample of the HOST (not a GPU): whole-machine CPU and RAM, so a GPU
/// stall can be read against what the CPU side was doing. Every metric `Option`, like the
/// device samples: `None` means "could not read it here", never zero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostSample {
    /// Unix millis — the collection frame's timestamp.
    pub ts_ms: u64,
    /// Whole-host CPU busy %, 0..100 across ALL cores (100 = every core busy) — unlike
    /// [`ProcessSample::cpu_pct`], which is % of ONE core. `None` until two readings
    /// exist to difference, and where unreadable.
    #[serde(default)]
    pub cpu_pct: Option<f32>,
    /// Host RAM in use, bytes (total minus available). `None` where unreadable.
    #[serde(default)]
    pub mem_used_bytes: Option<u64>,
    /// Host RAM total, bytes. `None` where unreadable.
    #[serde(default)]
    pub mem_total_bytes: Option<u64>,
}

/// Normalize a PCI address (`domain:bus:dev.func`) for cross-backend dedupe: NVML reports
/// `00000000:01:00.0` while sysfs and D3DKMT-derived ids report `0000:01:00.0` — the same
/// physical GPU. Lowercase everything; trim/zero-pad the domain to 4 hex digits (a
/// genuinely >16-bit domain keeps its extra digits — all sources print those the same
/// way). Returns `None` for anything that isn't a PCI address (`mock:…`, `wddm:…`,
/// `apple:…`, `nvml:0` fallback ids) — those are never deduped: wrongly merging two
/// distinct devices is worse than listing one twice.
///
/// Lives in core (moved from the tui collector per design cross-platform.md §5.4) so the
/// collector's dedupe and the Windows backends' LUID↔PCI matching share one rule.
pub fn normalize_pci_id(id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    let (domain, rest) = id.split_once(':')?;
    let (bus, devfn) = rest.split_once(':')?;
    let (dev, func) = devfn.split_once('.')?;
    // Each segment must be pure hex of plausible width (catches embedded extra `:`/`.`
    // too, since those aren't hex digits).
    let hex = |s: &str, max: usize| {
        !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if !hex(domain, 8) || !hex(bus, 2) || !hex(dev, 2) || !hex(func, 1) {
        return None;
    }
    let domain = format!("{:0>4}", domain.trim_start_matches('0'));
    Some(format!("{domain}:{bus:0>2}:{dev:0>2}.{func}"))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Human formatting helpers shared by frontends.
pub fn fmt_bytes(b: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = b as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

impl ProcessSample {
    /// Every display string made [`crate::printable`] in place — for a frontend that
    /// loads processes from an untrusted source (the stream, a `.gpvr`). The pid and
    /// numbers are untouched.
    pub fn make_printable(&mut self) {
        crate::text::make_printable(&mut self.name);
        crate::text::make_printable_opt(&mut self.container);
        crate::text::make_printable_opt(&mut self.cmdline);
        crate::text::make_printable_opt(&mut self.user);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_pci_id_unifies_nvml_and_sysfs_forms() {
        // NVML's 8-hex-digit-domain form, sysfs/D3DKMT's 4-digit form, and case all fold
        // to one key — that equality IS the cross-backend dedupe and the Windows
        // LUID↔PCI match (design §2.5).
        assert_eq!(
            normalize_pci_id("00000000:01:00.0").as_deref(),
            Some("0000:01:00.0")
        );
        assert_eq!(
            normalize_pci_id("0000:01:00.0").as_deref(),
            Some("0000:01:00.0")
        );
        assert_eq!(
            normalize_pci_id("00000000:0A:00.0").as_deref(),
            Some("0000:0a:00.0")
        );
        // Non-zero domains survive normalization in both widths.
        assert_eq!(
            normalize_pci_id("00000001:03:00.0").as_deref(),
            Some("0001:03:00.0")
        );
        assert_eq!(
            normalize_pci_id("0001:03:00.0").as_deref(),
            Some("0001:03:00.0")
        );
    }

    #[test]
    fn normalize_pci_id_rejects_non_pci_ids() {
        // Refuse-to-dedupe cases: synthetic ids must never merge with a real device.
        assert_eq!(normalize_pci_id("mock:0000:01:00.0"), None);
        assert_eq!(normalize_pci_id("nvml:0"), None);
        assert_eq!(normalize_pci_id("wddm:10de:2684:0"), None);
        assert_eq!(normalize_pci_id("apple:m2-max"), None);
        assert_eq!(normalize_pci_id(""), None);
        assert_eq!(normalize_pci_id("0000:01:00"), None); // no function part
        assert_eq!(normalize_pci_id("0000:01:00.0.1"), None); // trailing junk
        assert_eq!(normalize_pci_id("0000:01:02:00.0"), None); // extra segment
    }

    #[test]
    fn throttle_none_is_a_distinct_state_from_observed_all_false() {
        // The honesty pivot of the §5.4 model change: `None` (source cannot observe
        // throttling) and `Some(all-false)` (observed: not throttling) are different
        // claims and must never compare equal. Wire-level assertions (None → JSON null,
        // missing field → None) live in the NDJSON conformance suite
        // (crates/tui/tests/ndjson_contract.rs) — core stays serde_json-free.
        let unobservable: Option<ThrottleReasons> = None;
        let observed_quiet = Some(ThrottleReasons::default());
        assert_ne!(unobservable, observed_quiet);
        // And neither state reads as "throttling".
        assert!(!unobservable.is_some_and(|t| t.any()));
        assert!(!observed_quiet.is_some_and(|t| t.any()));
    }

    #[test]
    fn defaults_assert_nothing() {
        // The derived defaults exist so later code can write `..Default::default()`; they
        // must claim nothing: every metric absent, the process kind unknown.
        let s = DynamicSample::default();
        assert_eq!(s.util_pct, None);
        assert_eq!(
            s.throttle, None,
            "default must be unobservable, not 'quiet'"
        );
        assert_eq!(s.mem_bw_util_pct, None);
        assert_eq!(s.energy_mj, None);
        assert_eq!(s.pstate, None);
        assert_eq!(s.fan_rpm, None);
        assert_eq!(s.temp_junction_c, None);
        assert_eq!(s.temp_mem_c, None);
        assert_eq!(s.voltage_mv, None);
        assert_eq!(
            s.engines, None,
            "unknown engines are None, not an empty list"
        );
        let p = ProcessSample::default();
        assert_eq!(p.kind, ProcessKind::Unknown);
        assert_eq!(
            (p.mem_bytes, p.user.as_deref(), p.start_ms),
            (None, None, None)
        );
        let h = HostSample::default();
        assert_eq!(
            (h.cpu_pct, h.mem_used_bytes, h.mem_total_bytes),
            (None, None, None)
        );
    }
}
