//! macOS Apple Silicon **device-level** backend — `docs/design/cross-platform.md` §4.
//! Design verdict: **conditional GO** (§4.6) — and this module is built to that verdict.
//!
//! ## Tiers (design §4.1) — WWDC26 gate passed, private tiers live (addendum 2026-12-08)
//!
//! The design's riskiest dependency is a header-less private dylib (`libIOReport.dylib`)
//! with documented per-chip/per-major churn (the Electron cornerMask/Tahoe incident is the
//! precedent for how a silent private-API break reads as the product lying). The §4.6
//! re-check found no public replacement API and no lockdown in public reporting, so the
//! private tiers are switched on — see the design doc's 2026-12-08 addendum for what was
//! and was NOT verified (in short: CI's paravirt guest and, before release, the owner's
//! real Apple Silicon MacBook).
//!
//! - **Tier A (public Metal)** — `MTLCreateSystemDefaultDevice` → name /
//!   `hasUnifiedMemory` / `recommendedMaxWorkingSetSize` (`metal`). The floor: the only
//!   tier whose failure fails init.
//! - **Tier B (IOKit, undocumented-but-stable, no root)** — the IOAccelerator entry's
//!   `PerformanceStatistics` dictionary (`iokit`): util, Renderer/Tiler engines, GPU
//!   in-use unified memory.
//! - **Tier C (IOReport, private dylib via dlopen2 `Option<fn>`)** — GPU energy deltas →
//!   power, GPUPH residency → util fallback and DVFS-weighted clock (`ioreport`).
//! - **The pure parsing + maths layer** ([`parse`]) — every decision the FFI layers feed
//!   (key mapping, unit decoding, die merging, residency maths, tier combination) lives
//!   here and is fixture-tested on every OS (`tests/fixtures/ioreport/`); the FFI modules
//!   are extractors only.
//!
//! Any missing dylib, symbol, service, key or channel lands as a per-field `None` — never
//! an init failure, an error, or a fabricated number. The one-off CI probe
//! (`examples/macos_probe.rs`, manual `macos-probe` job) and the macOS-only test
//! `apple_backend_real_readings_are_honest` (every CI run; prints what it read) are the
//! ground-truth sources (design §4.5).
//!
//! ## Honesty contract specifics (design §4.2–§4.4)
//!
//! - **Per-process GPU attribution is OS-prohibited for third parties** (re-verified
//!   June 2026: `powermetrics --show-process-gpu` requires root; Activity Monitor's
//!   "% GPU" uses private plumbing with no public equivalent). `refresh_processes`
//!   returns an empty list and [`PROCESS_HINT`] tells the user it is the OS's doing —
//!   the UI must read "the OS forbids this", never render an empty pane pretending
//!   completeness.
//! - `mem_total_bytes` is Metal's `recommendedMaxWorkingSetSize` — a **unified-memory
//!   working-set budget**, not discrete VRAM (Apple publishes no total-VRAM figure and
//!   unified memory has none). [`tier_a_source_caveat`] is the mandatory label, wired
//!   into `StaticInfo::source_caveat` so the TUI/report render it next to the number.
//! - temp / fan / mem-clock / encoder / decoder stay `None` (no public source; SMC keys
//!   are private with per-chip churn — macmon's M4-temps-wrong-class bugs upstream).
//!   Throttle is unobservable here → `None` (§5.4), never an asserted all-false.
//! - Whenever Tier B or C answers on this machine, [`source_caveat`] joins
//!   [`SOURCE_CAVEAT`] (private interfaces, may break), the memory-used label ("in-use
//!   unified memory, not VRAM") and [`UNVERIFIED_NOTE`] onto the Tier-A caveat.
//! - Per-process energy is never derived: Tier C power is device-level only.
//!
//! Prior art: macmon (MIT) — the actively-maintained 2026 proof that the sudoless
//! three-tier stack works on current macOS; its `sources.rs` is the model for the IOReport
//! channel taxonomy, unit labels, and residency maths mirrored in [`parse`].

use crate::model::DeviceId;

/// `StaticInfo::process_hint` for every Apple device. Load-bearing copy (design §4.2):
/// macOS users must read "the OS forbids this", not "this app is worse here".
pub const PROCESS_HINT: &str = "per-process GPU data is not available on macOS: the OS \
     does not expose it to third-party apps (powermetrics requires root; Activity Monitor \
     uses private plumbing) — device-level metrics only";

/// Mandatory caveat for every Tier B/C metric (design §4.3): joined onto
/// [`tier_a_source_caveat`]'s wording by [`source_caveat`] whenever either tier answers.
/// Non-negotiable: a silent private-API break must read as a labeled risk, not a lie.
pub const SOURCE_CAVEAT: &str = "read via undocumented macOS interfaces (IOKit \
     PerformanceStatistics / IOReport); may break on macOS updates";

/// Mandatory label for `mem_total_bytes` on Apple devices (design §4.1 Tier A): the value
/// is a budget, not a capacity — presenting it as "total VRAM" would be fabrication.
/// Wired into `StaticInfo::source_caveat` via [`tier_a_source_caveat`].
pub const MEM_TOTAL_CAVEAT: &str = "memory total is a unified-memory working-set budget \
     (Metal recommendedMaxWorkingSetSize) — Apple publishes no total-VRAM figure and \
     unified memory has none";

/// The Tier-A `StaticInfo::source_caveat` for an Apple device, worded per the hardware's
/// own `hasUnifiedMemory` answer (design §4.1): the "unified memory has none" clause is
/// only honest when the device did not answer `false` (Intel-era discrete parts, some
/// paravirt guests) — the wording must follow the hardware's answer, not our assumption
/// about it. Pure, so it unit-tests on every OS.
pub fn tier_a_source_caveat(has_unified_memory: Option<bool>) -> &'static str {
    match has_unified_memory {
        // The device explicitly says its memory is NOT unified: the budget label stands,
        // the unified-memory rationale does not.
        Some(false) => {
            "memory total is a Metal working-set budget (recommendedMaxWorkingSetSize), \
             not a measured VRAM capacity"
        }
        // true, or unanswered on an Apple Silicon part (where unified memory is the
        // architecture): the full label.
        _ => MEM_TOTAL_CAVEAT,
    }
}

/// Mandatory label for `mem_used_bytes` once Tier B is live (design §4.1 Tier B): the
/// value is the GPU's in-use share of system (unified) memory, never VRAM.
pub const MEM_USED_CAVEAT_UNIFIED: &str = "memory used is the GPU's in-use unified memory \
     (IOAccelerator \"In use system memory\"), not VRAM";

/// [`MEM_USED_CAVEAT_UNIFIED`]'s wording for a device that answered `hasUnifiedMemory`
/// = false: still system memory, still not VRAM, but no unified-memory claim.
pub const MEM_USED_CAVEAT_SYSTEM: &str = "memory used is the GPU's in-use system memory \
     (IOAccelerator \"In use system memory\"), not VRAM";

/// Honesty label for every Tier B/C reading until the readings have been checked against
/// a real Apple Silicon Mac (design addendum 2026-12-08): CI's paravirt guest proves the
/// plumbing does not crash, not that the numbers are right. Remove — in one place — when
/// the owner confirms on hardware; `gpuviewer doctor` carries the matching wording.
pub const UNVERIFIED_NOTE: &str = "not yet verified on real Apple Silicon hardware";

/// The full `StaticInfo::source_caveat` for an Apple device: the Tier A budget label,
/// plus — the moment either private tier is live on this machine — [`SOURCE_CAVEAT`],
/// the memory-used label (Tier B), and [`UNVERIFIED_NOTE`]. Pure, so the wording is
/// unit-tested on every OS.
pub fn source_caveat(
    has_unified_memory: Option<bool>,
    tier_b_live: bool,
    tier_c_live: bool,
) -> String {
    let mut s = tier_a_source_caveat(has_unified_memory).to_string();
    if tier_b_live || tier_c_live {
        s.push_str("; ");
        s.push_str(SOURCE_CAVEAT);
        if tier_b_live {
            s.push_str("; ");
            s.push_str(if has_unified_memory == Some(false) {
                MEM_USED_CAVEAT_SYSTEM
            } else {
                MEM_USED_CAVEAT_UNIFIED
            });
        }
        s.push_str("; ");
        s.push_str(UNVERIFIED_NOTE);
    }
    s
}

/// Stable history identity from the Metal device name: `"Apple M2 Max"` → `apple:m2-max`.
///
/// WHY the name and not Metal's `registryID`: the registryID is per-boot, useless as
/// history identity. The chip name is stable across reboots, and Apple Silicon machines
/// have exactly one GPU, so it cannot collide with itself. The `apple:` prefix is a
/// non-PCI key shape that the collector's `normalize_pci_id` dedupe correctly refuses to
/// merge (design §4.2).
pub fn device_id_for(metal_name: &str) -> DeviceId {
    let mut slug = String::new();
    for c in metal_name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    // Drop the redundant vendor word ("Apple M2 Max" → "m2-max"); `apple:` already says it.
    let slug = slug.strip_prefix("apple-").unwrap_or(slug);
    let slug = if slug.is_empty() { "unknown" } else { slug };
    DeviceId(format!("apple:{slug}"))
}

pub mod parse;

/// `doctor --capture` on macOS: the fixture files this Mac's interfaces answer with
/// ([`crate::os_capture`]). Writers pure (every OS); extraction macOS-only.
pub mod capture;

/// Tier A — public Metal static info, the floor that always renders (design §4.1).
#[cfg(all(feature = "apple", target_os = "macos"))]
mod metal;

/// Small CoreFoundation helpers shared by the Tier B and Tier C plumbing. Every function
/// is NULL- and type-checked: a private interface that hands back the wrong CF type after
/// a macOS update must read as absence, never as a misinterpreted pointer.
#[cfg(all(feature = "apple", target_os = "macos"))]
mod cf;

/// Tier B — IOKit (a public OS framework; hand-rolled `#[link(name = "IOKit", kind =
/// "framework")]` externs are fine under the no-vendor-SDK rule). Two reads:
///
/// - the IOAccelerator service's `PerformanceStatistics` dictionary, per tick
///   (`IOServiceMatching("IOAccelerator")` → `IOServiceGetMatchingServices` → the entry's
///   `PerformanceStatistics` property → [`super::parse::perf_stats_from_pairs`]);
/// - the pmgr `voltage-states9` DVFS table, once at init, for Tier C's clock maths.
///
/// WHY `IORegistryEntryCreateCFProperty` (one key) rather than the design's
/// `IORegistryEntryCreateCFProperties` (every key): same registry snapshot semantics, but
/// the accelerator node also carries large properties (`IOReportLegend`, …) that a
/// per-tick full copy would serialize for nothing. Both are public, documented IOKit.
#[cfg(all(feature = "apple", target_os = "macos"))]
mod iokit;

/// Tier C — IOReport, a header-less PRIVATE dylib: loaded through dlopen2 with every
/// symbol an `Option<fn>` (never a hard link), so a missing symbol degrades the metrics
/// that need it to `None` and never fails backend init.
///
/// Prior art and prototypes: macmon (MIT, github.com/vladkens/macmon) `src/sources.rs` —
/// the symbol inventory, the subscribe → `IOReportCreateSamples` ×2 →
/// `IOReportCreateSamplesDelta` flow, the `Energy Model` / `GPU Stats` channel taxonomy,
/// and the GPUPH residency + `voltage-states9` frequency pairing all mirror it. Where
/// this file differs: macmon sleeps between two samples inside one call; here the
/// previous tick's sample is kept and the delta spans the collector's own interval (no
/// sleep on the tick path), so the first tick after start is `None` by construction.
///
/// Channels are found by enumeration + [`super::parse::is_gpu_energy_channel`] /
/// [`super::parse::is_gpu_perf_states_channel`] name matching — never by index — and the
/// energy unit comes from each channel's own label, per sample.
#[cfg(all(feature = "apple", target_os = "macos"))]
mod ioreport;

#[cfg(all(feature = "apple", target_os = "macos"))]
mod backend_impl;

#[cfg(all(feature = "apple", target_os = "macos"))]
pub use backend_impl::AppleBackend;

#[cfg(test)]
mod tests;

/// Break-it: fixed-seed randomized inputs over the pure IOReport / PerformanceStatistics
/// layer. Invariants: never panic; utilizations are `None` or finite 0..=100; byte
/// counts never saturate into a fabricated u64::MAX.
#[cfg(test)]
mod fuzz;
