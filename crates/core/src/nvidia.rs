//! NVIDIA backend — direct NVML calls via `nvml-wrapper` (runtime-loads the driver's own
//! `libnvidia-ml.so.1` / `nvml.dll`). No nvidia-smi anywhere: nvidia-smi is itself just a
//! CLI wrapper over this same library.
//!
//! Per the domain rules in CLAUDE.md:
//! - `NOT_SUPPORTED` (and any other per-metric error) maps to `None`, never a failure.
//! - The `.so.1` path is tried first on Linux: driver-only installs don't ship the
//!   unversioned `.so` symlink (that comes with the CUDA toolkit) — the exact pitfall
//!   bottom hit.
//! - Throttle mapping is edge-honest: GPU idle is deliberately NOT narrated as throttling
//!   (an idle GPU is not slow). Configuration limiters (applications-clocks / display-clock
//!   settings) map to the catch-all `other` so they are surfaced without being mislabeled as
//!   a thermal or power slowdown. See `map_throttle`.
//! - WSL2 is detected once at init: per-process GPU info is N/A *at the driver level*
//!   there, so `StaticInfo::process_hint` explains the empty process table up front
//!   instead of crashing on it (nvtop #432 is the cautionary tale).
//!
//! Windows (v1.5, docs/design/cross-platform.md §2) — NVML is the device-truth half of the
//! dual-source split; the shared PDH snapshot (`wddm::pdh`, joined per device by the §2.5
//! LUID↔PCI match built at init) is the per-process half:
//! - `nvml.dll` loading: modern drivers (≥461.55, ~2020+) install it into
//!   `C:\Windows\System32`, which is on the default `LoadLibraryExW` search path — plain
//!   `Nvml::init()` is the whole story. We do NOT probe the legacy
//!   `C:\Program Files\NVIDIA Corporation\NVSMI\` directory; the documented driver floor
//!   is R510+ (early 2022). Load failures (no driver, pre-2020 NVSMI-only driver,
//!   `DRIVER_NOT_LOADED`) map to `BackendError::Unavailable` — normal, backend skipped.
//! - WDDM realities: per-metric `NOT_SUPPORTED` → `None` exactly as on Linux; per-process
//!   `usedGpuMemory` is *always* Unavailable under WDDM (the Windows kernel memory manager
//!   owns that accounting, NVML architecturally cannot see it) → `None`, never 0 — the
//!   per-pid `GPU Process Memory\Dedicated Usage` counters from the shared PDH snapshot
//!   fill that column (§2.4), and per-pid engine busy% fills `util_pct`;
//!   `process_utilization_stats` is deliberately not called on Windows (§2.4); throttle
//!   reasons ARE empirically readable under WDDM and keep the same mapping as Linux;
//!   device `mem_used_bytes` prefers PDH's adapter-level Dedicated Usage (VidMm truth)
//!   over NVML's virtualized driver view (§2.3).
//! - Driver model: WDDM is the GeForce default; TCC (WDM) is deprecated Quadro/Tesla-only
//!   non-display mode where NVML per-process accounting works — no special path beyond an
//!   accurate `process_hint`. A future model value (MCDM) surfaces as `UnexpectedVariant`
//!   and is handled, never a crash (§2.6).
//! - MIG never arises on Windows (NVIDIA ships MIG on Linux only) — the MIG
//!   NOT_SUPPORTED-on-device-utilization caveat is a Linux-only concern.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::ffi::OsStr;

use nvml_wrapper::bitmasks::device::ThrottleReasons as NvmlThrottle;
#[cfg(target_os = "windows")]
use nvml_wrapper::enum_wrappers::device::DriverModel;
use nvml_wrapper::enum_wrappers::device::{
    Clock, PerformanceState, TemperatureSensor, TemperatureThreshold,
};
use nvml_wrapper::enums::device::{SampleValue, UsedGpuMemory};
use nvml_wrapper::error::NvmlError;
use nvml_wrapper::Nvml;

use crate::absence::cause;
use crate::backend::{BackendError, GpuBackend};
use crate::model::{
    now_ms, ClocksEventTime, DeviceId, DeviceLimits, DynamicSample, EngineUtil, MigInstance,
    MigState, NvLinkState, ProcessKind, ProcessSample, RemappedRows, StaticInfo, ThrottleReasons,
    Vendor,
};

mod extras;

/// Map any per-metric NVML error to `None` — absence is a normal outcome.
fn opt<T, E>(r: Result<T, E>) -> Option<T> {
    r.ok()
}

/// The observed cause worth recording for a failed per-metric NVML call (absence.rs).
/// NOT_SUPPORTED records nothing: the structural reason already says it, worded per
/// metric ("NVML reports no fan on this board"). A missing entry point is an older
/// driver; anything else (GPU lost, unknown, no permission) is a failed query — said as
/// such, never dressed up as "not supported".
fn error_cause(e: &NvmlError) -> Option<&'static str> {
    match e {
        NvmlError::NotSupported => None,
        NvmlError::FailedToLoadSymbol(_) | NvmlError::FunctionNotFound => {
            Some(cause::DRIVER_TOO_OLD)
        }
        _ => Some(cause::QUERY_FAILED),
    }
}

/// Per-tick collector of observed absence causes: `got` is `opt` that also remembers
/// WHY a reading failed, applied to the sample once it is built.
#[derive(Default)]
struct Causes(Vec<(&'static str, &'static str)>);

impl Causes {
    fn got<T>(&mut self, field: &'static str, r: Result<T, NvmlError>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                if let Some(c) = error_cause(&e) {
                    self.0.push((field, c));
                }
                None
            }
        }
    }

    fn note(&mut self, field: &'static str, code: &'static str) {
        self.0.push((field, code));
    }

    fn apply(self, s: &mut DynamicSample) {
        for (f, c) in self.0 {
            s.note_absent(f, c);
        }
    }
}

/// NVML field ids of the cumulative clocks-event (throttle) duration counters, in ns —
/// nvidia-smi's "Clocks Event Reasons Counters". SW power cap and sync boost are aliases
/// of the perf-policy fields (`NVML_FI_DEV_PERF_POLICY_POWER` = 74, `_SYNC_BOOST` = 76;
/// on the dev RTX 4090 Laptop field 74 read 1139762560 while nvidia-smi printed
/// "SW Power Capping: 1139762 us" — ns confirmed); the thermal/brake ones are
/// `NVML_FI_DEV_CLOCKS_EVENT_REASON_*` 251–253. Order matches [`ClocksEventTime`].
const CLOCKS_EVENT_FIELDS: [u32; 5] = [74, 76, 251, 252, 253];

/// Turn two readings of the cumulative clocks-event counters (ns) `dt_ms` apart into
/// the share of the interval each held the clocks, %. A counter that went backwards
/// (driver reload) or is unread at either end is `None`; rounding past 100 clamps.
fn clocks_event_shares(
    prev: &[Option<u64>; 5],
    cur: &[Option<u64>; 5],
    dt_ms: u64,
) -> Option<ClocksEventTime> {
    if dt_ms == 0 {
        return None;
    }
    let share = |k: usize| -> Option<f32> {
        let d = cur[k]?.checked_sub(prev[k]?)?;
        Some(((d as f64 / (dt_ms as f64 * 1e6)) * 100.0).clamp(0.0, 100.0) as f32)
    };
    let t = ClocksEventTime {
        sw_power_cap_pct: share(0),
        sync_boost_pct: share(1),
        sw_thermal_pct: share(2),
        hw_thermal_pct: share(3),
        hw_power_brake_pct: share(4),
    };
    (!t.is_empty()).then_some(t)
}

/// A threshold as NVML reports it, °C — 0 (an unset slot on some boards) or anything
/// outside a physical range is no reading.
fn threshold_c(t: u32) -> Option<f32> {
    (t > 0 && t < 150).then_some(t as f32)
}

/// NVML's compute mode in words.
fn compute_mode_name(m: nvml_wrapper::enum_wrappers::device::ComputeMode) -> &'static str {
    use nvml_wrapper::enum_wrappers::device::ComputeMode::*;
    match m {
        Default => "default",
        ExclusiveThread => "exclusive thread",
        Prohibited => "prohibited",
        ExclusiveProcess => "exclusive process",
    }
}

/// The once-read limits and thresholds ([`DeviceLimits`]). NOT_SUPPORTED leaves a field
/// `None` for the structural reason; any other failure records its observed cause.
fn device_limits(d: &nvml_wrapper::Device) -> DeviceLimits {
    let mut l = DeviceLimits::default();
    let got = |l: &mut DeviceLimits, field: &str, r: Result<u32, NvmlError>| match r {
        Ok(v) => Some(v),
        Err(e) => {
            if let Some(c) = error_cause(&e) {
                l.note_absent(field, c);
            }
            None
        }
    };
    l.power_limit_default_mw = got(
        &mut l,
        "power_limit_default_mw",
        d.power_management_limit_default(),
    );
    match d.power_management_limit_constraints() {
        Ok(c) => {
            l.power_limit_min_mw = Some(c.min_limit);
            l.power_limit_max_mw = Some(c.max_limit);
        }
        Err(e) => {
            if let Some(c) = error_cause(&e) {
                l.note_absent("power_limit_min_mw", c);
            }
        }
    }
    // The "GPU Target Temperature" nvidia-smi prints is GPS_CURR (87 °C on the dev
    // RTX 4090 Laptop, where ACOUSTIC_CURR answers NOT_SUPPORTED); the acoustic target
    // is the fallback on boards that set one.
    l.temp_target_c = got(
        &mut l,
        "temp_target_c",
        d.temperature_threshold(TemperatureThreshold::GpsCurr)
            .or_else(|_| d.temperature_threshold(TemperatureThreshold::AcousticCurr)),
    )
    .and_then(threshold_c);
    l.temp_max_op_c = got(
        &mut l,
        "temp_max_op_c",
        d.temperature_threshold(TemperatureThreshold::GpuMax),
    )
    .and_then(threshold_c);
    l.temp_mem_max_op_c = got(
        &mut l,
        "temp_mem_max_op_c",
        d.temperature_threshold(TemperatureThreshold::MemoryMax),
    )
    .and_then(threshold_c);
    l.temp_shutdown_c = got(
        &mut l,
        "temp_shutdown_c",
        d.temperature_threshold(TemperatureThreshold::Shutdown),
    )
    .and_then(threshold_c);
    l.max_mem_clock_mhz = got(&mut l, "max_mem_clock_mhz", d.max_clock_info(Clock::Memory));
    l.max_video_clock_mhz = got(
        &mut l,
        "max_video_clock_mhz",
        d.max_clock_info(Clock::Video),
    );
    // Persistence mode is a Linux driver feature (nvml-wrapper exposes the query on
    // Linux only); elsewhere it stays `None` with the structural reason.
    #[cfg(target_os = "linux")]
    match d.is_in_persistent_mode() {
        Ok(v) => l.persistence_mode = Some(v),
        Err(e) => {
            if let Some(c) = error_cause(&e) {
                l.note_absent("persistence_mode", c);
            }
        }
    }
    match d.compute_mode() {
        Ok(m) => l.compute_mode = Some(compute_mode_name(m).to_string()),
        Err(e) => {
            if let Some(c) = error_cause(&e) {
                l.note_absent("compute_mode", c);
            }
        }
    }
    l
}

/// NVLink links NVML can describe (NVML_NVLINK_MAX_LINKS in nvml.h, 18 since Hopper).
const NVLINK_MAX_LINKS: u32 = 18;

/// MIG mode as NVML encodes it (`NVML_DEVICE_MIG_ENABLE`).
const MIG_ENABLE: u32 = 1;

/// Fold `nvmlDeviceGetMigMode`'s (current, pending) into the model: the pending mode is
/// only reported when it differs from the current one (a mode change waiting on a reset).
fn mig_state(current: u32, pending: u32, instances: Option<Vec<MigInstance>>) -> MigState {
    let enabled = current == MIG_ENABLE;
    let pending_enabled = pending == MIG_ENABLE;
    MigState {
        enabled,
        pending_enabled: (pending_enabled != enabled).then_some(pending_enabled),
        instances: if enabled { instances } else { None },
    }
}

/// The links of one GPU, probed in index order until the first link NVML refuses (a
/// board without NVLink refuses link 0 with NOT_SUPPORTED → `None`, one cheap call per
/// tick). `probe(link)` is `is_active` for that link.
fn nvlink_states(mut probe: impl FnMut(u32) -> Option<bool>) -> Option<Vec<NvLinkState>> {
    let mut out = Vec::new();
    for link in 0..NVLINK_MAX_LINKS {
        match probe(link) {
            Some(active) => out.push(NvLinkState { link, active }),
            None => break,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// `nvmlDeviceGetRemappedRows` (Ampere+ datacenter), which nvml-wrapper 0.12 does not
/// wrap: called through the wrapper's own loaded symbol table, so a driver without the
/// entry point is `FailedToLoadSymbol` (→ `None`), never a panic — the generated
/// `NvmlLib::nvmlDeviceGetRemappedRows` method `expect`s the symbol, so it is NOT used.
fn remapped_rows(nvml: &Nvml, d: &nvml_wrapper::Device) -> Result<RemappedRows, NvmlError> {
    let sym = nvml
        .lib()
        .nvmlDeviceGetRemappedRows
        .as_ref()
        .map_err(|e| NvmlError::FailedToLoadSymbol(e.to_string()))?;
    let (mut corr, mut unc, mut pending, mut failed) = (0, 0, 0, 0);
    // SAFETY: `d.handle()` is a live device handle owned by `nvml` (which outlives this
    // call); the four out-pointers are distinct, initialized locals the call writes once.
    let ret = unsafe { sym(d.handle(), &mut corr, &mut unc, &mut pending, &mut failed) };
    nvml_wrapper::error::nvml_try(ret)?;
    Ok(RemappedRows {
        correctable: corr,
        uncorrectable: unc,
        pending: pending != 0,
        failed: failed != 0,
    })
}

/// WSL kernels self-identify via the release string (e.g.
/// `5.15.167.4-microsoft-standard-WSL2`; WSL1-era kernels used capital-M `Microsoft`).
#[cfg(any(target_os = "linux", test))]
fn is_wsl(osrelease: &str) -> bool {
    osrelease.to_ascii_lowercase().contains("microsoft")
}

/// `StaticInfo::process_hint` for environments where the process list is known-absent.
/// WSL2 passes the GPU through but exposes no per-process info at the driver level —
/// say so up front instead of rendering a silently-empty table. A failed read just means
/// "nothing to explain"; this must never fail init.
#[cfg(target_os = "linux")]
fn wsl_process_hint() -> Option<String> {
    #[cfg(target_os = "linux")]
    if std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|rel| is_wsl(&rel)) {
        return Some(
            "per-process GPU info is unavailable under WSL2 (driver-level limitation) — \
             device metrics are unaffected"
                .into(),
        );
    }
    None
}

/// Pure mirror of the per-OS library-loading decision in [`NvidiaBackend::init`] (kept in
/// sync by the unit tests, which run on every OS):
/// - Linux: try the versioned soname first — driver-only installs ship only
///   `libnvidia-ml.so.1` (the unversioned `.so` symlink comes with the CUDA toolkit).
/// - Windows: no explicit path — modern drivers (≥461.55) put `nvml.dll` in System32,
///   already on the default loader search path; an explicit relative path would just be
///   one doomed `LoadLibrary` before the same default lookup. The legacy NVSMI directory
///   is deliberately not probed (the documented floor is R510+, §2.2).
#[cfg(test)]
fn explicit_lib_path_for(target_os: &str) -> Option<&'static str> {
    match target_os {
        "linux" => Some("libnvidia-ml.so.1"),
        _ => None,
    }
}

/// Windows driver model reduced to the cases that change our messaging. Mirrors NVML's
/// `nvmlDriverModel_t`: WDDM (display GPUs — the GeForce default), WDM a.k.a. TCC
/// (non-display compute; Quadro/Tesla-only and deprecated), plus a future-proofing bucket
/// for values nvml-wrapper 0.12 cannot decode (MCDM = 2, Microsoft's compute-only driver
/// model, is missing from its enum and surfaces as `NvmlError::UnexpectedVariant`).
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DriverModelClass {
    Wddm,
    Tcc,
    /// The driver reported a model this build does not recognize (e.g. future MCDM).
    /// Treated like TCC-class (non-display) for messaging, per §2.6 — never a crash.
    UnknownVariant,
}

/// Classify a *failed* `driver_model()` query. Pure so the policy unit-tests on any OS:
/// - `UnexpectedVariant` is NVML successfully reporting a driver model newer than this
///   build's enum (MCDM) — keep the device, flag the unknown model.
/// - Any other error → assume WDDM: it is the default for every display-attached GPU on
///   Windows, and the WDDM hint is the one that matters. Under a TCC board this default
///   is merely redundant next to a populated per-process column; a missing hint under
///   WDDM would leave an empty column unexplained — the worse honesty failure.
#[cfg(any(target_os = "windows", test))]
fn classify_driver_model_err(e: &NvmlError) -> DriverModelClass {
    match e {
        NvmlError::UnexpectedVariant(_) => DriverModelClass::UnknownVariant,
        _ => DriverModelClass::Wddm,
    }
}

/// Whether the §2.4 PDH fill of per-process columns is actually available for a device.
/// The hint and caveat builders take this so they only ever name a source that the code
/// in this build genuinely delivers — naming an undelivered source is a lie with a
/// citation attached.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// A Windows build WITHOUT the wddm feature only ever constructs NoPdh; the other
// variants still appear in the (exhaustive, honest) match arms — not dead design.
#[cfg_attr(all(target_os = "windows", not(feature = "wddm")), allow(dead_code))]
enum PdhAttribution {
    /// The shared PDH snapshot is live and this device's LUID↔PCI match (§2.5)
    /// succeeded: per-process VRAM/util rows are filled from Windows GPU performance
    /// counters every tick.
    Available,
    /// PDH has GPU counters but no enumerated adapter's PCI address matched this
    /// device — the honest terminal state of §2.5: device metrics keep flowing,
    /// per-process columns stay None, and the hint says exactly that.
    NoLuidMatch,
    /// No `GPU Engine` PDH object in this session (no WDDM 2.0 GPU/driver — GPU-less
    /// VMs, ancient drivers), or this build carries no PDH plumbing at all (built
    /// without the `wddm` feature): nothing exists to attribute from.
    NoPdh,
}

/// `StaticInfo::process_hint` for a Windows device, from its driver model (§2.7) and the
/// real availability of PDH attribution. Pure so it unit-tests on any OS.
#[cfg(any(target_os = "windows", test))]
fn windows_process_hint(model: DriverModelClass, pdh: PdhAttribution) -> Option<String> {
    match model {
        // Under WDDM the Windows kernel owns per-process VRAM accounting; NVML's
        // usedGpuMemory is architecturally always Unavailable. What we say depends on
        // whether the PDH fill is actually delivering those columns on this device.
        DriverModelClass::Wddm => Some(match pdh {
            PdhAttribution::Available => {
                "per-process VRAM/utilization come from Windows (WDDM) GPU performance \
                 counters, not the NVIDIA driver — NVML cannot see them under WDDM"
                    .into()
            }
            PdhAttribution::NoLuidMatch => {
                "could not attribute per-process GPU data (LUID\u{2194}PCI match failed) \
                 — per-process VRAM/utilization unavailable; device metrics unaffected"
                    .into()
            }
            PdhAttribution::NoPdh => "per-process GPU stats unavailable: no WDDM 2.0 GPU/driver \
                 (Windows exposes them via GPU performance counters)"
                .into(),
        }),
        // TCC (non-display): NVML's own per-process accounting works — nothing to explain.
        DriverModelClass::Tcc => None,
        DriverModelClass::UnknownVariant => Some(
            "driver reports an unknown compute driver model (newer than this build) — \
             per-process GPU data is shown as NVML reports it and may be incomplete"
                .into(),
        ),
    }
}

/// `StaticInfo::source_caveat` for a Windows device (§2.3/§5.4): names where the
/// memory-used number really comes from, per the device's actual PDH attribution state.
/// Pure so it unit-tests on any OS.
#[cfg(any(target_os = "windows", test))]
fn windows_source_caveat(pdh: PdhAttribution) -> Option<String> {
    Some(match pdh {
        PdhAttribution::Available => {
            "memory used is Windows' VidMm dedicated usage (PDH), falling back to the \
             NVIDIA driver's view of WDDM-virtualized memory when PDH has no sample"
                .into()
        }
        // No PDH source on this device: every used-memory number is the driver's view
        // of a virtualized space, which can diverge from the OS (VidMm) number.
        PdhAttribution::NoLuidMatch | PdhAttribution::NoPdh => {
            "memory used is the NVIDIA driver's view of WDDM-virtualized memory and can \
             diverge from the OS (VidMm) number"
                .into()
        }
    })
}

/// Reduce a `driver_model()` result to our class. `Ok` handles WDDM/TCC; decode failures
/// and query errors go through [`classify_driver_model_err`] (the pure, tested half).
#[cfg(target_os = "windows")]
fn device_driver_model(d: &nvml_wrapper::Device<'_>) -> DriverModelClass {
    match d.driver_model() {
        Ok(state) => match state.current {
            DriverModel::WDDM => DriverModelClass::Wddm,
            // NVML calls TCC "WDM" for historical reasons.
            DriverModel::WDM => DriverModelClass::Tcc,
        },
        Err(e) => classify_driver_model_err(&e),
    }
}

/// Pre-R510 drivers (before early 2022) lack the `_v3` process-list symbols nvml-wrapper
/// 0.12 binds; that surfaces as `FailedToLoadSymbol`, and ONLY that error warrants the
/// one-shot `_v2` retry (§2.2). Anything else (`NOT_SUPPORTED`, GPU lost, ...) already
/// means "no list this tick" and must not trigger a second call.
#[cfg(any(target_os = "windows", test))]
fn should_retry_v2(e: &NvmlError) -> bool {
    matches!(e, NvmlError::FailedToLoadSymbol(_))
}

/// Per-process VRAM honesty, shared by Linux and Windows and *load-bearing* on Windows:
/// under WDDM, NVML reports `Unavailable` for every process (the Windows kernel memory
/// manager owns that accounting — NVML architecturally cannot see it), and the only honest
/// mapping is `None` — never 0, which would render as "this process uses no VRAM". The
/// wddm backend's PDH `GPU Process Memory\Dedicated Usage` counters are the fallback
/// source for this field on Windows. `Unavailable` is also the legitimate WSL2 outcome.
/// (TCC-mode boards report real values through the same `Used` arm — no special path.)
fn used_gpu_memory_bytes(m: &UsedGpuMemory) -> Option<u64> {
    match m {
        UsedGpuMemory::Used(b) => Some(*b),
        UsedGpuMemory::Unavailable => None,
    }
}

pub struct NvidiaBackend {
    nvml: Nvml,
    /// (nvml index, stable id) established at init.
    devs: Vec<(u32, DeviceId)>,
    /// Per-device adapter LUID from the §2.5 LUID↔PCI match, parallel to `devs` —
    /// the key that filters the shared PDH snapshot for this device. `None` = the match
    /// failed: an **honest terminal state** (§2.5) — the device keeps its NVML metrics,
    /// per-process columns stay `None`, and `process_hint` says why. Never force a match.
    #[cfg(all(target_os = "windows", feature = "wddm"))]
    luids: Vec<Option<(i32, u32)>>,
    /// Per-device watermark for `process_utilization_stats` sampling. Linux-only: that
    /// API is deliberately not called on Windows (§2.4 — see `refresh_processes`).
    #[cfg(target_os = "linux")]
    last_util_ts: HashMap<u32, u64>,
    /// Set once at init: explanation for a known-incomplete process list (WSL2), if any.
    /// Linux-only: the Windows hint depends on the per-device driver model and is
    /// computed per device in `static_info` instead.
    #[cfg(target_os = "linux")]
    process_hint: Option<String>,
    /// Turns the kernel's cumulative per-PID CPU counter into a per-tick rate. Linux-only:
    /// the CPU%/container columns come from `/proc`, which Windows does not have — both stay
    /// `None` there. Shared with the other Linux backends via `crate::proc_meta`.
    /// Together with the owning user + OS-recorded start time per PID, these per-PID
    /// caches are pruned per refresh PASS across all devices
    /// ([`crate::proc_meta::PidCaches`]) — never per device, which wiped a multi-GPU
    /// host's other devices' pids every tick.
    #[cfg(target_os = "linux")]
    pids: crate::proc_meta::PidCaches,
    /// Per device (NVML index): the previous clocks-event counter reading (ts ms,
    /// counters ns), for the per-interval shares.
    clocks_prev: HashMap<u32, (u64, [Option<u64>; 5])>,
}

/// An NVML init failure, classified: a missing library (no NVIDIA driver installed — the
/// usual case on an AMD/Intel-only machine) means this machine has no NVIDIA device to
/// serve and is [`BackendError::NoDevices`]; anything else (a driver/library mismatch,
/// a driver that failed to load, no permission) is a real failure worth a warning.
pub(crate) fn nvml_init_error(e: NvmlError) -> BackendError {
    match e {
        NvmlError::LibloadingError(_) | NvmlError::LibraryNotFound => {
            BackendError::NoDevices(format!("no NVIDIA driver library (NVML): {e}"))
        }
        e => BackendError::Unavailable(format!("NVML unavailable: {e}")),
    }
}

impl NvidiaBackend {
    pub fn init() -> Result<Self, BackendError> {
        // Driver-only Linux installs ship only libnvidia-ml.so.1; fall back to the
        // default loader.
        #[cfg(target_os = "linux")]
        let nvml = Nvml::builder()
            .lib_path(OsStr::new("libnvidia-ml.so.1"))
            .init()
            .or_else(|_| Nvml::init())
            .map_err(nvml_init_error)?;

        // Windows: nvml.dll lives in System32 (drivers ≥461.55), on the default
        // LoadLibraryExW search path — the plain default load is the whole story (§2.1).
        // Failure (no NVIDIA driver, pre-2020 NVSMI-only layout, DRIVER_NOT_LOADED) is a
        // normal outcome: Unavailable, backend skipped, the wddm backend covers the GPU.
        #[cfg(target_os = "windows")]
        let nvml = Nvml::init().map_err(nvml_init_error)?;

        Self::from_nvml(nvml)
    }

    /// Load NVML from an explicit library path, with no default-loader fallback. For the
    /// stub-library tests (`tests/nvml_stub_loader.rs`), which drive the real
    /// `refresh_dynamic` against a partial NVML; production uses [`Self::init`].
    #[cfg(target_os = "linux")]
    pub fn init_from_lib_path(lib: &OsStr) -> Result<Self, BackendError> {
        let nvml = Nvml::builder()
            .lib_path(lib)
            .init()
            .map_err(nvml_init_error)?;
        Self::from_nvml(nvml)
    }

    fn from_nvml(nvml: Nvml) -> Result<Self, BackendError> {
        let count = nvml
            .device_count()
            .map_err(|e| BackendError::Unavailable(format!("NVML device count: {e}")))?;

        let mut devs = Vec::new();
        for i in 0..count {
            let Ok(dev) = nvml.device_by_index(i) else {
                continue;
            };
            // The PCI-address id is what cross-backend dedupe keys on; on Windows it is
            // also the value the wddm backend's LUID→BDF map joins against (§2.5).
            let id = match dev.pci_info() {
                Ok(pci) => DeviceId(pci.bus_id.to_lowercase()),
                Err(_) => DeviceId(format!("nvml:{i}")),
            };
            devs.push((i, id));
        }
        if devs.is_empty() {
            return Err(BackendError::NoDevices("NVML loaded but no devices".into()));
        }

        // §2.5: build the session's LUID↔PCI map once at init (LUIDs are session-scoped
        // but stable within one) by matching each NVML device's normalized PCI BDF
        // against the D3DKMT-derived BDF of every DXGI adapter. Both sides go through
        // the one shared `normalize_pci_id` rule — the same equality the collector's
        // first-wins dedupe uses. Also prime the shared PDH query so the first Engine
        // tick is the *second* collection and rate counters can already produce values.
        #[cfg(all(target_os = "windows", feature = "wddm"))]
        let luids: Vec<Option<(i32, u32)>> = {
            let _ = crate::wddm::pdh::shared().snapshot(now_ms());
            let adapters = crate::wddm::adapters::enumerate();
            devs.iter()
                .map(|(_, id)| {
                    let key = crate::model::normalize_pci_id(&id.0)?;
                    adapters
                        .iter()
                        .find(|a| {
                            a.pci_bdf
                                .as_deref()
                                .and_then(crate::model::normalize_pci_id)
                                .as_deref()
                                == Some(key.as_str())
                        })
                        .map(|a| (a.luid_high, a.luid_low))
                })
                .collect()
        };

        Ok(Self {
            nvml,
            devs,
            #[cfg(all(target_os = "windows", feature = "wddm"))]
            luids,
            #[cfg(target_os = "linux")]
            last_util_ts: HashMap::new(),
            #[cfg(target_os = "linux")]
            process_hint: wsl_process_hint(),
            #[cfg(target_os = "linux")]
            pids: crate::proc_meta::PidCaches::new(),
            clocks_prev: HashMap::new(),
        })
    }

    fn index_of(&self, dev: &DeviceId) -> Result<u32, BackendError> {
        self.devs
            .iter()
            .find(|(_, id)| id == dev)
            .map(|(i, _)| *i)
            .ok_or_else(|| BackendError::DeviceNotFound(dev.clone()))
    }

    /// This device's matched adapter LUID, if the §2.5 LUID↔PCI match succeeded.
    #[cfg(all(target_os = "windows", feature = "wddm"))]
    fn luid_of(&self, dev: &DeviceId) -> Option<(i32, u32)> {
        self.devs
            .iter()
            .position(|(_, id)| id == dev)
            .and_then(|p| self.luids.get(p).copied().flatten())
    }

    fn process_name(&self, pid: u32) -> String {
        if let Ok(name) = self.nvml.sys_process_name(pid, 128) {
            // On Linux NVML's name is argv[0], which a setproctitle/`exec -a` process can
            // make its WHOLE command line (`train --api-key=… hf_…`): redacted with the
            // command-line rules, then only its first word basenamed.
            #[cfg(target_os = "linux")]
            let name = crate::redact::argv0_process_name(&name);
            // Windows: an image path (spaces are legal in it) — keep the basename (both
            // separators: `/`, `\`).
            #[cfg(not(target_os = "linux"))]
            let name = match name.rsplit(['/', '\\']).next() {
                Some(base) if !base.is_empty() => base.to_string(),
                _ => name,
            };
            if !name.is_empty() {
                return name;
            }
        }
        // Fallback: /proc/<pid>/comm on Linux.
        #[cfg(target_os = "linux")]
        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            let comm = crate::proc_meta::redact_process_name(&comm);
            if !comm.is_empty() {
                return comm;
            }
        }
        format!("pid {pid}")
    }
}

/// P-state as its index (P0 = 0 … P15 = 15). NVML's `Unknown` is no reading → `None`,
/// never a guessed state.
fn pstate_index(p: PerformanceState) -> Option<u8> {
    use PerformanceState::*;
    Some(match p {
        Zero => 0,
        One => 1,
        Two => 2,
        Three => 3,
        Four => 4,
        Five => 5,
        Six => 6,
        Seven => 7,
        Eight => 8,
        Nine => 9,
        Ten => 10,
        Eleven => 11,
        Twelve => 12,
        Thirteen => 13,
        Fourteen => 14,
        Fifteen => 15,
        Unknown => return None,
    })
}

/// Memory (VRAM/HBM) temperature via the field-value API (`NVML_FI_DEV_MEMORY_TEMP`) —
/// the only route NVML 12.x offers; most GeForce boards answer NOT_SUPPORTED → `None`.
/// One non-blocking driver query, same cost class as the plain temperature read.
fn memory_temp_c(d: &nvml_wrapper::Device) -> Option<f32> {
    use nvml_wrapper::structs::device::FieldId;
    use nvml_wrapper::sys_exports::field_id::NVML_FI_DEV_MEMORY_TEMP;
    let samples = opt(d.field_values_for(&[FieldId(NVML_FI_DEV_MEMORY_TEMP)]))?;
    let first = samples.into_iter().next()?;
    field_temp_c(&opt(first)?.value.ok()?)
}

/// A field-value sample as °C. The value's C type varies by field and driver, so every
/// variant is accepted; a reading outside any physical GPU range (0 is NVML's "no
/// sensor" filler on some boards; a sign-flipped or garbage value) is no reading.
fn field_temp_c(v: &SampleValue) -> Option<f32> {
    let c = match *v {
        SampleValue::F64(x) => x,
        SampleValue::U32(x) => x as f64,
        SampleValue::U64(x) => x as f64,
        SampleValue::I64(x) => x as f64,
    };
    (c.is_finite() && c > 0.0 && c < 150.0).then_some(c as f32)
}

/// Map NVML's clocks-event/throttle reason bitmask to our category struct. Pure (takes the
/// raw bitflags, touches no device) so it unit-tests without a GPU.
///
/// The mapping is deliberately exhaustive — rivals (research 05 competitive analysis) skip
/// SW_POWER_CAP and SW_THERMAL_SLOWDOWN, which are the *dominant* causes on power-limited
/// consumer parts (a 4090 Laptop spends most of its life power-capped, not at the silicon's
/// hardware brake), so a monitor that only reports HW slowdown silently misses why the card
/// is slow:
/// - SW_POWER_CAP → `power_cap` (the software power-scaling algorithm reducing clocks).
/// - SW/HW_THERMAL_SLOWDOWN → `thermal` (over GPU/memory temp; either tier is "thermal").
/// - HW_SLOWDOWN / HW_POWER_BRAKE_SLOWDOWN → `hw_slowdown` (the 2x+ hardware brake — temp,
///   external power-brake assertion, or fast-trigger overcurrent).
/// - SYNC_BOOST → `sync_boost` (held down by another GPU in the sync-boost group).
/// - APPLICATIONS_CLOCKS_SETTING, DISPLAY_CLOCK_SETTING, and any future/unrecognized bit →
///   `other`. These are real clock limiters worth surfacing, but they are user/display
///   *configuration*, not a slowdown event — they land in the catch-all rather than masquerade
///   as thermal or power throttling.
/// - GPU_IDLE and NONE set nothing: an idle GPU is not throttling, and narrating idle as a
///   throttle event would be a confidently-wrong story. (See `ThrottleReasons::any`.)
fn map_throttle(bits: NvmlThrottle) -> ThrottleReasons {
    // Bits that map to a specific category, plus the two we intentionally treat as "nothing"
    // (GPU_IDLE, NONE). Anything outside this set is an unrecognized/future bit → `other`,
    // so tolerant decoding never silently drops a reason.
    let categorized = NvmlThrottle::SW_POWER_CAP
        | NvmlThrottle::SW_THERMAL_SLOWDOWN
        | NvmlThrottle::HW_THERMAL_SLOWDOWN
        | NvmlThrottle::HW_SLOWDOWN
        | NvmlThrottle::HW_POWER_BRAKE_SLOWDOWN
        | NvmlThrottle::SYNC_BOOST
        | NvmlThrottle::APPLICATIONS_CLOCKS_SETTING
        | NvmlThrottle::DISPLAY_CLOCK_SETTING
        | NvmlThrottle::GPU_IDLE
        | NvmlThrottle::NONE;

    // `other` covers the two configuration limiters AND any bit we do not know about.
    let other = bits.intersects(
        NvmlThrottle::APPLICATIONS_CLOCKS_SETTING | NvmlThrottle::DISPLAY_CLOCK_SETTING,
    ) || !(bits - categorized).is_empty();

    ThrottleReasons {
        thermal: bits
            .intersects(NvmlThrottle::SW_THERMAL_SLOWDOWN | NvmlThrottle::HW_THERMAL_SLOWDOWN),
        power_cap: bits.contains(NvmlThrottle::SW_POWER_CAP),
        hw_slowdown: bits
            .intersects(NvmlThrottle::HW_SLOWDOWN | NvmlThrottle::HW_POWER_BRAKE_SLOWDOWN),
        sync_boost: bits.contains(NvmlThrottle::SYNC_BOOST),
        other,
    }
}

impl GpuBackend for NvidiaBackend {
    fn name(&self) -> &'static str {
        "nvidia"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        self.devs.iter().map(|(_, id)| id.clone()).collect()
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        let i = self.index_of(dev)?;
        let d = self
            .nvml
            .device_by_index(i)
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;

        // Why the process list/columns may be incomplete differs per OS: Linux = WSL2
        // (detected once at init); Windows = the per-device driver model (§2.7 — WDDM is
        // where NVML cannot see per-process VRAM; mixed WDDM/TCC multi-GPU boxes exist,
        // hence per-device rather than per-backend) crossed with whether the PDH fill
        // (§2.4) actually attributes this device.
        #[cfg(target_os = "linux")]
        let process_hint = self.process_hint.clone();
        #[cfg(target_os = "linux")]
        let source_caveat = None;
        #[cfg(target_os = "windows")]
        let (process_hint, source_caveat) = {
            #[cfg(feature = "wddm")]
            let pdh = if !crate::wddm::pdh::shared().engine_object_present() {
                PdhAttribution::NoPdh
            } else if self.luid_of(dev).is_some() {
                PdhAttribution::Available
            } else {
                PdhAttribution::NoLuidMatch
            };
            #[cfg(not(feature = "wddm"))]
            let pdh = PdhAttribution::NoPdh;
            (
                windows_process_hint(device_driver_model(&d), pdh),
                windows_source_caveat(pdh),
            )
        };

        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Nvidia,
            name: opt(d.name()).unwrap_or_else(|| "NVIDIA GPU".into()),
            backend: "nvidia".into(),
            // memory_info binds nvmlDeviceGetMemoryInfo_v2 (R510+, early 2022). On a
            // pre-R510 driver it fails with FailedToLoadSymbol → None via opt(): the
            // documented driver floor (§2.2) renders as "unavailable", never an error.
            mem_total_bytes: opt(d.memory_info()).map(|m| m.total),
            power_limit_mw: opt(d.enforced_power_limit()),
            max_sm_clock_mhz: opt(d.max_clock_info(Clock::SM)),
            temp_slowdown_c: opt(d.temperature_threshold(TemperatureThreshold::Slowdown))
                .map(|t| t as f32),
            driver_version: opt(self.nvml.sys_driver_version()),
            process_hint,
            source_caveat,
            pcie_max_gen: opt(d.max_pcie_link_gen()),
            pcie_max_width: opt(d.max_pcie_link_width()),
            limits: device_limits(&d),
        })
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let i = self.index_of(dev)?;
        let d = self
            .nvml
            .device_by_index(i)
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;

        let mut causes = Causes::default();
        // MIG state first: it explains a NOT_SUPPORTED utilization below. Device-level
        // only — the mode and each MIG device's memory (NVML has no per-instance
        // utilization; that needs DCGM). GeForce boards answer NOT_SUPPORTED → None.
        let mig = opt(d.mig_mode()).map(|m| {
            let instances = (m.current == MIG_ENABLE)
                .then(|| {
                    let max = opt(d.mig_device_count())?;
                    let list: Vec<MigInstance> = (0..max)
                        .filter_map(|i| {
                            // Unpopulated slots answer NOT_FOUND/INVALID_ARG — skipped.
                            let m = d.mig_device_by_index(i).ok()?;
                            let mem = opt(m.memory_info());
                            Some(MigInstance {
                                index: i,
                                name: opt(m.name()),
                                mem_used_bytes: mem.as_ref().map(|x| x.used),
                                mem_total_bytes: mem.map(|x| x.total),
                            })
                        })
                        .collect();
                    Some(list)
                })
                .flatten();
            mig_state(m.current, m.pending, instances)
        });
        // Device-level duty-cycle utilization. MIG-enabled GPUs legitimately return
        // NOT_SUPPORTED here → None (Linux-only concern: MIG does not exist on Windows),
        // and the cause says MIG rather than "this board".
        let util = match d.utilization_rates() {
            Ok(u) => Some(u),
            Err(NvmlError::NotSupported) if mig.as_ref().is_some_and(|m| m.enabled) => {
                for f in ["util_pct", "mem_bw_util_pct"] {
                    causes.note(f, cause::MIG_ENABLED);
                }
                None
            }
            Err(e) => causes.got("util_pct", Err(e)),
        };
        // Pre-R510: FailedToLoadSymbol → None, same floor as static_info. The same
        // _v2 struct carries the driver's reserved carve-out (neither used nor free).
        let nvml_mem = causes.got("mem_reserved_bytes", d.memory_info());
        let nvml_mem_used = nvml_mem.as_ref().map(|m| m.used);
        // §2.3: under WDDM, NVML's `used` is the driver's view of a *virtualized* space
        // (VidMm can page VRAM to system RAM) and can diverge from the OS's number. The
        // PDH adapter-level Dedicated Usage (the VidMm truth — KB4490156) is the primary
        // Windows source; the NVML view is the fallback, named as "driver view" by the
        // static source_caveat. Elsewhere the NVML number IS the device truth.
        #[cfg(all(target_os = "windows", feature = "wddm"))]
        let mem_used_bytes = self
            .luid_of(dev)
            .and_then(|(h, l)| {
                crate::wddm::pdh::shared()
                    .snapshot(now_ms())
                    .and_then(|s| crate::wddm::pdh::adapter_bytes(&s.adapter_dedicated, h, l))
            })
            .or(nvml_mem_used);
        #[cfg(not(all(target_os = "windows", feature = "wddm")))]
        let mem_used_bytes = nvml_mem_used;
        // Throttle reasons are empirically readable under WDDM — same mapping as Linux.
        // A failed query (NOT_SUPPORTED, GPU lost, ...) is an unobservable tick → `None`,
        // NEVER the all-false default: that would assert "not throttling" as a fact this
        // tick did not observe (§5.4 — the fabricated negative the model change exists
        // to make unrepresentable).
        let throttle_bits = causes.got("throttle", d.current_throttle_reasons());
        let throttle = throttle_bits.map(map_throttle);
        // The same bits in the driver's own terms: "applications clocks setting" is a
        // readable, specific cause the `other` bucket would otherwise hide.
        let throttle_detail = throttle_bits.map(extras::throttle_names);
        let bar1 = causes.got("bar1_used_bytes", d.bar1_memory_info());
        // NOT_SUPPORTED on non-ECC parts and when ECC is disabled → None, never 0.
        let ecc_uncorrected = causes.got(
            "ecc_uncorrected",
            d.total_ecc_errors(
                nvml_wrapper::enum_wrappers::device::MemoryError::Uncorrected,
                nvml_wrapper::enum_wrappers::device::EccCounter::Volatile,
            ),
        );
        // Page retirement and row remapping act on ECC-detected errors. Without a
        // readable ECC counter their counts are not observations: a GeForce RTX 4090
        // Laptop (no ECC) answered nvmlDeviceGetRemappedRows with SUCCESS and all zeros,
        // which would read as "checked, nothing remapped". Gated → None.
        let ecc_present = ecc_uncorrected.is_some();
        // Page retirement (pre-Ampere datacenter): both causes must answer, or the sum
        // would understate.
        let retired_pages = ecc_present
            .then(|| {
                use nvml_wrapper::enum_wrappers::device::RetirementCause::*;
                let sbe = causes.got("retired_pages", d.retired_pages(MultipleSingleBitEccErrors));
                let dbe = sbe
                    .as_ref()
                    .and_then(|_| causes.got("retired_pages", d.retired_pages(DoubleBitEccError)));
                sbe.zip(dbe).map(|(a, b)| (a.len() + b.len()) as u64)
            })
            .flatten();
        // PCIe throughput is OPT-IN: each direction's read blocks ~20 ms inside the
        // driver (a byte counter over a 20 ms window) — see `crate::options`.
        let (pcie_tx_kb_s, pcie_rx_kb_s) = if crate::options::pcie_throughput_enabled() {
            use nvml_wrapper::enum_wrappers::device::PcieUtilCounter;
            (
                causes.got("pcie_tx_kb_s", d.pcie_throughput(PcieUtilCounter::Send)),
                causes.got("pcie_rx_kb_s", d.pcie_throughput(PcieUtilCounter::Receive)),
            )
        } else {
            causes.note("pcie_tx_kb_s", cause::OPT_IN);
            causes.note("pcie_rx_kb_s", cause::OPT_IN);
            (None, None)
        };
        let nvlink = nvlink_states(|l| d.link_wrapper_for(l).is_active().ok());
        // The per-engine readings NVML has beyond the separate encoder/decoder figures:
        // the JPEG and optical-flow engines. Neither answering leaves `engines` None
        // with the cause the driver actually returned (NOT_SUPPORTED named as such).
        let mut engine_err: Option<NvmlError> = None;
        let engine_list: Vec<EngineUtil> = [extras::Engine::Jpeg, extras::Engine::Ofa]
            .into_iter()
            .filter_map(|e| match extras::engine_util_pct(&self.nvml, &d, e) {
                Ok(pct) => pct.map(|pct| EngineUtil {
                    name: e.name().into(),
                    pct,
                }),
                Err(err) => {
                    // A NOT_SUPPORTED from either engine is the one worth naming.
                    if !matches!(engine_err, Some(NvmlError::NotSupported)) {
                        engine_err = Some(err);
                    }
                    None
                }
            })
            .collect();
        let engines = if engine_list.is_empty() {
            match &engine_err {
                Some(NvmlError::NotSupported) => causes.note("engines", cause::NOT_SUPPORTED),
                Some(e) => {
                    if let Some(c) = error_cause(e) {
                        causes.note("engines", c);
                    }
                }
                None => {}
            }
            None
        } else {
            Some(engine_list)
        };
        let temp_margin_c = causes
            .got(
                "temp_margin_c",
                extras::margin_temperature_c(&self.nvml, &d),
            )
            .flatten();
        let pcie_replay_count = causes
            .got("pcie_replay_count", d.pcie_replay_counter())
            .map(u64::from);
        // Frame-buffer capture: 0 sessions is an observed "none", and then the averages
        // are "nothing to average" — `None`, never a 0-fps reading.
        let fbc = causes.got("fbc_sessions", d.fbc_stats());
        let fbc_running = fbc.as_ref().filter(|f| f.sessions_count > 0);

        // NVML's own fan count: 0 is an OBSERVED "no fan" (laptops, passive datacenter
        // boards) and saves two calls a tick; an error (older driver, no symbol) leaves
        // the per-fan reads to answer for themselves.
        let fanless = matches!(d.num_fans(), Ok(0));
        // Encoder sessions: 0 is an observed "none running", and then NVML's 0 fps / 0 µs
        // averages are "nothing to average" — `None`, never a 0-fps reading.
        let enc = causes.got("encoder_sessions", d.encoder_stats());
        let enc_running = enc.as_ref().filter(|e| e.session_count > 0);
        // Clocks-event duration counters: one field-value call for all five.
        let ts_now = now_ms();
        let counters: Option<[Option<u64>; 5]> = d
            .field_values_for(&CLOCKS_EVENT_FIELDS.map(nvml_wrapper::structs::device::FieldId))
            .ok()
            .map(|v| {
                let mut out = [None; 5];
                for (k, r) in v.into_iter().enumerate().take(5) {
                    out[k] = r.ok().and_then(|x| match x.value.ok()? {
                        SampleValue::U64(n) => Some(n),
                        SampleValue::U32(n) => Some(u64::from(n)),
                        SampleValue::I64(n) => u64::try_from(n).ok(),
                        SampleValue::F64(_) => None,
                    });
                }
                out
            })
            .filter(|c| c.iter().any(Option::is_some));
        let clocks_event = match (counters, self.clocks_prev.get(&i)) {
            (Some(cur), Some((t0, prev))) => {
                clocks_event_shares(prev, &cur, ts_now.saturating_sub(*t0))
            }
            (Some(_), None) => {
                causes.note("clocks_event", cause::FIRST_SAMPLE);
                None
            }
            (None, _) => None,
        };
        match counters {
            Some(c) => {
                self.clocks_prev.insert(i, (ts_now, c));
            }
            None => {
                self.clocks_prev.remove(&i);
            }
        }
        let mut sample = DynamicSample {
            ts_ms: now_ms(),
            util_pct: util.as_ref().map(|u| u.gpu as f32),
            // NVML utilization is a whole-device duty-cycle, not an engine headline.
            util_engine: None,
            mem_used_bytes,
            power_mw: causes.got("power_mw", d.power_usage()),
            temp_c: causes
                .got("temp_c", d.temperature(TemperatureSensor::Gpu))
                .map(|t| t as f32),
            fan_pct: if fanless {
                causes.note("fan_pct", cause::NO_FAN);
                None
            } else {
                causes.got("fan_pct", d.fan_speed(0)).map(|f| f as f32)
            },
            sm_clock_mhz: causes.got("sm_clock_mhz", d.clock_info(Clock::SM)),
            mem_clock_mhz: causes.got("mem_clock_mhz", d.clock_info(Clock::Memory)),
            encoder_pct: causes
                .got("encoder_pct", d.encoder_utilization())
                .map(|e| e.utilization as f32),
            decoder_pct: causes
                .got("decoder_pct", d.decoder_utilization())
                .map(|e| e.utilization as f32),
            throttle,
            // Cheap reads (PCIe-throughput sampling — the ~20ms blocking call — is opt-in
            // and read above).
            power_limit_mw: causes.got("power_limit_mw", d.enforced_power_limit()),
            pcie_gen: causes.got("pcie_gen", d.current_pcie_link_gen()),
            pcie_width: causes.got("pcie_width", d.current_pcie_link_width()),
            ecc_uncorrected,
            // The memory-controller duty-cycle rides the same utilization call as util.
            mem_bw_util_pct: util.as_ref().map(|u| u.memory as f32),
            // Volta+; NOT_SUPPORTED elsewhere (and on some laptop parts) → None.
            energy_mj: opt(d.total_energy_consumption()),
            pstate: opt(d.performance_state()).and_then(pstate_index),
            // Tach-equipped discrete boards only; laptops/passive parts → NOT_SUPPORTED.
            fan_rpm: if fanless {
                causes.note("fan_rpm", cause::NO_FAN);
                None
            } else {
                opt(d.fan_speed_rpm(0))
            },
            // NVML 12.x has no public hotspot/junction sensor (TemperatureSensor has only
            // Gpu) — honest absence rather than a reverse-engineered register.
            temp_junction_c: None,
            temp_mem_c: memory_temp_c(&d),
            // No voltage query in NVML's public API.
            voltage_mv: None,
            // JPEG / OFA (see above) — never a complete split: graphics/compute is the
            // one device duty-cycle in `util_pct`.
            engines,
            // Same volatile counter family as ecc_uncorrected: None on non-ECC parts.
            ecc_corrected: causes.got(
                "ecc_corrected",
                d.total_ecc_errors(
                    nvml_wrapper::enum_wrappers::device::MemoryError::Corrected,
                    nvml_wrapper::enum_wrappers::device::EccCounter::Volatile,
                ),
            ),
            retired_pages,
            retired_pages_pending: ecc_present
                .then(|| causes.got("retired_pages_pending", d.are_pages_pending_retired()))
                .flatten(),
            remapped_rows: ecc_present
                .then(|| causes.got("remapped_rows", remapped_rows(&self.nvml, &d)))
                .flatten(),
            bar1_used_bytes: bar1.as_ref().map(|b| b.used),
            bar1_total_bytes: bar1.map(|b| b.total),
            // AMD-only (GTT) / Intel-only (RC6) / AMD-only combined media figure.
            gtt_used_bytes: None,
            gtt_total_bytes: None,
            graphics_clock_mhz: causes.got("graphics_clock_mhz", d.clock_info(Clock::Graphics)),
            video_clock_mhz: causes.got("video_clock_mhz", d.clock_info(Clock::Video)),
            pcie_tx_kb_s,
            pcie_rx_kb_s,
            media_pct: None,
            rc6_pct: None,
            mig,
            nvlink,
            encoder_sessions: enc.as_ref().map(|e| e.session_count),
            encoder_fps: enc_running.map(|e| e.average_fps),
            encoder_latency_us: enc_running.map(|e| e.average_latency),
            clocks_event,
            throttle_detail,
            mem_reserved_bytes: nvml_mem.as_ref().map(|m| m.reserved),
            temp_margin_c,
            pcie_replay_count,
            fbc_sessions: fbc.as_ref().map(|f| f.sessions_count),
            fbc_fps: fbc_running.map(|f| f.average_fps),
            fbc_latency_us: fbc_running.map(|f| f.average_latency),
            // An Intel reading (the GT's requested frequency).
            requested_clock_mhz: None,
            absence: None,
        };
        causes.apply(&mut sample);
        Ok(sample)
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        // A new refresh pass begins when a device repeats: prune the per-pid caches to
        // the pids the WHOLE finished pass listed (all devices), never per device.
        #[cfg(target_os = "linux")]
        self.pids.begin_device(dev);
        let i = self.index_of(dev)?;
        let d = self
            .nvml
            .device_by_index(i)
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;

        // PIDs + VRAM from the compute and graphics lists; a PID in both is "C+G".
        #[cfg(target_os = "linux")]
        let (compute, graphics) = (
            d.running_compute_processes().unwrap_or_default(),
            d.running_graphics_processes().unwrap_or_default(),
        );
        // Windows: same lists, plus the §2.2 pre-R510 fallback. nvml-wrapper 0.12 binds
        // the _v3 symbols (R510+); a pre-2022 driver yields FailedToLoadSymbol, and only
        // then is the _v2 variant retried once (requires nvml-wrapper's "legacy-functions"
        // feature) before giving up to an empty list. PID enumeration is NVML's job even
        // under WDDM — it is the per-process *memory* that WDDM hides (see
        // `used_gpu_memory_bytes`).
        #[cfg(target_os = "windows")]
        let (compute, graphics) = (
            match d.running_compute_processes() {
                Ok(v) => v,
                Err(e) if should_retry_v2(&e) => {
                    d.running_compute_processes_v2().unwrap_or_default()
                }
                Err(_) => Vec::new(),
            },
            match d.running_graphics_processes() {
                Ok(v) => v,
                Err(e) if should_retry_v2(&e) => {
                    d.running_graphics_processes_v2().unwrap_or_default()
                }
                Err(_) => Vec::new(),
            },
        );

        let mut by_pid: HashMap<u32, ProcessSample> = HashMap::new();
        for (list, kind) in [
            (compute, ProcessKind::Compute),
            (graphics, ProcessKind::Graphics),
        ] {
            for p in list {
                // WDDM (always) / WSL2: VRAM legitimately unavailable → None, never 0;
                // show the process anyway. See `used_gpu_memory_bytes` for the full story.
                let mem = used_gpu_memory_bytes(&p.used_gpu_memory);
                by_pid
                    .entry(p.pid)
                    .and_modify(|e| {
                        e.kind = ProcessKind::Both;
                        if e.mem_bytes.is_none() {
                            e.mem_bytes = mem;
                        }
                    })
                    .or_insert_with(|| ProcessSample {
                        pid: p.pid,
                        name: self.process_name(p.pid),
                        kind,
                        mem_bytes: mem,
                        util_pct: None,
                        cpu_pct: None,
                        container: None,
                        cmdline: None,
                        user: None,
                        start_ms: None,
                        ppid: None,
                        host_mem_bytes: None,
                        enc_pct: None,
                        dec_pct: None,
                        mem_bw_util_pct: None,
                        gpu_sysmem_bytes: None,
                        absence: None,
                    });
            }
        }

        // Per-PID utilization samples since our last watermark. NOT_FOUND when nothing ran
        // is normal; semantics are weak under concurrency (documented NVML limitation), so
        // these populate a column, never headline numbers. Linux-only: per NVIDIA's own
        // forum guidance the samples are only meaningful when a single process owns the
        // GPU, and on Windows the PDH per-pid `GPU Engine` counters are strictly better —
        // the §2.4 join below fills `util_pct` from the shared PDH snapshot instead, so
        // this API is deliberately never called there.
        #[cfg(target_os = "linux")]
        {
            let since = self.last_util_ts.get(&i).copied().unwrap_or(0);
            // Why a process's util/enc/dec stay "—": no sample for it since the watermark
            // (it ran no GPU work — NVML's NOT_FOUND for "nothing ran" included), or the
            // call itself failed.
            let missing = match d.process_utilization_stats(since) {
                Ok(samples) => {
                    let mut newest = since;
                    for s in samples {
                        newest = newest.max(s.timestamp);
                        if let Some(p) = by_pid.get_mut(&s.pid) {
                            p.util_pct = Some(s.sm_util as f32);
                            // The same sample carries the video engines: nvtop's ENC/DEC.
                            p.enc_pct = Some(s.enc_util as f32);
                            p.dec_pct = Some(s.dec_util as f32);
                            // …and the memory controller: this process's share of the
                            // device's memory-busy duty-cycle.
                            p.mem_bw_util_pct = Some(s.mem_util as f32);
                        }
                    }
                    self.last_util_ts.insert(i, newest);
                    cause::NO_UTIL_SAMPLE
                }
                Err(NvmlError::NotFound) => cause::NO_UTIL_SAMPLE,
                Err(NvmlError::NotSupported) => cause::NOT_SUPPORTED,
                Err(e) => error_cause(&e).unwrap_or(cause::QUERY_FAILED),
            };
            for p in by_pid.values_mut().filter(|p| p.util_pct.is_none()) {
                for f in ["util_pct", "enc_pct", "dec_pct", "mem_bw_util_pct"] {
                    p.note_absent(f, missing);
                }
            }
        }

        // CPU% and container identity come from /proc on Linux (Windows has neither — both
        // stay None there). The per-PID caches are pruned once per refresh pass across all
        // devices (see `begin_device` above). container_of is stateless.
        #[cfg(target_os = "linux")]
        {
            for (pid, p) in by_pid.iter_mut() {
                p.cpu_pct = self.pids.cpu_pct(*pid);
                p.container = crate::proc_meta::container_of(*pid);
                p.cmdline = crate::proc_meta::cmdline_of(*pid);
                (p.user, p.start_ms) = self.pids.identity(*pid);
                (p.ppid, p.host_mem_bytes) = crate::proc_meta::host_of(*pid);
                crate::proc_meta::note_proc_absences(p);
            }
        }

        // §2.4: fill the WDDM-hidden columns from the shared PDH snapshot, joined by
        // (pid, this device's LUID). NVML stays the spine — it knows compute vs graphics —
        // and PDH supplies what WDDM hides from it: per-process dedicated VRAM
        // (`GPU Process Memory\Dedicated Usage`; Shared Usage is NEVER folded in) and the
        // per-pid max-across-engines busy% (the Task-Manager-comparable number, scheduler
        // duty-cycle). Pids only PDH sees (e.g. dwm.exe when the graphics list misses it)
        // are appended; their kind is Unknown unless the Compute/Cuda engtype heuristic
        // (§3.5) upgrades it. A failed LUID match (`luid_of` → None) leaves every column
        // honestly None — `process_hint` already explains why.
        #[cfg(all(target_os = "windows", feature = "wddm"))]
        if let Some((h, l)) = self.luid_of(dev) {
            if let Some(snap) = crate::wddm::pdh::shared().snapshot(now_ms()) {
                let util = crate::wddm::pdh::per_pid_util(&snap.engine_util, h, l);
                let mem = crate::wddm::pdh::per_pid_bytes(&snap.proc_dedicated, h, l);
                for (pid, p) in by_pid.iter_mut() {
                    if p.mem_bytes.is_none() {
                        p.mem_bytes = mem.get(pid).copied();
                    }
                    if p.util_pct.is_none() {
                        p.util_pct = util.get(pid).map(|u| u.pct as f32);
                    }
                }
                let mut pdh_only: Vec<u32> = util
                    .keys()
                    .chain(mem.keys())
                    .copied()
                    .filter(|pid| !by_pid.contains_key(pid))
                    .collect();
                pdh_only.sort_unstable();
                pdh_only.dedup();
                for pid in pdh_only {
                    by_pid.insert(
                        pid,
                        ProcessSample {
                            pid,
                            name: crate::wddm::os_process_name(pid),
                            kind: if util.get(&pid).is_some_and(|u| u.compute_hint) {
                                ProcessKind::Compute
                            } else {
                                ProcessKind::Unknown
                            },
                            mem_bytes: mem.get(&pid).copied(),
                            util_pct: util.get(&pid).map(|u| u.pct as f32),
                            cpu_pct: None,
                            container: None,
                            // Windows has no /proc; reading another process's PEB is
                            // out of scope (§3.5).
                            cmdline: None,
                            user: None,
                            start_ms: None,
                            ppid: None,
                            host_mem_bytes: None,
                            enc_pct: None,
                            dec_pct: None,
                            mem_bw_util_pct: None,
                            gpu_sysmem_bytes: None,
                            absence: None,
                        },
                    );
                }
            }
        }

        // Windows has no /proc: the start time comes from the process handle
        // (`proc_signal::start_ms`, the unit its recycled-pid guard compares against),
        // so ending a process from the GUI/TUI can refuse a pid reused since the row.
        #[cfg(target_os = "windows")]
        for (pid, p) in by_pid.iter_mut() {
            p.start_ms = crate::proc_signal::start_ms(*pid);
        }

        Ok(by_pid.into_values().collect())
    }
}

#[cfg(test)]
mod tests;
