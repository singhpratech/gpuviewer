//! gpuviewer-core — telemetry collection, data model, and event derivation.
//!
//! Architecture (see CLAUDE.md and docs/research/04-synthesis.md):
//! - [`backend::GpuBackend`]: nvtop's vendor-vtable split (static / dynamic / processes),
//!   per-field `Option<T>`, runtime-loaded vendor libs, failed init = skipped backend.
//! - [`backend::probe_backends`] / [`backend::all_backends`]: the explicit registry
//!   (nvidia → amd → intel → wddm → apple), with the reason every skipped backend failed.
//! - [`events::EventEngine`]: derives the narrated "story" events from raw samples —
//!   throttle onset/recovery, process attach/exit, power-limit changes and uncorrectable
//!   ECC errors as facts; VRAM pressure, idle gaps, suspected hangs, CPU spillover and a
//!   PCIe link stuck below its generation under load as hedged "likely" inferences. Every
//!   event carries its raw evidence.
//! - [`kmsg`]: NVIDIA Xid errors from the Linux kernel log, quoted verbatim.
//! - [`proc_meta`]: per-process CPU%, container identity, and command lines with
//!   secret-looking arguments redacted at capture.
//! - [`host::HostSampler`]: whole-host CPU/RAM, sampled once per tick beside the GPUs.
//! - [`mock::MockBackend`]: scripted simulation for CI/demos; the contract for real backends.
//!
//! Every metric is `Option<T>`: `None` means "this source cannot report it" — never zero.

// Every unsafe block states why it is sound (`// SAFETY:`), enforced here.
#![deny(clippy::undocumented_unsafe_blocks)]
// Edition 2021 lets an `unsafe fn` body skip `unsafe {}` blocks; every unsafe operation
// must sit in its own block with a SAFETY comment (docs/architecture.md "Unsafe").
#![deny(unsafe_op_in_unsafe_fn)]

pub mod absence;
#[cfg(target_os = "linux")]
pub mod amd;
// macOS Apple Silicon backend (design §4). OS-facing tiers are macOS-only, but the module
// also carries the pure IOReport/PerformanceStatistics parsing+maths layer, which must
// compile and run its fixture tests on every OS (design §10) — hence the extra `test`
// arm: non-test host builds never see this module, CI fixture tests always do (and so
// do the cargo-fuzz targets, built with `--cfg fuzzing`).
#[cfg(any(all(feature = "apple", target_os = "macos"), test, fuzzing))]
pub mod apple;
pub mod backend;
pub mod events;
pub mod host;
#[cfg(target_os = "linux")]
pub mod intel;
pub mod kmsg;
pub mod mock;
pub mod model;
#[cfg(all(feature = "nvidia", any(target_os = "linux", target_os = "windows")))]
pub mod nvidia;
pub mod options;
pub mod os_capture;
// Device names from the system's pci.ids, for Linux GPUs whose driver gives none.
#[cfg(target_os = "linux")]
pub mod pci_ids;
#[cfg(target_os = "linux")]
pub mod proc_meta;
// Ending a user-chosen process behind identity/ownership guards (TUI `K`, GUI actions).
// Every OS: the platform half is cfg-gated inside, an unsupported one says so.
pub mod proc_signal;
// The opt-in, same-user, redacted environment view (TUI process detail `e`, GUI record `e`).
pub mod proc_env;
// The vendor readings both front ends show (info panel, GUI chips), formatted once.
pub mod readings;
pub mod redact;
pub mod session;
pub mod text;
/// The NDJSON v1 stream decoded into the model types (the desktop GUI's reader).
pub mod wire;
// Deliberately no target_os fence (unlike the design §9 sketch): the module's
// counter-instance grammar and aggregation math are pure and their unit tests must run
// on every OS (design §10 — CI has no GPUs); everything that touches a Windows API is
// cfg(windows) inside.
#[cfg(feature = "wddm")]
pub mod wddm;

pub use backend::{
    all_backends, backends_with_problems, backends_with_warnings, discover_devices,
    is_launch_warning, launch_warnings, probe_backends, probe_backends_detailed, unmonitored,
    unserved_warnings, BackendError, Discovered, DiscoverySkip, GpuBackend, SkippedBackend,
    Unmonitored,
};
pub use events::{Confidence, Event, EventEngine, EventKind, Severity};
pub use host::HostSampler;
pub use model::{
    fmt_bytes, normalize_pci_id, now_ms, ClocksEventTime, DeviceId, DeviceLimits, DynamicSample,
    EngineUtil, HostSample, MigInstance, MigState, NvLinkState, ProcessKind, ProcessSample,
    RemappedRows, StaticInfo, ThrottleReasons, Vendor,
};
pub use options::{pcie_throughput_enabled, set_pcie_throughput};
#[cfg(target_os = "linux")]
pub use proc_meta::{container_of, parse_cgroup, CpuTracker};
pub use text::{
    make_printable, make_printable_opt, make_printable_text, printable, printable_text,
};

/// Fixed-seed randomized-input helpers for the parser fuzz tests in every module
/// (hand-rolled rather than proptest: keeps the dev-dependency set empty and the runs
/// reproducible — a failure prints the seed-derived input).
#[cfg(test)]
pub(crate) mod fuzz;

#[cfg(test)]
mod tests;
