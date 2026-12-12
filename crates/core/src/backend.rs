//! The vendor backend abstraction — nvtop's `struct gpu_vendor` vtable, translated to Rust.
//!
//! Contract:
//! - `init()` failing is normal (driver/library absent) — the registry drops the backend
//!   silently and the rest of the tool keeps working.
//! - Per-metric absence is `None` in the sample, never an `Err`. `Err` from a refresh means
//!   "this refresh produced nothing usable" (device fell off the bus, etc.) and is survivable.

use crate::model::{DeviceId, DynamicSample, ProcessSample, StaticInfo};

#[derive(Debug)]
pub enum BackendError {
    /// Backend or device unavailable (missing library/driver/permission). Normal outcome.
    Unavailable(String),
    /// The backend works but this machine has no device of its vendor (no amdgpu/i915
    /// node, no NVIDIA driver library, no hardware DXGI adapter, no Metal device). The
    /// most common outcome of all — reported by `doctor`, never as a launch warning.
    NoDevices(String),
    /// Unknown device id passed in.
    DeviceNotFound(DeviceId),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::Unavailable(why) => write!(f, "unavailable: {why}"),
            BackendError::NoDevices(why) => write!(f, "{why}"),
            BackendError::DeviceNotFound(id) => write!(f, "device not found: {id}"),
        }
    }
}

impl std::error::Error for BackendError {}

pub trait GpuBackend: Send {
    fn name(&self) -> &'static str;

    /// Devices this backend can see. Called once after init.
    fn devices(&mut self) -> Vec<DeviceId>;

    /// Queried once per device.
    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError>;

    /// Called every tick.
    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError>;

    /// Called every tick, separately from dynamic info (some sources differ).
    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError>;

    /// Facts about the device's driver interface that a hardware report must state —
    /// e.g. AMD's `gpu_metrics` table revision, which decides every throttle decoder —
    /// as `(label, value)` lines for `gpuviewer doctor`. Read on demand, never per tick.
    /// Default: none.
    fn interface_notes(&mut self, _dev: &DeviceId) -> Vec<(&'static str, String)> {
        Vec::new()
    }

    /// Devices this backend ENUMERATED but cannot serve, one line each with the error it
    /// observed (NVML counting a board whose handle will not open). Such a device is in
    /// no frame, so this is the only place it is named: printed at launch
    /// ([`unserved_warnings`]) and listed by `gpuviewer doctor` — a board must never
    /// vanish without a word. Default: none.
    fn unserved(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Explicit registry — no constructor/inventory magic. Each backend's failed init is
/// logged and skipped.
///
/// Registry order is load-bearing (design cross-platform.md §3.7/§9):
/// **nvidia → amd → intel → wddm → apple**. The collector dedupes devices across
/// backends by normalized PCI address, first backend wins — so NVML (the richer source)
/// must register before wddm to claim NVIDIA boards, and AMD/Intel adapters — plus
/// NVIDIA boards on driverless/broken-NVML machines — fall through to wddm. No new
/// dedupe mechanism here: synthetic non-PCI ids (`wddm:…`, `apple:…`, `mock:…`) never
/// dedupe by design — a double listing is visible and honest, a wrong merge is not.
///
/// `force_mock` returns ONLY the mock backend — its purpose is deterministic CI/demo
/// output, so real devices must not leak in. Otherwise the mock is the fallback when no
/// real backend initialized (so the TUI always has something to show, clearly labeled).
///
/// Only a backend that FAILED is printed: one whose vendor simply has no device here
/// ([`BackendError::NoDevices`]) stays quiet — an AMD-less machine hearing "amd backend
/// skipped" on every launch is noise, and `gpuviewer doctor` lists every backend anyway.
pub fn all_backends(force_mock: bool) -> Vec<Box<dyn GpuBackend>> {
    let (backends, warnings) = backends_with_warnings(force_mock);
    for line in warnings {
        eprintln!("{line}");
    }
    backends
}

/// [`all_backends`] returning its launch warnings instead of printing them: the failed
/// backends ([`launch_warnings`]) and the devices an initialized backend could not serve
/// ([`unserved_warnings`]). The TUI also shows them in its footer at startup — stderr
/// is hidden behind the alternate screen.
pub fn backends_with_warnings(force_mock: bool) -> (Vec<Box<dyn GpuBackend>>, Vec<String>) {
    let (backends, problems) = backends_with_problems(force_mock);
    (backends, problems.iter().map(Unmonitored::line).collect())
}

/// Something present that this session does not monitor: a compiled-in backend that
/// FAILED to initialize (absence — `NoDevices` — is not a problem and never listed), or a
/// board an initialized backend enumerated but could not open ([`GpuBackend::unserved`]).
/// The `--json` stream carries these on every frame (`unmonitored`, NDJSON v1 additive),
/// so a viewer fed by the tray's re-broadcast — which never sees the child's stderr —
/// can still say a GPU is there and why it is not shown, instead of dropping it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Unmonitored {
    /// The backend's registry name (`nvidia`, `amd`, …).
    pub backend: String,
    /// The observed cause, as the backend worded it.
    pub reason: String,
    /// `true` = the whole backend failed to start; `false` = one board it could not open.
    #[serde(default)]
    pub backend_failed: bool,
}

impl Unmonitored {
    /// The stderr launch-warning line ([`is_launch_warning`] recognizes it).
    pub fn line(&self) -> String {
        if self.backend_failed {
            format!(
                "gpuviewer: {} backend skipped: {}",
                self.backend, self.reason
            )
        } else {
            format!("gpuviewer: {} backend: {}", self.backend, self.reason)
        }
    }
}

/// [`backends_with_warnings`] keeping each warning structured ([`Unmonitored`]).
pub fn backends_with_problems(force_mock: bool) -> (Vec<Box<dyn GpuBackend>>, Vec<Unmonitored>) {
    let (backends, skipped) = probe_backends_detailed(force_mock);
    let problems = unmonitored(&skipped, &backends);
    (backends, problems)
}

/// The [`Unmonitored`] list for a probe's skips and initialized backends: failures
/// first (in registry order), then each backend's unserved boards.
pub fn unmonitored(
    skipped: &[SkippedDetail],
    backends: &[Box<dyn GpuBackend>],
) -> Vec<Unmonitored> {
    let mut out: Vec<Unmonitored> = skipped
        .iter()
        .filter(|(_, e)| !matches!(e, BackendError::NoDevices(_)))
        .map(|(name, e)| Unmonitored {
            backend: (*name).to_string(),
            reason: e.to_string(),
            backend_failed: true,
        })
        .collect();
    for b in backends {
        out.extend(b.unserved().into_iter().map(|reason| Unmonitored {
            backend: b.name().to_string(),
            reason,
            backend_failed: false,
        }));
    }
    out
}

/// One stderr line per device an initialized backend enumerated but cannot serve
/// ([`GpuBackend::unserved`]).
pub fn unserved_warnings(backends: &[Box<dyn GpuBackend>]) -> Vec<String> {
    backends
        .iter()
        .flat_map(|b| {
            b.unserved()
                .into_iter()
                .map(move |n| format!("gpuviewer: {} backend: {n}", b.name()))
        })
        .collect()
}

/// Whether a line a `gpuviewer` child wrote to stderr is one of its launch warnings —
/// a backend that failed ([`launch_warnings`]) or a device it could not serve
/// ([`unserved_warnings`]). The GUI raises these as a toast instead of leaving them in
/// the waiting screen's log, which a running dashboard never shows.
pub fn is_launch_warning(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("gpuviewer: ") else {
        return false;
    };
    rest.split_once(' ').is_some_and(|(_, tail)| {
        tail.starts_with("backend skipped: ") || tail.starts_with("backend: ")
    })
}

/// The stderr lines [`all_backends`] prints for `skipped`: failures only.
pub fn launch_warnings(skipped: &[SkippedDetail]) -> Vec<String> {
    skipped
        .iter()
        .filter(|(_, e)| !matches!(e, BackendError::NoDevices(_)))
        .map(|(name, e)| format!("gpuviewer: {name} backend skipped: {e}"))
        .collect()
}

/// A compiled-in backend that did not initialize: its name and the reason.
pub type SkippedBackend = (&'static str, String);

/// [`all_backends`] without the stderr side channel: the initialized backends plus, for
/// every compiled-in backend that did NOT initialize, its name and the reason. `gpuviewer
/// doctor` prints the reasons as part of its report instead of as warnings. Same order,
/// same mock rules.
pub fn probe_backends(force_mock: bool) -> (Vec<Box<dyn GpuBackend>>, Vec<SkippedBackend>) {
    let (backends, skipped) = probe_backends_detailed(force_mock);
    (
        backends,
        skipped
            .into_iter()
            .map(|(n, e)| (n, e.to_string()))
            .collect(),
    )
}

/// A compiled-in backend that did not initialize, with its typed error.
pub type SkippedDetail = (&'static str, BackendError);

/// [`probe_backends`] keeping each skip's typed error (absent vs failed).
pub fn probe_backends_detailed(force_mock: bool) -> (Vec<Box<dyn GpuBackend>>, Vec<SkippedDetail>) {
    #[allow(unused_mut)]
    let mut skipped: Vec<SkippedDetail> = Vec::new();
    if force_mock {
        return (
            vec![Box::new(crate::mock::MockBackend::from_env())],
            skipped,
        );
    }

    let mut backends: Vec<Box<dyn GpuBackend>> = Vec::new();

    #[cfg(all(feature = "nvidia", any(target_os = "linux", target_os = "windows")))]
    match crate::nvidia::NvidiaBackend::init() {
        Ok(b) => backends.push(Box::new(b)),
        Err(e) => skipped.push(("nvidia", e)),
    }

    #[cfg(target_os = "linux")]
    match crate::amd::AmdBackend::init() {
        Ok(b) => backends.push(Box::new(b)),
        Err(e) => skipped.push(("amd", e)),
    }

    #[cfg(target_os = "linux")]
    match crate::intel::IntelBackend::init() {
        Ok(b) => backends.push(Box::new(b)),
        Err(e) => skipped.push(("intel", e)),
    }

    // wddm registers LAST among Windows backends (§3.7): the collector's first-wins PCI
    // dedupe lets NVML claim NVIDIA boards first; AMD/Intel adapters — and NVIDIA boards
    // on driverless/broken-NVML machines — fall through to wddm. Synthetic `wddm:` ids
    // never dedupe by design.
    #[cfg(all(feature = "wddm", target_os = "windows"))]
    match crate::wddm::WddmBackend::init() {
        Ok(b) => backends.push(Box::new(b)),
        Err(e) => skipped.push(("wddm", e)),
    }

    // Registry order per design §9: nvidia → amd → intel → (wddm) → apple.
    #[cfg(all(feature = "apple", target_os = "macos"))]
    match crate::apple::AppleBackend::init() {
        Ok(b) => backends.push(Box::new(b)),
        Err(e) => skipped.push(("apple", e)),
    }

    if backends.is_empty() {
        backends.push(Box::new(crate::mock::MockBackend::from_env()));
    }
    (backends, skipped)
}

/// One device [`discover_devices`] kept: which backend (index into the slice passed in)
/// serves it, its id, and its static facts.
pub struct Discovered {
    pub backend: usize,
    pub id: DeviceId,
    pub info: StaticInfo,
}

/// What [`discover_devices`] skipped, and why — the caller decides how to report it.
pub enum DiscoverySkip {
    /// An earlier backend already registered this physical device (same normalized PCI
    /// address): `(backend name, id, the backend that claimed it first)`.
    Duplicate(&'static str, DeviceId, &'static str),
    /// `static_info` failed: `(backend name, id, error)`. Never fatal, never a claim.
    NoInfo(&'static str, DeviceId, BackendError),
}

/// Device discovery with cross-backend dedupe — THE production loop (the collector calls
/// it; `tests/registry_dedupe.rs` drives it directly). Backends are walked in registry
/// order and the FIRST to register a physical device wins (nvidia → amd → intel → wddm →
/// apple: the richest source is canonical). A PCI key is claimed only once `static_info`
/// succeeds — a backend that cannot describe a board must not block a later one from
/// registering it. Ids [`crate::normalize_pci_id`] refuses to key (synthetic
/// `mock:`/`wddm:`/`apple:` shapes) are always kept: a double listing is visible and
/// honest, a wrong merge is not.
pub fn discover_devices(
    backends: &mut [Box<dyn GpuBackend>],
) -> (Vec<Discovered>, Vec<DiscoverySkip>) {
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    let mut seen_pci: std::collections::HashMap<String, &'static str> =
        std::collections::HashMap::new();
    for (bi, b) in backends.iter_mut().enumerate() {
        for id in b.devices() {
            let pci_key = crate::normalize_pci_id(&id.0);
            if let Some(first) = pci_key.as_deref().and_then(|k| seen_pci.get(k)) {
                skipped.push(DiscoverySkip::Duplicate(b.name(), id, first));
                continue;
            }
            match b.static_info(&id) {
                Ok(info) => {
                    if let Some(key) = pci_key {
                        seen_pci.insert(key, b.name());
                    }
                    kept.push(Discovered {
                        backend: bi,
                        id,
                        info,
                    });
                }
                Err(e) => skipped.push(DiscoverySkip::NoInfo(b.name(), id, e)),
            }
        }
    }
    (kept, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backend that serves nothing and names one board it could not open.
    struct OneUnopened;
    impl GpuBackend for OneUnopened {
        fn name(&self) -> &'static str {
            "nvidia"
        }
        fn devices(&mut self) -> Vec<DeviceId> {
            Vec::new()
        }
        fn static_info(&mut self, d: &DeviceId) -> Result<StaticInfo, BackendError> {
            Err(BackendError::DeviceNotFound(d.clone()))
        }
        fn refresh_dynamic(&mut self, d: &DeviceId) -> Result<DynamicSample, BackendError> {
            Err(BackendError::DeviceNotFound(d.clone()))
        }
        fn refresh_processes(&mut self, d: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
            Err(BackendError::DeviceNotFound(d.clone()))
        }
        fn unserved(&self) -> Vec<String> {
            vec!["NVIDIA GPU index 1 (of 2 NVML counts) could not be opened: Unknown Error".into()]
        }
    }

    /// A board an initialized backend could not open is a launch warning, and the GUI
    /// recognizes both warning shapes (and nothing else) from a child's stderr.
    #[test]
    fn unserved_devices_are_launch_warnings_the_gui_recognizes() {
        let backends: Vec<Box<dyn GpuBackend>> = vec![Box::new(OneUnopened)];
        let lines = unserved_warnings(&backends);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("gpuviewer: nvidia backend: NVIDIA GPU index 1"));
        assert!(is_launch_warning(&lines[0]));
        let failed = launch_warnings(&[("nvidia", BackendError::Unavailable("x".into()))]);
        assert!(is_launch_warning(&failed[0]), "{failed:?}");
        // The structured form formats to the very same lines, and absence is never one.
        let skipped = [
            ("nvidia", BackendError::Unavailable("x".into())),
            ("amd", BackendError::NoDevices("none".into())),
        ];
        let problems = unmonitored(&skipped, &backends);
        let lines: Vec<String> = problems.iter().map(Unmonitored::line).collect();
        assert_eq!(lines[0], failed[0]);
        assert_eq!(lines[1..], unserved_warnings(&backends)[..]);
        assert_eq!(problems.len(), 2, "NoDevices is absence, not a problem");
        assert!(problems[0].backend_failed && !problems[1].backend_failed);
        for other in [
            "gpuviewer: recording to /tmp/x.db",
            "gpuviewer: 0000:01:00.0 (wddm) duplicates a device already registered by nvidia; \
             skipping",
            "nvidia backend skipped: x",
            "",
        ] {
            assert!(!is_launch_warning(other), "{other}");
        }
    }
}
