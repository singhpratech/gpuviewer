//! `gpuviewer doctor --capture` off Linux: what this OS's GPU interfaces answered, in the
//! committed fixture formats, so a hardware report from a Mac or a Windows machine can
//! become a test fixture the way a Linux sysfs capture does (grading cycle 3, row 8).
//!
//! - **macOS** (`apple::capture`): the IOReport channel inventory as `channel|…` lines
//!   (the format `examples/macos_probe.rs` prints and `apple::parse::parse_channels`
//!   reads), the IOAccelerator `PerformanceStatistics` dictionary as `stat|…` lines, and
//!   the pmgr `voltage-states9` DVFS blob as hex — exactly the three fixture kinds under
//!   `crates/core/tests/fixtures/ioreport/`.
//! - **Windows** (`wddm::capture`): the DXGI adapter list with each adapter's D3DKMT
//!   performance answer, and one PDH collection of the five GPU counter streams as
//!   `pdh|<counter>|<instance>|<cstatus>|<value>` lines (raw instance names, including
//!   the ones the parser refuses) — readable back into a `PdhSnapshot`.
//!
//! On Linux this is empty: the AMD/Intel backends read files, and the tui copies that
//! file tree instead. NVML (Linux and Windows) has no capture: its answers are already
//! in `doctor`'s per-metric "why" lines, and there is no NVML fixture format to replay.
//!
//! Privacy: nothing here names a user. Channel names, statistics keys, adapter names and
//! counter values describe the hardware; PDH instance names carry pids, which the
//! Windows writer renumbers from 1000 like the Linux capture does.

/// One file of an OS capture: a path relative to the capture directory and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureFile {
    pub path: String,
    pub contents: String,
}

/// What this OS's GPU interfaces answered, as fixture files. Empty on Linux and on any
/// build without the OS's backend feature.
pub fn files() -> Vec<CaptureFile> {
    live()
}

#[cfg(all(feature = "apple", target_os = "macos"))]
fn live() -> Vec<CaptureFile> {
    crate::apple::capture::live_files()
}

#[cfg(all(feature = "wddm", target_os = "windows"))]
fn live() -> Vec<CaptureFile> {
    crate::wddm::capture::live_files()
}

#[cfg(not(any(
    all(feature = "apple", target_os = "macos"),
    all(feature = "wddm", target_os = "windows")
)))]
fn live() -> Vec<CaptureFile> {
    Vec::new()
}

/// The name of what [`files`] reads on this OS, for the capture's MANIFEST and summary.
pub fn source_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "IOReport channels, IOAccelerator PerformanceStatistics, pmgr voltage-states9"
    } else if cfg!(target_os = "windows") {
        "DXGI adapters with their D3DKMT performance data, PDH GPU counters"
    } else {
        "nothing (this OS's GPU data is captured as a file tree)"
    }
}
