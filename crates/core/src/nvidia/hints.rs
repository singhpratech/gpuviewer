//! Where NVML's process list is known-absent or partial, and why: WSL2 detection, the
//! Windows driver-model (WDDM/TCC/MCDM) classification, the process-list hints and
//! source caveats it drives, and the v2→v1 process-query retry rule. Split out of
//! `nvidia.rs`; everything here is pure and unit-tested on every OS.

#[cfg(target_os = "windows")]
use nvml_wrapper::enum_wrappers::device::DriverModel;
#[cfg(any(target_os = "windows", test))]
use nvml_wrapper::error::NvmlError;

/// WSL kernels self-identify via the release string (e.g.
/// `5.15.167.4-microsoft-standard-WSL2`; WSL1-era kernels used capital-M `Microsoft`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn is_wsl(osrelease: &str) -> bool {
    osrelease.to_ascii_lowercase().contains("microsoft")
}

/// `StaticInfo::process_hint` for environments where the process list is known-absent.
/// WSL2 passes the GPU through but exposes no per-process info at the driver level —
/// say so up front instead of rendering a silently-empty table. A failed read just means
/// "nothing to explain"; this must never fail init.
#[cfg(target_os = "linux")]
pub(super) fn wsl_process_hint() -> Option<String> {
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
pub(super) fn explicit_lib_path_for(target_os: &str) -> Option<&'static str> {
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
pub(super) enum DriverModelClass {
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
pub(super) fn classify_driver_model_err(e: &NvmlError) -> DriverModelClass {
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
pub(super) enum PdhAttribution {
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
pub(super) fn windows_process_hint(model: DriverModelClass, pdh: PdhAttribution) -> Option<String> {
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
pub(super) fn windows_source_caveat(pdh: PdhAttribution) -> Option<String> {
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
pub(super) fn device_driver_model(d: &nvml_wrapper::Device<'_>) -> DriverModelClass {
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
pub(super) fn should_retry_v2(e: &NvmlError) -> bool {
    matches!(e, NvmlError::FailedToLoadSymbol(_))
}
