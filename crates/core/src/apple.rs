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

pub mod parse {
    //! Pure decode/maths for Tiers B and C — zero OS calls, so this layer compiles and
    //! runs its fixture suite on every OS (design §10; CI has no Macs with real SoC
    //! telemetry either way). Matching rules, unit labels, and residency maths mirror
    //! macmon's `sources.rs` (MIT) — cited per the design's prior-art requirement.
    //!
    //! Everything here is written to the same defensive rule as the AMD `gpu_metrics`
    //! decoders: an input that is absent, malformed, or of an unrecognized shape decodes
    //! to `None`/empty — never a guess, never a panic. A macOS update that breaks the
    //! private interfaces must degrade to absent fields, not wrong ones.

    /// Upper bound on any CoreFoundation collection the FFI layer copies out. The real
    /// dictionaries/arrays hold tens to low thousands of entries; a garbage count must
    /// not become a huge allocation.
    pub const MAX_CF_ITEMS: usize = 65_536;

    /// The buffer length for copying out a CF collection that reports `count` entries —
    /// EXACTLY `count`, or `None` (refuse the collection; it reads as absent) when the
    /// count is negative or above [`MAX_CF_ITEMS`].
    ///
    /// WHY refuse rather than clamp: `CFDictionaryGetKeysAndValues` writes the
    /// dictionary's REAL count of entries into the caller's buffers. Clamping the count
    /// and sizing the buffers from the clamp let a dictionary above the bound write past
    /// the end of both — heap corruption from one oversized (or corrupted) IOKit reply.
    pub fn cf_copy_len(count: isize) -> Option<usize> {
        usize::try_from(count).ok().filter(|&n| n <= MAX_CF_ITEMS)
    }

    /// One IOReport channel descriptor, as enumerated at runtime (and as serialized in
    /// the `tests/fixtures/ioreport/` files and by `examples/macos_probe.rs` — the two
    /// must stay line-compatible so probe output can be committed verbatim as fixtures).
    ///
    /// Line form: `channel|<group>|<subgroup>|<name>|<unit>` (empty fields allowed; `|`
    /// has never been observed inside a channel/group name — see the fixtures README).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ChannelDesc {
        pub group: String,
        pub subgroup: String,
        pub channel: String,
        pub unit: String,
    }

    impl ChannelDesc {
        pub fn to_line(&self) -> String {
            format!(
                "channel|{}|{}|{}|{}",
                self.group, self.subgroup, self.channel, self.unit
            )
        }

        pub fn from_line(line: &str) -> Option<Self> {
            let rest = line.trim().strip_prefix("channel|")?;
            let mut parts = rest.splitn(4, '|');
            let group = parts.next()?.to_string();
            let subgroup = parts.next()?.to_string();
            let channel = parts.next()?.to_string();
            let unit = parts.next()?.to_string();
            Some(Self {
                group,
                subgroup,
                channel,
                unit,
            })
        }
    }

    /// Parse every `channel|…` line of a fixture/probe dump; other lines (comments,
    /// blanks, `state|…` residency lines) are skipped, so mixed files are fine.
    pub fn parse_channels(text: &str) -> Vec<ChannelDesc> {
        text.lines().filter_map(ChannelDesc::from_line).collect()
    }

    /// Parse `state|<name>|<delta_ticks>` residency lines (the GPUPH fixture form).
    pub fn parse_states(text: &str) -> Vec<(String, u64)> {
        text.lines()
            .filter_map(|l| {
                let rest = l.trim().strip_prefix("state|")?;
                let (name, ticks) = rest.split_once('|')?;
                Some((name.to_string(), ticks.trim().parse().ok()?))
            })
            .collect()
    }

    /// Decode a whitespace/comment-tolerant hex dump (the `voltage-states9-*.hex`
    /// fixture form) into bytes. Malformed input → `None`, never a partial decode.
    pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
        let mut digits = String::new();
        for line in text.lines() {
            let data = line.split('#').next().unwrap_or("");
            digits.extend(data.chars().filter(|c| !c.is_whitespace()));
        }
        if !digits.len().is_multiple_of(2) || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        (0..digits.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
            .collect()
    }

    /// Is this the SoC GPU energy channel? Group is exact (`Energy Model` is stable
    /// across every chip macmon supports); the channel name uses *contains*-matching
    /// because Ultra dies prefix it (`DIE_0_GPU Energy`) and per-chip renames are the
    /// documented failure mode — never match by index (design §4.1 Tier C).
    pub fn is_gpu_energy_channel(c: &ChannelDesc) -> bool {
        c.group == "Energy Model" && c.channel.contains("GPU Energy")
    }

    /// Is this the GPU performance-state residency channel (`GPUPH`)? Group/subgroup are
    /// exact per observed inventories; the channel name uses contains-matching for the
    /// same Ultra `DIE_N_` prefix reason as the energy channel.
    pub fn is_gpu_perf_states_channel(c: &ChannelDesc) -> bool {
        c.group == "GPU Stats"
            && c.subgroup == "GPU Performance States"
            && c.channel.contains("GPUPH")
    }

    /// Energy unit as reported by `IOReportChannelGetUnitLabel`. mJ, µJ and nJ have all
    /// been observed across chips/macOS releases (design §4.1) — the unit must come from
    /// the channel itself, per sample, never be assumed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum EnergyUnit {
        Millijoules,
        Microjoules,
        Nanojoules,
    }

    /// Decode a unit label. Unknown labels → `None`: refusing to compute beats guessing
    /// (a mis-assumed unit is a silent 1000× lie — exactly the trust-thesis violation
    /// the AMD `gpu_metrics` per-version decoders exist to prevent).
    pub fn energy_unit(label: &str) -> Option<EnergyUnit> {
        match label.trim() {
            "mJ" => Some(EnergyUnit::Millijoules),
            "uJ" | "µJ" => Some(EnergyUnit::Microjoules),
            "nJ" => Some(EnergyUnit::Nanojoules),
            _ => None,
        }
    }

    /// Power from an interval energy delta (`IOReportCreateSamplesDelta` output — already
    /// a delta, not a cumulative counter): mW = mJ/s. The result is the design's labeled
    /// "SoC rail approximation", not a measured board-power.
    pub fn power_mw_from_energy(delta_energy: u64, unit: EnergyUnit, dt_ms: u64) -> Option<u32> {
        if dt_ms == 0 {
            return None; // a zero-length interval has no rate, and 0 mW would be a lie
        }
        let to_mj = match unit {
            EnergyUnit::Millijoules => 1.0,
            EnergyUnit::Microjoules => 1e-3,
            EnergyUnit::Nanojoules => 1e-6,
        };
        let mw = delta_energy as f64 * to_mj * 1000.0 / dt_ms as f64;
        if !mw.is_finite() || mw < 0.0 {
            return None;
        }
        Some(mw.round().min(f64::from(u32::MAX)) as u32)
    }

    /// Idle-state predicate for GPUPH residency entries. Mirrors macmon's `calc_freq`
    /// offset rule: `OFF`, `DOWN` (seen on M2/M3 Max-class parts) and the `IDLE`-prefixed
    /// states are idle; every other (`P1`…`Pn`) state counts as active. Unknown future
    /// names default to *active* — over-counting idleness would fabricate an "idle GPU"
    /// narration, the worse failure for the event engine (and a stray active state makes
    /// [`weighted_freq_mhz`]'s count check refuse rather than mis-pair).
    pub fn is_idle_state(name: &str) -> bool {
        let n = name.trim();
        n.eq_ignore_ascii_case("off")
            || n.eq_ignore_ascii_case("down")
            || n.to_ascii_uppercase().starts_with("IDLE")
    }

    /// Fold the GPUPH residencies of several dies (Ultra parts expose `DIE_0_GPUPH`,
    /// `DIE_1_GPUPH`) into one per-state list by summing ticks index-wise. Every channel
    /// must carry the SAME state names in the same order — a mismatch means the dies are
    /// not comparable and summing would pair a P3 with a P5, so the answer is `None`.
    /// One channel passes through unchanged; zero channels is `None` (nothing observed).
    pub fn merge_residencies(channels: &[Vec<(String, u64)>]) -> Option<Vec<(String, u64)>> {
        let (first, rest) = channels.split_first()?;
        let mut merged = first.clone();
        for ch in rest {
            if ch.len() != merged.len() || ch.iter().zip(&merged).any(|(a, b)| a.0 != b.0) {
                return None;
            }
            for (m, c) in merged.iter_mut().zip(ch) {
                m.1 = m.1.checked_add(c.1)?;
            }
        }
        Some(merged)
    }

    /// One raw IOReport GPU energy reading: the channel's own unit label and the interval
    /// delta `IOReportSimpleGetIntegerValue` returned for it (signed in the C prototype).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct EnergyReading {
        pub unit: String,
        pub delta: i64,
    }

    /// GPU power over one interval from every matched GPU energy channel (one per die).
    /// All-or-nothing: an unknown unit or a negative delta on ANY die makes the whole
    /// reading `None` — a partial sum would silently understate an Ultra's GPU by half.
    pub fn gpu_power_mw(readings: &[EnergyReading], dt_ms: u64) -> Option<u32> {
        if readings.is_empty() {
            return None; // no GPU energy channel: unobserved, not 0 W
        }
        let mut total: u64 = 0;
        for r in readings {
            let unit = energy_unit(&r.unit)?;
            let delta = u64::try_from(r.delta).ok()?;
            total = total.checked_add(power_mw_from_energy(delta, unit, dt_ms)?.into())?;
        }
        Some(total.min(u64::from(u32::MAX)) as u32)
    }

    /// Raw GPUPH residencies as IOReport hands them over (signed ticks) → the unsigned
    /// form the maths uses. Any negative tick count is a broken interface → `None`.
    pub fn residencies_from_raw(raw: &[(String, i64)]) -> Option<Vec<(String, u64)>> {
        raw.iter()
            .map(|(n, t)| Some((n.clone(), u64::try_from(*t).ok()?)))
            .collect()
    }

    /// What Tier C produced for one interval. Every field independently optional.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct TierCReading {
        /// Summed GPU energy-model power — the design's labeled SoC-rail approximation.
        pub power_mw: Option<u32>,
        /// GPUPH active/total residency: the Tier B utilization fallback.
        pub residency_util_pct: Option<f32>,
        /// Residency-weighted DVFS clock (needs the pmgr `voltage-states9` table).
        pub freq_mhz: Option<u32>,
    }

    /// The whole Tier C computation from already-extracted raw channel data, so the FFI
    /// layer is a pure extractor and every decision below is fixture-testable on any OS.
    /// `gpuph` holds one raw residency list per matched die; `dvfs_mhz` is the decoded
    /// `voltage-states9` table (empty when unreadable → no clock, util still computed).
    pub fn tier_c_reading(
        energy: &[EnergyReading],
        gpuph: &[Vec<(String, i64)>],
        dvfs_mhz: &[u32],
        dt_ms: u64,
    ) -> TierCReading {
        let residencies: Option<Vec<Vec<(String, u64)>>> =
            gpuph.iter().map(|r| residencies_from_raw(r)).collect();
        let merged = residencies.and_then(|r| merge_residencies(&r));
        TierCReading {
            power_mw: gpu_power_mw(energy, dt_ms),
            residency_util_pct: merged.as_deref().and_then(util_pct_from_residency),
            freq_mhz: merged
                .as_deref()
                .and_then(|m| weighted_freq_mhz(m, dvfs_mhz)),
        }
    }

    /// Duty-cycle-like utilization from one channel's interval residencies: active/total.
    /// `None` when the interval carries no ticks at all (a blind spot, not 0% — the event
    /// engine treats those differently on purpose).
    pub fn util_pct_from_residency(states: &[(String, u64)]) -> Option<f32> {
        let total: u128 = states.iter().map(|(_, t)| u128::from(*t)).sum();
        if total == 0 {
            return None;
        }
        let active: u128 = states
            .iter()
            .filter(|(n, _)| !is_idle_state(n))
            .map(|(_, t)| u128::from(*t))
            .sum();
        Some((active as f64 / total as f64 * 100.0) as f32)
    }

    /// Residency-weighted DVFS frequency for one channel. The active states (in channel
    /// order) pair index-wise with the DVFS table (ascending, zero rows dropped) — the
    /// pairing macmon uses. A count mismatch returns `None`: pairing by guesswork would
    /// produce a confidently-wrong clock, and per-chip fixtures exist precisely to pin
    /// when an OS/chip changes the state inventory.
    pub fn weighted_freq_mhz(states: &[(String, u64)], dvfs_mhz: &[u32]) -> Option<u32> {
        let active: Vec<u64> = states
            .iter()
            .filter(|(n, _)| !is_idle_state(n))
            .map(|(_, t)| *t)
            .collect();
        if active.is_empty() || active.len() != dvfs_mhz.len() {
            return None;
        }
        let ticks: u128 = active.iter().map(|t| u128::from(*t)).sum();
        if ticks == 0 {
            // No ticks anywhere (idle states included) is a blind interval, not a clock.
            let any: u128 = states.iter().map(|(_, t)| u128::from(*t)).sum();
            if any == 0 {
                return None;
            }
            // The whole interval was spent off/idle: 0 MHz is a measurement, not absence.
            return Some(0);
        }
        let weighted: u128 = active
            .iter()
            .zip(dvfs_mhz)
            .map(|(t, f)| u128::from(*t) * u128::from(*f))
            .sum();
        u32::try_from((weighted + ticks / 2) / ticks).ok()
    }

    /// Decode the IOKit pmgr `voltage-states9` blob (the GPU DVFS table): little-endian
    /// `(u32 frequency, u32 voltage)` rows. Returns frequencies in MHz, ascending as
    /// stored, with zero rows dropped (every observed chip leads with an all-zero "off"
    /// row that has no DVFS meaning).
    pub fn parse_voltage_states(raw: &[u8]) -> Vec<u32> {
        raw.as_chunks::<8>()
            .0
            .iter()
            .filter_map(|row| {
                let freq_raw = u32::from_le_bytes([row[0], row[1], row[2], row[3]]);
                // row[4..8] is the voltage column — irrelevant to clock reporting.
                if freq_raw == 0 {
                    return None;
                }
                Some(normalize_mhz(freq_raw))
            })
            .collect()
    }

    /// Frequency-unit normalization. WHY: the blob's unit has churned per chip family
    /// (M1-era firmware stores Hz — macmon divides by 1e6; kHz has been observed too),
    /// the same per-version units trap as AMD `gpu_metrics` (C vs centi-C, W vs mW).
    /// Plausible Apple-GPU clocks are ~100..10_000 MHz, so the Hz/kHz/MHz ranges cannot
    /// overlap and the magnitude itself is the discriminator; per-chip fixtures pin it.
    fn normalize_mhz(raw: u32) -> u32 {
        if raw >= 10_000_000 {
            raw / 1_000_000 // Hz
        } else if raw >= 10_000 {
            raw / 1000 // kHz
        } else {
            raw // already MHz
        }
    }

    /// Tier B: the metrics gpuviewer reads from the AGXAccelerator service's
    /// `PerformanceStatistics` dictionary. Every field independently optional — key
    /// inventories differ across chips and macOS releases, and Intel-era keys
    /// (`Temperature(C)` …) must never be assumed present (design §4.1 Tier B).
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct PerfStats {
        /// `Device Utilization %` — duty-cycle-like; same honesty label as NVML's.
        pub device_util_pct: Option<f32>,
        /// `Renderer Utilization %` — UI detail row.
        pub renderer_util_pct: Option<f32>,
        /// `Tiler Utilization %` — UI detail row.
        pub tiler_util_pct: Option<f32>,
        /// `In use system memory` — GPU-mapped system RAM (unified memory), NOT VRAM.
        pub in_use_system_memory_bytes: Option<u64>,
        /// `Alloc system memory` — the driver's allocation figure, a different quantity
        /// from in-use (and not reliably larger: the 2026-08-09 CI capture read Alloc
        /// 28 MB under In use 35 MB). Kept separate so nobody can report it as usage;
        /// which of the two tracks the OOM-relevant budget is an open release-checklist
        /// item. There is no `DynamicSample` field for it, so today it reaches
        /// only the macOS CI ground-truth log and fixtures (a model field is a §5.4-style
        /// NDJSON-trio change, out of this backend's scope).
        pub alloc_system_memory_bytes: Option<u64>,
    }

    impl PerfStats {
        /// The Tier B engine split for `DynamicSample::engines`: `Renderer` / `Tiler`, in
        /// that order, each only when its own key read cleanly. Unlike Intel's summed
        /// fdinfo engines, these are two independent readings, so one missing key does
        /// not make the other a partial lie. Neither present → `None` (no per-engine
        /// view), never an empty list.
        pub fn engines(&self) -> Option<Vec<crate::model::EngineUtil>> {
            let v: Vec<crate::model::EngineUtil> = [
                ("Renderer", self.renderer_util_pct),
                ("Tiler", self.tiler_util_pct),
            ]
            .into_iter()
            .filter_map(|(name, pct)| {
                Some(crate::model::EngineUtil {
                    name: name.to_string(),
                    pct: pct?,
                })
            })
            .collect();
            (!v.is_empty()).then_some(v)
        }
    }

    /// Parse `stat|<key>|<value>` lines — the PerformanceStatistics fixture form, also
    /// what the macOS CI test prints so its log can be committed verbatim as a fixture.
    /// Comments, blanks, and lines whose value is not a number are skipped.
    pub fn parse_perf_stat_lines(text: &str) -> Vec<(String, f64)> {
        text.lines()
            .filter_map(|l| {
                let rest = l.trim().strip_prefix("stat|")?;
                let (key, v) = rest.rsplit_once('|')?;
                Some((key.to_string(), v.trim().parse().ok()?))
            })
            .collect()
    }

    /// Map raw `PerformanceStatistics` key/value pairs to [`PerfStats`]. Keys are matched
    /// exactly; unknown keys are ignored by construction (open set). Negative,
    /// non-finite, or (for percentages) over-100 values are garbage readings → `None`,
    /// never clamped to a fake 0 or 100.
    pub fn perf_stats_from_pairs(pairs: &[(String, f64)]) -> PerfStats {
        fn util(v: f64) -> Option<f32> {
            (v.is_finite() && (0.0..=100.0).contains(&v)).then_some(v as f32)
        }
        fn bytes(v: f64) -> Option<u64> {
            // `as u64` saturates: 1e30 would read back as u64::MAX bytes, a confident
            // 16 EiB. Anything at or past 2^64 is garbage, not a reading.
            (v.is_finite() && v >= 0.0 && v < u64::MAX as f64).then_some(v as u64)
        }
        let mut out = PerfStats::default();
        for (key, v) in pairs {
            match key.as_str() {
                // NB: "Device Utilization at cur p-state" is a real key on some chips
                // and deliberately does NOT match — it answers a different question.
                "Device Utilization %" => out.device_util_pct = util(*v),
                "Renderer Utilization %" => out.renderer_util_pct = util(*v),
                "Tiler Utilization %" => out.tiler_util_pct = util(*v),
                // "In use system memory (driver)" is a different, driver-side figure
                // (0 on the CI guest) — exact matching keeps it out.
                "In use system memory" => out.in_use_system_memory_bytes = bytes(*v),
                // Allocation, not in-use — kept in its own field so reporting it as
                // usage (an overstatement) is impossible by construction.
                "Alloc system memory" => out.alloc_system_memory_bytes = bytes(*v),
                _ => {}
            }
        }
        out
    }

    /// The per-tick values the backend publishes, after combining the tiers.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Combined {
        pub util_pct: Option<f32>,
        pub engines: Option<Vec<crate::model::EngineUtil>>,
        pub mem_used_bytes: Option<u64>,
        pub power_mw: Option<u32>,
        pub sm_clock_mhz: Option<u32>,
    }

    /// Design §4.2's per-metric source table, as a pure function: util = Tier B
    /// `Device Utilization %`, falling back to Tier C GPUPH residency; engines and memory
    /// = Tier B only; power and clock = Tier C only. Absent tiers pass `None`/default.
    pub fn combine(b: Option<&PerfStats>, c: Option<&TierCReading>) -> Combined {
        let c = c.cloned().unwrap_or_default();
        Combined {
            util_pct: b
                .and_then(|b| b.device_util_pct)
                .or(c.residency_util_pct)
                .filter(|u| (0.0..=100.0).contains(u)),
            engines: b.and_then(PerfStats::engines),
            mem_used_bytes: b.and_then(|b| b.in_use_system_memory_bytes),
            power_mw: c.power_mw,
            sm_clock_mhz: c.freq_mhz,
        }
    }

    /// Why each tier-sourced reading of `t` is absent this tick, from what the tiers
    /// actually did (absence.rs observed causes) — so the UI names the tier that did not
    /// answer instead of claiming a tier is "off" when it is live. `b`: Tier B's reply
    /// this tick; `c_open`: whether Tier C (IOReport) opened at init; `c`: its reading
    /// this tick. Returns `(sample field, cause code)` pairs, only for absent readings.
    pub fn absence_causes(
        b: Option<&PerfStats>,
        c_open: bool,
        c: Option<&TierCReading>,
        t: &Combined,
    ) -> Vec<(&'static str, &'static str)> {
        use crate::absence::cause;
        let mut out = Vec::new();
        // Tier B sources util (primary), memory and the engine split.
        let tier_b = if b.is_none() {
            cause::TIER_B_SILENT
        } else {
            cause::KEY_ABSENT
        };
        if t.util_pct.is_none() {
            out.push(("util_pct", tier_b));
        }
        if t.mem_used_bytes.is_none() {
            out.push(("mem_used_bytes", tier_b));
        }
        if t.engines.is_none() {
            out.push(("engines", tier_b));
        }
        // Tier C alone sources power and clock.
        let tier_c = if !c_open {
            cause::TIER_C_OFF
        } else if c.is_none() {
            cause::TIER_C_NO_READING
        } else {
            cause::KEY_ABSENT
        };
        if t.power_mw.is_none() {
            out.push(("power_mw", tier_c));
        }
        if t.sm_clock_mhz.is_none() {
            out.push(("sm_clock_mhz", tier_c));
        }
        out
    }
}

/// Tier A — public Metal static info, the floor that always renders (design §4.1).
#[cfg(all(feature = "apple", target_os = "macos"))]
mod metal {
    use objc2::runtime::NSObjectProtocol;
    use objc2::sel;
    use objc2_metal::MTLDevice as _;

    pub(super) struct MetalInfo {
        pub name: Option<String>,
        pub has_unified_memory: Option<bool>,
        pub working_set_bytes: Option<u64>,
    }

    /// Probe the default Metal device. Every selector is verified with
    /// `respondsToSelector:` before it is called: on GitHub's paravirt runners a missing
    /// selector raises `NSInvalidArgumentException` instead of returning an error
    /// (Godot #101773), and `MTLDevice` methods must not be assumed total — an
    /// unanswered selector is a `None` field, never a crash (design §4.3).
    ///
    /// WHY guards instead of objc2's `exception`-feature `catch`: that feature pulls
    /// `objc2-exception-helper`, which compiles an Objective-C shim at build time —
    /// rejected under the all-Rust dependency rule, and its host-cc build breaks the
    /// Linux-host `cargo check --target aarch64-apple-darwin` gate (decision recorded in
    /// crates/core/Cargo.toml and the design-doc addendum). `respondsToSelector:` guards
    /// the exact documented hazard (missing selectors) in pure Rust.
    pub(super) fn probe() -> Option<MetalInfo> {
        let dev = objc2_metal::MTLCreateSystemDefaultDevice()?;
        let name = dev
            .respondsToSelector(sel!(name))
            .then(|| dev.name().to_string());
        let has_unified_memory = dev
            .respondsToSelector(sel!(hasUnifiedMemory))
            .then(|| dev.hasUnifiedMemory());
        // A zero working-set budget is not a budget — absence, not a 0-byte GPU.
        let working_set_bytes = dev
            .respondsToSelector(sel!(recommendedMaxWorkingSetSize))
            .then(|| dev.recommendedMaxWorkingSetSize())
            .filter(|&b| b > 0);
        Some(MetalInfo {
            name,
            has_unified_memory,
            working_set_bytes,
        })
    }
}

/// Small CoreFoundation helpers shared by the Tier B and Tier C plumbing. Every function
/// is NULL- and type-checked: a private interface that hands back the wrong CF type after
/// a macOS update must read as absence, never as a misinterpreted pointer.
#[cfg(all(feature = "apple", target_os = "macos"))]
mod cf {
    use std::ffi::c_void;

    use core_foundation::array::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
    };
    use core_foundation::base::{CFGetTypeID, CFTypeID, TCFType};
    use core_foundation::dictionary::{
        CFDictionaryGetCount, CFDictionaryGetKeysAndValues, CFDictionaryGetTypeID,
        CFDictionaryGetValue, CFDictionaryRef,
    };
    use core_foundation::number::{CFNumber, CFNumberGetTypeID, CFNumberIsFloatType, CFNumberRef};
    use core_foundation::string::{CFString, CFStringGetTypeID, CFStringRef};

    /// SAFETY (all fns): callers pass either NULL or a live CF object pointer.
    pub(super) unsafe fn is_type(p: *const c_void, type_id: CFTypeID) -> bool {
        !p.is_null() && CFGetTypeID(p) == type_id
    }

    /// CFStringRef (Get rule) → String; NULL or a non-string → empty (the channel
    /// fixture format treats empty fields as legitimate, e.g. unit-less channels).
    pub(super) unsafe fn string(s: CFStringRef) -> String {
        if !is_type(s.cast(), CFStringGetTypeID()) {
            return String::new();
        }
        CFString::wrap_under_get_rule(s).to_string()
    }

    /// `dict[key]` (Get rule — not owned), NULL when absent or `dict` is not a dict.
    pub(super) unsafe fn dict_get(dict: CFDictionaryRef, key: &str) -> *const c_void {
        if !is_type(dict.cast(), CFDictionaryGetTypeID()) {
            return std::ptr::null();
        }
        let k = CFString::new(key);
        CFDictionaryGetValue(dict, k.as_concrete_TypeRef().cast())
    }

    /// The elements of a CFArray (Get rule — not owned); empty when not an array.
    pub(super) unsafe fn array_items(arr: *const c_void) -> Vec<*const c_void> {
        if !is_type(arr, CFArrayGetTypeID()) {
            return Vec::new();
        }
        let arr = arr as CFArrayRef;
        // Indexed reads (no buffer the callee fills), so a clamp is memory-safe here.
        let n = CFArrayGetCount(arr).clamp(0, super::parse::MAX_CF_ITEMS as isize);
        (0..n)
            .map(|i| CFArrayGetValueAtIndex(arr, i))
            .filter(|p| !p.is_null())
            .collect()
    }

    /// Every `string → number` entry of a CFDictionary, as f64. Integer CFNumbers are
    /// read as i64 first (exact for byte counts below 2^53 once widened), float ones as
    /// f64; non-string keys and non-number values (nested dicts, data, bools) are
    /// skipped — the parse layer's key set is an open, exact-match one.
    pub(super) unsafe fn number_pairs(dict: CFDictionaryRef) -> Option<Vec<(String, f64)>> {
        if !is_type(dict.cast(), CFDictionaryGetTypeID()) {
            return None;
        }
        // Buffers sized from the dictionary's real count — CFDictionaryGetKeysAndValues
        // fills exactly that many slots — and a dictionary above the bound is refused
        // outright (see `parse::cf_copy_len`), never copied into clamped buffers.
        let n = super::parse::cf_copy_len(CFDictionaryGetCount(dict))?;
        let mut keys = vec![std::ptr::null(); n];
        let mut vals = vec![std::ptr::null(); n];
        if n > 0 {
            CFDictionaryGetKeysAndValues(dict, keys.as_mut_ptr(), vals.as_mut_ptr());
        }
        let mut out = Vec::with_capacity(n);
        for (k, v) in keys.into_iter().zip(vals) {
            if !is_type(k, CFStringGetTypeID()) || !is_type(v, CFNumberGetTypeID()) {
                continue;
            }
            let key = string(k as CFStringRef);
            let num = CFNumber::wrap_under_get_rule(v as CFNumberRef);
            let val = if CFNumberIsFloatType(v as CFNumberRef) != 0 {
                num.to_f64()
            } else {
                num.to_i64().map(|i| i as f64)
            };
            if let Some(val) = val {
                out.push((key, val));
            }
        }
        Some(out)
    }
}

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
mod iokit {
    use std::ffi::{c_char, CStr, CString};

    use core_foundation::base::{kCFAllocatorDefault, CFAllocatorRef, CFType, CFTypeRef, TCFType};
    use core_foundation::data::{CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef};
    use core_foundation::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
    use core_foundation::string::{CFString, CFStringRef};

    use super::cf;

    /// `io_object_t` is a `mach_port_t` (u32 on every Apple target).
    type IoObject = u32;
    /// `kIOMainPortDefault` (née `kIOMasterPortDefault`) is `MACH_PORT_NULL`.
    const MAIN_PORT_DEFAULT: u32 = 0;
    const KERN_SUCCESS: i32 = 0;
    /// No machine has anywhere near this many entries of one class; a broken iterator
    /// must not spin forever.
    const MAX_ENTRIES: usize = 4096;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
        fn IOServiceGetMatchingServices(
            main_port: u32,
            matching: CFDictionaryRef,
            existing: *mut IoObject,
        ) -> i32;
        fn IOIteratorNext(iterator: IoObject) -> IoObject;
        fn IOObjectRelease(object: IoObject) -> i32;
        /// `name` is an `io_name_t` (`char[128]`).
        fn IORegistryEntryGetName(entry: IoObject, name: *mut c_char) -> i32;
        fn IORegistryEntryCreateCFProperty(
            entry: IoObject,
            key: CFStringRef,
            allocator: CFAllocatorRef,
            options: u32,
        ) -> CFTypeRef;
    }

    /// An owned registry entry; released on drop.
    pub(super) struct Entry(IoObject);

    impl Drop for Entry {
        fn drop(&mut self) {
            // SAFETY: we own exactly one reference (from IOIteratorNext).
            unsafe {
                IOObjectRelease(self.0);
            }
        }
    }

    impl Entry {
        fn name(&self) -> Option<String> {
            let mut buf = [0 as c_char; 128];
            // SAFETY: io_name_t is char[128]; IOKit NUL-terminates within it.
            unsafe {
                if IORegistryEntryGetName(self.0, buf.as_mut_ptr()) != KERN_SUCCESS {
                    return None;
                }
                buf[127] = 0;
                Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
            }
        }

        /// One property (Create rule — owned by the returned CFType, released on drop).
        fn property(&self, key: &str) -> Option<CFType> {
            let k = CFString::new(key);
            // SAFETY: valid entry + CFString; result is NULL or an owned CF object.
            let p = unsafe {
                IORegistryEntryCreateCFProperty(
                    self.0,
                    k.as_concrete_TypeRef(),
                    kCFAllocatorDefault,
                    0,
                )
            };
            // SAFETY: non-NULL Create-rule reference; CFType takes ownership.
            (!p.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(p) })
        }

        /// The raw `PerformanceStatistics` number pairs; `None` when the property is
        /// absent or not a dictionary (the caller then re-matches later).
        pub(super) fn perf_stat_pairs(&self) -> Option<Vec<(String, f64)>> {
            let dict = self.property("PerformanceStatistics")?;
            // SAFETY: `dict` is alive for the call; number_pairs type-checks it.
            unsafe { cf::number_pairs(dict.as_CFTypeRef() as CFDictionaryRef) }
        }
    }

    /// Every registry entry matching an IOService class; empty on any failure.
    fn matching(class: &str) -> Vec<Entry> {
        let Ok(c) = CString::new(class) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // SAFETY: documented IOKit sequence. IOServiceGetMatchingServices consumes one
        // reference to `dict` whatever it returns, so it is never released here.
        unsafe {
            let dict = IOServiceMatching(c.as_ptr());
            if dict.is_null() {
                return out;
            }
            let mut iter: IoObject = 0;
            if IOServiceGetMatchingServices(MAIN_PORT_DEFAULT, dict as CFDictionaryRef, &mut iter)
                != KERN_SUCCESS
                || iter == 0
            {
                return out;
            }
            while out.len() < MAX_ENTRIES {
                let e = IOIteratorNext(iter);
                if e == 0 {
                    break;
                }
                out.push(Entry(e));
            }
            IOObjectRelease(iter);
        }
        out
    }

    /// The first IOAccelerator entry that publishes a `PerformanceStatistics` dict
    /// (AGXAccelerator on Apple Silicon; AppleParavirtDevice on the CI guest). Apple
    /// Silicon has one GPU, so "first with stats" is the device — no index guessing.
    pub(super) fn find_accelerator() -> Option<Entry> {
        matching("IOAccelerator")
            .into_iter()
            .find(|e| e.perf_stat_pairs().is_some())
    }

    /// The GPU DVFS table from the `pmgr` AppleARMIODevice's `voltage-states9` blob,
    /// decoded by [`super::parse::parse_voltage_states`]. Empty when any step is missing
    /// (paravirt guest, Intel Mac, renamed property) — the clock then stays `None`.
    pub(super) fn gpu_dvfs_mhz() -> Vec<u32> {
        let Some(pmgr) = matching("AppleARMIODevice")
            .into_iter()
            .find(|e| e.name().as_deref() == Some("pmgr"))
        else {
            return Vec::new();
        };
        let Some(data) = pmgr.property("voltage-states9") else {
            return Vec::new();
        };
        let p = data.as_CFTypeRef();
        // SAFETY: type-checked as CFData before reading; the byte pointer is valid for
        // `len` bytes while `data` is alive, and we copy out before it drops.
        unsafe {
            if !cf::is_type(p, CFDataGetTypeID()) {
                return Vec::new();
            }
            let d = p as CFDataRef;
            let len = CFDataGetLength(d);
            let ptr = CFDataGetBytePtr(d);
            if ptr.is_null() || !(1..=65_536).contains(&len) {
                return Vec::new();
            }
            let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            super::parse::parse_voltage_states(&bytes)
        }
    }
}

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
mod ioreport {
    use std::ffi::c_void;
    use std::time::Instant;

    use core_foundation::base::{kCFAllocatorDefault, CFRelease, CFTypeRef, TCFType};
    use core_foundation::dictionary::{
        CFDictionaryCreateMutableCopy, CFDictionaryGetTypeID, CFDictionaryRef,
        CFMutableDictionaryRef,
    };
    use core_foundation::string::{CFString, CFStringRef};
    use dlopen2::wrapper::{Container, WrapperApi};

    use super::cf;
    use super::parse::{self, ChannelDesc, EnergyReading, TierCReading};

    /// On modern macOS the dylib usually has no file on disk (dyld shared cache): dlopen
    /// — not a filesystem check — is the only honest presence test.
    const LIB_PATH: &str = "/usr/lib/libIOReport.dylib";
    /// GPUPH carries OFF + a handful of P-states; anything past this is garbage.
    const MAX_STATES: i32 = 256;

    /// Opaque `IOReportSubscriptionRef`.
    type Subscription = *const c_void;

    /// Prototypes per macmon `sources.rs` (MIT). Every field optional: dlopen2 maps a
    /// missing symbol to `None` instead of failing the load.
    #[derive(WrapperApi)]
    struct Api {
        #[dlopen2_name = "IOReportCopyAllChannels"]
        copy_all_channels: Option<unsafe extern "C" fn(a: u64, b: u64) -> CFDictionaryRef>,
        #[dlopen2_name = "IOReportCopyChannelsInGroup"]
        copy_channels_in_group: Option<
            unsafe extern "C" fn(
                group: CFStringRef,
                subgroup: CFStringRef,
                a: u64,
                b: u64,
                c: u64,
            ) -> CFDictionaryRef,
        >,
        #[dlopen2_name = "IOReportMergeChannels"]
        merge_channels: Option<
            unsafe extern "C" fn(into: CFDictionaryRef, from: CFDictionaryRef, nil: CFTypeRef),
        >,
        #[dlopen2_name = "IOReportCreateSubscription"]
        create_subscription: Option<
            unsafe extern "C" fn(
                a: *const c_void,
                desired: CFMutableDictionaryRef,
                subscribed: *mut CFMutableDictionaryRef,
                channel_id: u64,
                b: CFTypeRef,
            ) -> Subscription,
        >,
        #[dlopen2_name = "IOReportCreateSamples"]
        create_samples: Option<
            unsafe extern "C" fn(
                sub: Subscription,
                channels: CFMutableDictionaryRef,
                a: CFTypeRef,
            ) -> CFDictionaryRef,
        >,
        #[dlopen2_name = "IOReportCreateSamplesDelta"]
        create_samples_delta: Option<
            unsafe extern "C" fn(
                prev: CFDictionaryRef,
                cur: CFDictionaryRef,
                a: CFTypeRef,
            ) -> CFDictionaryRef,
        >,
        #[dlopen2_name = "IOReportChannelGetGroup"]
        channel_get_group: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
        #[dlopen2_name = "IOReportChannelGetSubGroup"]
        channel_get_sub_group: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
        #[dlopen2_name = "IOReportChannelGetChannelName"]
        channel_get_channel_name: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
        #[dlopen2_name = "IOReportChannelGetUnitLabel"]
        channel_get_unit_label: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
        #[dlopen2_name = "IOReportStateGetCount"]
        state_get_count: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> i32>,
        #[dlopen2_name = "IOReportStateGetNameForIndex"]
        state_get_name_for_index:
            Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> CFStringRef>,
        #[dlopen2_name = "IOReportStateGetResidency"]
        state_get_residency: Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> i64>,
        #[dlopen2_name = "IOReportSimpleGetIntegerValue"]
        simple_get_integer_value:
            Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> i64>,
    }

    /// A live IOReport subscription to the GPU energy + GPUPH channels.
    pub(super) struct Sampler {
        api: Container<Api>,
        /// Desired-channels dict (owned; released on drop, as macmon does).
        chan: CFMutableDictionaryRef,
        /// The subscription (owned; released on drop, as macmon does).
        sub: Subscription,
        /// Previous tick's raw sample (owned) and when it was taken.
        prev: Option<(CFDictionaryRef, Instant)>,
        /// Decoded `voltage-states9` table; empty = no clock, util still computed.
        dvfs_mhz: Vec<u32>,
    }

    // SAFETY: the raw pointers are CF objects owned exclusively by this struct and only
    // touched through `&mut self` (one thread at a time). CF retain/release is
    // thread-safe, and IOReport carries no thread affinity in any known consumer
    // (macmon samples from whatever thread calls it). Required because the collector
    // moves backends onto its tick thread (`GpuBackend: Send`).
    unsafe impl Send for Sampler {}

    impl Drop for Sampler {
        fn drop(&mut self) {
            // SAFETY: each pointer is owned (Create/Copy rule) and released exactly once.
            unsafe {
                if let Some((p, _)) = self.prev.take() {
                    CFRelease(p.cast());
                }
                if !self.sub.is_null() {
                    CFRelease(self.sub);
                }
                if !self.chan.is_null() {
                    CFRelease(self.chan as CFTypeRef);
                }
            }
        }
    }

    impl Sampler {
        /// Open the dylib, subscribe to the GPU channels, and keep the subscription.
        /// `None` (Tier C off, no per-tick cost) when the dylib, a sampling symbol, or
        /// every GPU channel is missing — the paravirt CI guest's verified situation.
        pub(super) fn open(dvfs_mhz: Vec<u32>) -> Option<Self> {
            // SAFETY: loading a system dylib; every symbol is Option-typed.
            let api: Container<Api> = unsafe { Container::load(LIB_PATH) }.ok()?;
            let can_sample = api.has_create_subscription()
                && api.has_create_samples()
                && api.has_create_samples_delta()
                && api.has_channel_get_group()
                && api.has_channel_get_sub_group()
                && api.has_channel_get_channel_name();
            if !can_sample {
                return None;
            }
            // SAFETY: documented-by-prior-art sequence; all results NULL-checked.
            unsafe {
                let chan = desired_channels(&api)?;
                let any_gpu = channel_items(&api, chan as CFDictionaryRef)
                    .iter()
                    .any(|(d, _)| {
                        parse::is_gpu_energy_channel(d) || parse::is_gpu_perf_states_channel(d)
                    });
                if !any_gpu {
                    CFRelease(chan as CFTypeRef);
                    return None;
                }
                // The subscribed-channels out-param is deliberately leaked once per
                // backend lifetime: its ownership is undocumented, and an over-release
                // would crash the collector for a few hundred bytes.
                let mut subscribed: CFMutableDictionaryRef = std::ptr::null_mut();
                let sub = api
                    .create_subscription(
                        std::ptr::null(),
                        chan,
                        &mut subscribed,
                        0,
                        std::ptr::null(),
                    )
                    .unwrap_or(std::ptr::null());
                if sub.is_null() {
                    CFRelease(chan as CFTypeRef);
                    return None;
                }
                Some(Self {
                    api,
                    chan,
                    sub,
                    prev: None,
                    dvfs_mhz,
                })
            }
        }

        /// Highest DVFS clock — `StaticInfo::max_sm_clock_mhz`.
        pub(super) fn max_clock_mhz(&self) -> Option<u32> {
            self.dvfs_mhz.iter().copied().max()
        }

        /// One interval reading: delta between the previous tick's sample and now.
        /// `None` on the first call (no interval yet) and whenever a sample fails — the
        /// next tick starts a fresh interval rather than spanning the failure.
        pub(super) fn sample(&mut self) -> Option<TierCReading> {
            let now = Instant::now();
            // SAFETY: live subscription + channels; result NULL-checked and owned.
            let cur = unsafe {
                self.api
                    .create_samples(self.sub, self.chan, std::ptr::null())
                    .filter(|p| !p.is_null())
            };
            let Some(cur) = cur else {
                if let Some((p, _)) = self.prev.take() {
                    // SAFETY: owned sample released once.
                    unsafe { CFRelease(p.cast()) };
                }
                return None;
            };
            let (prev, t0) = self.prev.replace((cur, now))?;
            let dt_ms = u64::try_from(now.duration_since(t0).as_millis()).unwrap_or(u64::MAX);
            // SAFETY: both samples live; delta is owned and released below; `prev` is
            // released exactly once here (it was swapped out of `self.prev`).
            unsafe {
                let delta = self
                    .api
                    .create_samples_delta(prev, cur, std::ptr::null())
                    .filter(|p| !p.is_null());
                CFRelease(prev.cast());
                let delta = delta?;
                let reading = self.read_delta(delta, dt_ms);
                CFRelease(delta.cast());
                Some(reading)
            }
        }

        /// Extract raw energy/residency data from a delta sample and hand it to the pure
        /// maths ([`parse::tier_c_reading`]).
        unsafe fn read_delta(&self, delta: CFDictionaryRef, dt_ms: u64) -> TierCReading {
            let api = &self.api;
            let mut energy: Option<Vec<EnergyReading>> = Some(Vec::new());
            let mut gpuph: Option<Vec<Vec<(String, i64)>>> = Some(Vec::new());
            for (desc, item) in channel_items(api, delta) {
                if parse::is_gpu_energy_channel(&desc) {
                    // A die whose value cannot be read poisons the sum (all-or-nothing).
                    let v = api.simple_get_integer_value(item, 0);
                    match (energy.as_mut(), v) {
                        (Some(e), Some(d)) => e.push(EnergyReading {
                            unit: desc.unit,
                            delta: d,
                        }),
                        _ => energy = None,
                    }
                } else if parse::is_gpu_perf_states_channel(&desc) {
                    match (gpuph.as_mut(), residencies(api, item)) {
                        (Some(g), Some(r)) => g.push(r),
                        _ => gpuph = None,
                    }
                }
            }
            parse::tier_c_reading(
                energy.as_deref().unwrap_or(&[]),
                gpuph.as_deref().unwrap_or(&[]),
                &self.dvfs_mhz,
                dt_ms,
            )
        }
    }

    /// One channel's state residencies; `None` when a state symbol is missing or the
    /// count is implausible.
    unsafe fn residencies(api: &Api, item: CFDictionaryRef) -> Option<Vec<(String, i64)>> {
        let n = api.state_get_count(item)?;
        if !(0..=MAX_STATES).contains(&n) {
            return None;
        }
        (0..n)
            .map(|i| {
                let name = cf::string(api.state_get_name_for_index(item, i)?);
                Some((name, api.state_get_residency(item, i)?))
            })
            .collect()
    }

    /// The `IOReportChannels` entries of a channels/sample dict, each with its
    /// descriptor. Unit is read only when the symbol exists (empty otherwise, which the
    /// energy-unit decoder refuses — no power rather than a guessed unit).
    unsafe fn channel_items(
        api: &Api,
        dict: CFDictionaryRef,
    ) -> Vec<(ChannelDesc, CFDictionaryRef)> {
        cf::array_items(cf::dict_get(dict, "IOReportChannels"))
            .into_iter()
            .filter(|p| cf::is_type(*p, CFDictionaryGetTypeID()))
            .map(|p| {
                let item = p as CFDictionaryRef;
                let get = |f: Option<CFStringRef>| f.map(|s| cf::string(s)).unwrap_or_default();
                let desc = ChannelDesc {
                    group: get(api.channel_get_group(item)),
                    subgroup: get(api.channel_get_sub_group(item)),
                    channel: get(api.channel_get_channel_name(item)),
                    unit: get(api.channel_get_unit_label(item)).trim().to_string(),
                };
                (desc, item)
            })
            .collect()
    }

    /// The channels to subscribe to, as an owned mutable dict. Group-scoped copies
    /// (macmon's approach) keep every per-tick sample small: `Energy Model` (all of it —
    /// the GPU channel is then picked by name) and `GPU Stats`/`GPU Performance States`.
    /// Fallback when `IOReportCopyChannelsInGroup` is absent: every channel (correct,
    /// just costlier per sample).
    unsafe fn desired_channels(api: &Api) -> Option<CFMutableDictionaryRef> {
        let mut got: Vec<CFDictionaryRef> = Vec::new();
        // Keep a group only if it really holds channels: a group the machine lacks (the
        // paravirt guest has no GPU Stats) may come back NULL, as a non-dict, or as a
        // dict without an `IOReportChannels` array — and merging such a dict is
        // behavior no prior art exercises. Anything else is released here.
        let mut keep = |d: CFDictionaryRef| {
            if cf::is_type(d.cast(), CFDictionaryGetTypeID())
                && !cf::array_items(cf::dict_get(d, "IOReportChannels")).is_empty()
            {
                got.push(d);
            } else if !d.is_null() {
                CFRelease(d.cast());
            }
        };
        if api.has_copy_channels_in_group() {
            for (group, subgroup) in [
                ("Energy Model", None),
                ("GPU Stats", Some("GPU Performance States")),
            ] {
                let g = CFString::new(group);
                let sg = subgroup.map(CFString::new);
                let sg_ref = sg
                    .as_ref()
                    .map_or(std::ptr::null(), |s| s.as_concrete_TypeRef());
                keep(
                    api.copy_channels_in_group(g.as_concrete_TypeRef(), sg_ref, 0, 0, 0)
                        .unwrap_or(std::ptr::null()),
                );
            }
        } else if let Some(d) = api.copy_all_channels(0, 0) {
            keep(d);
        }
        let (&first, rest) = got.split_first()?;
        if api.has_merge_channels() {
            for &r in rest {
                api.merge_channels(first, r, std::ptr::null());
            }
        }
        // Without IOReportMergeChannels only the first non-empty group is subscribed
        // (normally Energy Model → power); GPUPH then reads as absent → util falls to
        // Tier B, clock None.
        let m = CFDictionaryCreateMutableCopy(kCFAllocatorDefault, 0, first);
        for d in got {
            CFRelease(d.cast());
        }
        (!m.is_null()).then_some(m)
    }
}

#[cfg(all(feature = "apple", target_os = "macos"))]
mod backend_impl {
    use std::time::{Duration, Instant};

    use super::{device_id_for, iokit, ioreport, metal, parse, source_caveat, PROCESS_HINT};
    use crate::backend::{BackendError, GpuBackend};
    use crate::model::{now_ms, DeviceId, DynamicSample, ProcessSample, StaticInfo, Vendor};

    /// How long a lost IOAccelerator entry (driver restart / GPU recovery) waits before
    /// the next re-match attempt — a missing service must not cost an IOKit registry
    /// walk on every tick.
    const REMATCH_EVERY: Duration = Duration::from_secs(30);

    /// Device-level Apple Silicon backend. One device — Apple Silicon machines have
    /// exactly one GPU; there is no enumeration loop to get wrong.
    pub struct AppleBackend {
        id: DeviceId,
        name: String,
        mem_total_bytes: Option<u64>,
        has_unified_memory: Option<bool>,
        /// Tier B: the accelerator entry, re-matched (rate-limited) if it disappears.
        accel: Option<iokit::Entry>,
        last_match: Instant,
        /// Whether Tier B answered at init — drives the static caveat wording.
        tier_b_live: bool,
        /// Tier C: `None` when IOReport or every GPU channel is unavailable here.
        ioreport: Option<ioreport::Sampler>,
    }

    impl AppleBackend {
        /// Failing init is a normal outcome (headless box without Metal, future lockdown):
        /// the registry logs and skips, and the mock fallback keeps the TUI rendering.
        /// Tier B/C failing is NOT an init failure — those tiers just read `None`.
        pub fn init() -> Result<Self, BackendError> {
            let m = metal::probe().ok_or_else(|| {
                BackendError::Unavailable(
                    "no default Metal device (Metal is this backend's floor)".into(),
                )
            })?;
            // A Metal device with an unreadable name still renders — under a generic
            // name, with a per-boot-stable id derived from that same generic name.
            let name = m.name.unwrap_or_else(|| "Apple GPU".to_string());
            let accel = iokit::find_accelerator();
            let tier_b_live = accel.is_some();
            let ioreport = ioreport::Sampler::open(iokit::gpu_dvfs_mhz());
            Ok(Self {
                id: device_id_for(&name),
                name,
                mem_total_bytes: m.working_set_bytes,
                has_unified_memory: m.has_unified_memory,
                accel,
                last_match: Instant::now(),
                tier_b_live,
                ioreport,
            })
        }

        /// Metal's `hasUnifiedMemory` for this device, when readable. Exposed for the
        /// integrator's §5.4 caveat wiring: [`super::MEM_TOTAL_CAVEAT`]'s unified-memory
        /// wording is only honest when this is not `Some(false)` (Intel-era discrete
        /// parts; some paravirt guests) — the wording must follow the hardware's answer,
        /// not our assumption about it.
        pub fn unified_memory(&self) -> Option<bool> {
            self.has_unified_memory
        }

        /// Which private tiers answered at init: `(tier_b, tier_c)`.
        pub fn private_tiers_live(&self) -> (bool, bool) {
            (self.tier_b_live, self.ioreport.is_some())
        }

        /// The raw `PerformanceStatistics` number pairs this tick, for ground-truth
        /// logging (the macOS CI test prints them in the `stat|` fixture form).
        pub(crate) fn raw_perf_stats(&mut self) -> Option<Vec<(String, f64)>> {
            self.accel_entry()?.perf_stat_pairs()
        }

        fn accel_entry(&mut self) -> Option<&iokit::Entry> {
            if self.accel.is_none() && self.last_match.elapsed() >= REMATCH_EVERY {
                self.last_match = Instant::now();
                self.accel = iokit::find_accelerator();
            }
            self.accel.as_ref()
        }

        /// This tick's Tier B statistics. A read failure drops the entry (it is
        /// re-matched later) and reads `None` — never a stale or zero value.
        fn tier_b(&mut self) -> Option<parse::PerfStats> {
            match self.raw_perf_stats() {
                Some(pairs) => Some(parse::perf_stats_from_pairs(&pairs)),
                None => {
                    if self.accel.take().is_some() {
                        self.last_match = Instant::now();
                    }
                    None
                }
            }
        }

        fn check(&self, dev: &DeviceId) -> Result<(), BackendError> {
            if *dev == self.id {
                Ok(())
            } else {
                Err(BackendError::DeviceNotFound(dev.clone()))
            }
        }
    }

    impl GpuBackend for AppleBackend {
        fn name(&self) -> &'static str {
            "apple"
        }

        fn devices(&mut self) -> Vec<DeviceId> {
            vec![self.id.clone()]
        }

        fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
            self.check(dev)?;
            let (tier_b, tier_c) = self.private_tiers_live();
            Ok(StaticInfo {
                id: self.id.clone(),
                vendor: Vendor::Apple,
                name: self.name.clone(),
                backend: "apple".into(),
                // Working-set budget, NOT total VRAM — labeled by source_caveat below,
                // which the TUI/report render next to this number (§5.4).
                mem_total_bytes: self.mem_total_bytes,
                power_limit_mw: None,
                // Tier C's DVFS table max — only when Tier C (which pairs with it) is live.
                max_sm_clock_mhz: self.ioreport.as_ref().and_then(|s| s.max_clock_mhz()),
                // Apple exposes no public slowdown threshold (and no temperature).
                temp_slowdown_c: None,
                driver_version: None,
                process_hint: Some(PROCESS_HINT.to_string()),
                // The §4.1 mandatory mem-total label, worded per the hardware's own
                // unified-memory answer, plus — whenever Tier B or C answered here —
                // SOURCE_CAVEAT, the memory-used label, and the unverified note (§4.3).
                source_caveat: Some(source_caveat(self.has_unified_memory, tier_b, tier_c)),
                // Apple Silicon GPUs are on-die: there is no PCIe link to describe.
                pcie_max_gen: None,
                pcie_max_width: None,
            })
        }

        fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
            self.check(dev)?;
            let b = self.tier_b();
            let c = self.ioreport.as_mut().and_then(|s| s.sample());
            let t = parse::combine(b.as_ref(), c.as_ref());
            let causes = parse::absence_causes(b.as_ref(), self.ioreport.is_some(), c.as_ref(), &t);
            let mut sample = DynamicSample {
                ts_ms: now_ms(),
                // Tier B `Device Utilization %`, else Tier C GPUPH residency (§4.2).
                util_pct: t.util_pct,
                util_engine: None, // device-wide util — no headline engine
                // GPU in-use unified memory (Tier B), NOT VRAM — labeled in source_caveat.
                mem_used_bytes: t.mem_used_bytes,
                // Energy-model approximation from Tier C energy deltas.
                power_mw: t.power_mw,
                temp_c: None, // no public source; SMC keys private + per-chip churn (§4.4)
                fan_pct: None, // often fanless; same SMC story (§4.4)
                sm_clock_mhz: t.sm_clock_mhz,
                mem_clock_mhz: None, // unified memory: no separately clocked VRAM to report
                encoder_pct: None,
                decoder_pct: None,
                // Throttle is UNOBSERVABLE here — `None` is the §5.4 spelling of that.
                // An all-false struct would read as a fact-grade "not throttling": a
                // fabricated negative this source has no basis to assert.
                throttle: None,
                power_limit_mw: None,
                pcie_gen: None, // on-die GPU: no PCIe link
                pcie_width: None,
                ecc_uncorrected: None,
                mem_bw_util_pct: None,
                // Deliberately None: the IOReport energy delta is turned into power above,
                // and a fabricated cumulative counter would invite per-process claims.
                energy_mj: None,
                pstate: None,
                fan_rpm: None,
                temp_junction_c: None,
                temp_mem_c: None,
                voltage_mv: None,
                // Tier B Renderer / Tiler split, each only when its own key read.
                engines: t.engines,
                ecc_corrected: None,
                retired_pages: None,
                retired_pages_pending: None,
                remapped_rows: None,
                bar1_used_bytes: None,
                bar1_total_bytes: None,
                gtt_used_bytes: None,
                gtt_total_bytes: None,
                graphics_clock_mhz: None,
                video_clock_mhz: None,
                pcie_tx_kb_s: None,
                pcie_rx_kb_s: None,
                media_pct: None,
                rc6_pct: None,
                mig: None,
                nvlink: None,
                absence: None,
            };
            // Name the tier that did not answer — never "the tier is off" while it is live.
            for (field, code) in causes {
                sample.note_absent(field, code);
            }
            Ok(sample)
        }

        fn refresh_processes(
            &mut self,
            dev: &DeviceId,
        ) -> Result<Vec<ProcessSample>, BackendError> {
            self.check(dev)?;
            // Empty BY OS PROHIBITION, not by failure — PROCESS_HINT (in static_info)
            // is the explanation the UI must show instead of an empty pane (§4.2).
            Ok(Vec::new())
        }
    }
}

#[cfg(all(feature = "apple", target_os = "macos"))]
pub use backend_impl::AppleBackend;

#[cfg(test)]
mod tests {
    use super::parse::*;
    use super::*;

    fn fixture(name: &str) -> String {
        let path = format!(
            "{}/tests/fixtures/ioreport/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {path}: {e}"))
    }

    /// The CF copy-out guard: buffers are sized EXACTLY from the reported count, and a
    /// count past the bound (or negative) refuses the collection instead of clamping —
    /// a clamp sized the buffers below what `CFDictionaryGetKeysAndValues` then wrote.
    #[test]
    fn cf_copy_len_is_exact_or_refuses() {
        assert_eq!(cf_copy_len(0), Some(0));
        assert_eq!(cf_copy_len(7), Some(7));
        assert_eq!(cf_copy_len(MAX_CF_ITEMS as isize), Some(MAX_CF_ITEMS));
        assert_eq!(
            cf_copy_len(MAX_CF_ITEMS as isize + 1),
            None,
            "never a clamp"
        );
        assert_eq!(cf_copy_len(isize::MAX), None);
        assert_eq!(cf_copy_len(-1), None);
        assert_eq!(cf_copy_len(isize::MIN), None);
    }

    /// The real FFI path over synthetic dictionaries: a normal one copies out every
    /// pair; one ABOVE the bound is refused (`None`) — before this fix it was copied
    /// into buffers clamped to the bound, writing past their end.
    #[cfg(all(feature = "apple", target_os = "macos"))]
    #[test]
    fn number_pairs_refuses_an_oversized_dictionary_without_writing_past_its_buffers() {
        use core_foundation::base::TCFType;
        use core_foundation::dictionary::CFMutableDictionary;
        use core_foundation::number::CFNumber;
        use core_foundation::string::CFString;

        let build = |n: usize| {
            let mut d: CFMutableDictionary<CFString, CFNumber> = CFMutableDictionary::new();
            for i in 0..n {
                d.set(CFString::new(&format!("k{i}")), CFNumber::from(i as i64));
            }
            d
        };
        let small = build(3);
        // SAFETY: a live CFDictionary for the duration of the call.
        let mut got = unsafe { cf::number_pairs(small.as_concrete_TypeRef().cast()) }
            .expect("a normal dictionary is read");
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            vec![("k0".into(), 0.0), ("k1".into(), 1.0), ("k2".into(), 2.0)]
        );

        let big = build(MAX_CF_ITEMS + 10);
        // SAFETY: as above.
        let got = unsafe { cf::number_pairs(big.as_concrete_TypeRef().cast()) };
        assert!(got.is_none(), "an oversized dictionary reads as absent");
    }

    #[test]
    fn device_id_is_stable_slug_of_chip_name() {
        assert_eq!(device_id_for("Apple M2 Max").0, "apple:m2-max");
        assert_eq!(device_id_for("Apple M1").0, "apple:m1");
        // GitHub's paravirt runner device name (design §4.5) — must not collide shapes.
        assert_eq!(
            device_id_for("Apple Paravirtual device").0,
            "apple:paravirtual-device"
        );
        // Degenerate names still produce a usable, prefixed id.
        assert_eq!(device_id_for("").0, "apple:unknown");
        assert_eq!(device_id_for("  --  ").0, "apple:unknown");
        // The apple: shape must never look like a PCI BDF (dedupe refusal relies on it).
        assert!(
            !device_id_for("Apple M3 Pro").0.contains(':')
                || device_id_for("Apple M3 Pro").0.starts_with("apple:")
        );
    }

    #[test]
    fn process_hint_blames_the_os_not_the_app() {
        // Load-bearing copy (§4.2): the user must read "the OS forbids this".
        assert!(PROCESS_HINT.contains("macOS"));
        assert!(PROCESS_HINT.contains("does not expose"));
        assert!(PROCESS_HINT.contains("device-level"));
    }

    #[test]
    fn tier_a_caveat_follows_the_hardwares_unified_memory_answer() {
        // Unified (or unanswered): the full label — budget, not VRAM, and why.
        for unified in [Some(true), None] {
            let c = tier_a_source_caveat(unified);
            assert!(c.contains("working-set budget"), "{c}");
            assert!(c.contains("unified memory"), "{c}");
        }
        // The hardware explicitly answered "not unified": the budget label stands but
        // the unified-memory rationale must not — the wording follows the hardware's
        // answer, never our assumption about it.
        let c = tier_a_source_caveat(Some(false));
        assert!(c.contains("working-set budget"), "{c}");
        assert!(!c.contains("unified"), "{c}");
    }

    #[test]
    fn energy_unit_labels_decode_and_unknown_unit_is_none() {
        assert_eq!(energy_unit("mJ"), Some(EnergyUnit::Millijoules));
        assert_eq!(energy_unit(" uJ "), Some(EnergyUnit::Microjoules));
        assert_eq!(energy_unit("µJ"), Some(EnergyUnit::Microjoules));
        assert_eq!(energy_unit("nJ"), Some(EnergyUnit::Nanojoules));
        // Unknown unit: refuse, don't guess (a wrong unit is a silent 1000× lie).
        assert_eq!(energy_unit("J"), None);
        assert_eq!(energy_unit("mW"), None);
        assert_eq!(energy_unit(""), None);
    }

    #[test]
    fn power_math_converts_mj_uj_nj_to_milliwatts() {
        // 5000 mJ over 1 s = 5 W = 5000 mW — same answer through every unit label.
        assert_eq!(
            power_mw_from_energy(5_000, EnergyUnit::Millijoules, 1_000),
            Some(5_000)
        );
        assert_eq!(
            power_mw_from_energy(5_000_000, EnergyUnit::Microjoules, 1_000),
            Some(5_000)
        );
        assert_eq!(
            power_mw_from_energy(5_000_000_000, EnergyUnit::Nanojoules, 1_000),
            Some(5_000)
        );
        // Sub-watt readings keep precision through the f64 path.
        assert_eq!(
            power_mw_from_energy(250, EnergyUnit::Millijoules, 2_000),
            Some(125)
        );
    }

    #[test]
    fn power_math_refuses_zero_interval_and_survives_huge_deltas() {
        assert_eq!(
            power_mw_from_energy(5_000, EnergyUnit::Millijoules, 0),
            None
        );
        // A garbage-huge delta saturates instead of wrapping or panicking.
        assert_eq!(
            power_mw_from_energy(u64::MAX, EnergyUnit::Millijoules, 1),
            Some(u32::MAX)
        );
        assert_eq!(
            power_mw_from_energy(0, EnergyUnit::Nanojoules, 1_000),
            Some(0)
        );
    }

    #[test]
    fn gpu_energy_channel_matching_handles_die_prefixes_and_skips_decoys() {
        let single = parse_channels(&fixture("channels-m2.txt"));
        let gpu: Vec<&ChannelDesc> = single.iter().filter(|c| is_gpu_energy_channel(c)).collect();
        assert_eq!(
            gpu.len(),
            1,
            "exactly one GPU energy channel on a single die"
        );
        assert_eq!(gpu[0].channel, "GPU Energy");
        assert_eq!(energy_unit(&gpu[0].unit), Some(EnergyUnit::Millijoules));

        // Ultra: two dies, DIE_N_ prefixes — contains-matching finds both.
        let ultra = parse_channels(&fixture("channels-m2-ultra.txt"));
        let dies: Vec<&str> = ultra
            .iter()
            .filter(|c| is_gpu_energy_channel(c))
            .map(|c| c.channel.as_str())
            .collect();
        assert_eq!(dies, vec!["DIE_0_GPU Energy", "DIE_1_GPU Energy"]);

        // A future chip reporting nJ decodes by its own label, never by assumption.
        let nj = parse_channels(&fixture("channels-m4-nj.txt"));
        let gpu_nj: Vec<&ChannelDesc> = nj.iter().filter(|c| is_gpu_energy_channel(c)).collect();
        assert_eq!(gpu_nj.len(), 1);
        assert_eq!(energy_unit(&gpu_nj[0].unit), Some(EnergyUnit::Nanojoules));
    }

    /// The one REAL capture in the fixture set (macos-15 CI guest, design §4.5). Its job
    /// is to keep the Tier C selectors honest against a machine nobody hand-wrote: on the
    /// paravirt GPU neither selector matches anything, so None is the CORRECT reading
    /// there, not a parser bug. If a future runner image starts exposing these channels
    /// this test fails loudly — which is the signal to tighten the CI assertions to match
    /// reality rather than keep asserting None (§4.5's explicit instruction).
    #[test]
    fn real_paravirt_capture_exposes_no_tier_c_gpu_channels() {
        let chans = parse_channels(&fixture("channels-paravirt-macos15.txt"));
        assert_eq!(chans.len(), 116, "verbatim capture: 116 channels");

        let energy: Vec<&str> = chans
            .iter()
            .filter(|c| is_gpu_energy_channel(c))
            .map(|c| c.channel.as_str())
            .collect();
        assert!(
            energy.is_empty(),
            "paravirt guest exposes no GPU energy channel, got {energy:?}"
        );

        let ph: Vec<&str> = chans
            .iter()
            .filter(|c| is_gpu_perf_states_channel(c))
            .map(|c| c.channel.as_str())
            .collect();
        assert!(
            ph.is_empty(),
            "paravirt guest exposes no GPUPH residency channel, got {ph:?}"
        );

        // Tier B is a different story and must not be lumped in with Tier C: the
        // Internal Statistics group IS present, and it is where macOS memory comes from.
        let internal: Vec<&str> = chans
            .iter()
            .filter(|c| c.group == "Internal Statistics")
            .map(|c| c.channel.as_str())
            .collect();
        assert!(
            internal.contains(&"In use system memory"),
            "Tier B memory channel is present on the guest, got {internal:?}"
        );
    }

    #[test]
    fn gpuph_channel_requires_exact_group_and_subgroup() {
        let chans = parse_channels(&fixture("channels-m2.txt"));
        let ph: Vec<&ChannelDesc> = chans
            .iter()
            .filter(|c| is_gpu_perf_states_channel(c))
            .collect();
        // The fixture carries a decoy GPUPH under the wrong subgroup — exactly one match.
        assert_eq!(ph.len(), 1);
        assert_eq!(ph[0].subgroup, "GPU Performance States");

        let ultra = parse_channels(&fixture("channels-m2-ultra.txt"));
        let dies: Vec<&str> = ultra
            .iter()
            .filter(|c| is_gpu_perf_states_channel(c))
            .map(|c| c.channel.as_str())
            .collect();
        assert_eq!(dies, vec!["DIE_0_GPUPH", "DIE_1_GPUPH"]);
    }

    #[test]
    fn residency_math_computes_active_fraction_from_fixture() {
        let states = parse_states(&fixture("gpuph-m2.txt"));
        assert_eq!(states.len(), 6, "fixture carries OFF + five P-states");
        // OFF=600k of 1M total ticks → 40% active.
        let util = util_pct_from_residency(&states).expect("fixture has ticks");
        assert!((util - 40.0).abs() < 0.01, "got {util}");
    }

    #[test]
    fn residency_math_is_none_when_total_is_zero() {
        // No ticks at all is a blind spot, not 0% — None, never a fabricated idle GPU.
        let empty: Vec<(String, u64)> = vec![];
        assert_eq!(util_pct_from_residency(&empty), None);
        let zeros = vec![("OFF".to_string(), 0), ("P1".to_string(), 0)];
        assert_eq!(util_pct_from_residency(&zeros), None);
    }

    #[test]
    fn idle_state_names_match_macmon_inventory() {
        assert!(is_idle_state("OFF"));
        assert!(is_idle_state("off"));
        assert!(is_idle_state("IDLE"));
        assert!(is_idle_state("IDLE2"));
        assert!(!is_idle_state("P1"));
        // Unknown future names count as ACTIVE: fabricating idleness is the worse error.
        assert!(!is_idle_state("TURBO"));
    }

    #[test]
    fn weighted_freq_weights_active_states_from_fixtures() {
        let states = parse_states(&fixture("gpuph-m2.txt"));
        let raw = parse_hex(&fixture("voltage-states9-m2.hex")).expect("valid hex fixture");
        let dvfs = parse_voltage_states(&raw);
        // The fixture blob stores Hz and leads with an all-zero row — both normalized away.
        assert_eq!(dvfs, vec![444, 612, 808, 1064, 1398]);
        // Hand-computed: Σ(ticks·MHz)/Σticks = 319_300_000 / 400_000 ≈ 798.25 → 798.
        assert_eq!(weighted_freq_mhz(&states, &dvfs), Some(798));
    }

    #[test]
    fn weighted_freq_refuses_dvfs_state_count_mismatch() {
        let states = parse_states(&fixture("gpuph-m2.txt"));
        // 4-entry table against 5 active states: pairing by guesswork is forbidden.
        assert_eq!(weighted_freq_mhz(&states, &[444, 612, 808, 1064]), None);
        assert_eq!(weighted_freq_mhz(&states, &[]), None);
        assert_eq!(weighted_freq_mhz(&[], &[444]), None);
    }

    #[test]
    fn weighted_freq_is_zero_when_gpu_measured_fully_idle() {
        // All ticks on OFF, P-states present-but-zero: 0 MHz is a measurement.
        let states = vec![
            ("OFF".to_string(), 1_000_000u64),
            ("P1".to_string(), 0),
            ("P2".to_string(), 0),
        ];
        assert_eq!(weighted_freq_mhz(&states, &[444, 612]), Some(0));
    }

    #[test]
    fn voltage_states9_decoder_normalizes_hz_khz_and_drops_zero_rows() {
        // Hz fixture covered in weighted_freq test; this one is the synthetic kHz/MHz mix.
        let raw = parse_hex(&fixture("voltage-states9-khz-synthetic.hex")).expect("valid hex");
        assert_eq!(parse_voltage_states(&raw), vec![389, 722, 998]);
        // Truncated trailing bytes are ignored, not misread.
        assert_eq!(parse_voltage_states(&[0x01, 0x02, 0x03]), Vec::<u32>::new());
        // Malformed hex text refuses to decode at all.
        assert_eq!(parse_hex("zz"), None);
        assert_eq!(parse_hex("abc"), None); // odd digit count
    }

    #[test]
    fn perf_stats_every_key_optional_and_decoy_keys_ignored() {
        // Empty dictionary (paravirt guest, future lockdown): total absence, no error.
        assert_eq!(perf_stats_from_pairs(&[]), PerfStats::default());

        let pairs = vec![
            ("Device Utilization %".to_string(), 37.0),
            // Decoy: real key on some chips, answers a different question — must not map.
            ("Device Utilization at cur p-state".to_string(), 99.0),
            ("In use system memory".to_string(), 3_221_225_472.0),
            // Decoy: allocation is not usage — mapping it would overstate.
            ("Alloc system memory".to_string(), 9_999_999_999.0),
            // Intel-era key that must never be assumed (or matched) on Apple Silicon.
            ("Temperature(C)".to_string(), 55.0),
        ];
        let stats = perf_stats_from_pairs(&pairs);
        assert_eq!(stats.device_util_pct, Some(37.0));
        assert_eq!(stats.renderer_util_pct, None, "absent key stays None");
        assert_eq!(stats.tiler_util_pct, None);
        assert_eq!(stats.in_use_system_memory_bytes, Some(3 << 30));
    }

    #[test]
    fn perf_stats_negative_values_are_garbage_not_zero() {
        let pairs = vec![
            ("Device Utilization %".to_string(), -1.0),
            ("In use system memory".to_string(), -4096.0),
            ("Renderer Utilization %".to_string(), f64::NAN),
        ];
        let stats = perf_stats_from_pairs(&pairs);
        // A negative reading is a broken interface, not a 0% GPU — None, never clamped.
        assert_eq!(stats.device_util_pct, None);
        assert_eq!(stats.in_use_system_memory_bytes, None);
        assert_eq!(stats.renderer_util_pct, None);
    }

    #[test]
    fn channel_fixture_lines_roundtrip() {
        // The probe emits to_line(); fixtures are committed verbatim; from_line reads
        // them back — the three must agree or probe output can't become fixtures.
        let c = ChannelDesc {
            group: "Energy Model".into(),
            subgroup: String::new(),
            channel: "DIE_0_GPU Energy".into(),
            unit: "mJ".into(),
        };
        assert_eq!(ChannelDesc::from_line(&c.to_line()), Some(c.clone()));
        // Non-channel lines (comments, residency lines, junk) parse to nothing.
        assert_eq!(ChannelDesc::from_line("# comment"), None);
        assert_eq!(ChannelDesc::from_line("state|OFF|123"), None);
        assert_eq!(ChannelDesc::from_line("channel|too|few"), None);
    }

    #[test]
    fn perf_stats_fixture_lines_parse_and_skip_junk() {
        let pairs = parse_perf_stat_lines(
            "# comment\nstat|Device Utilization %|12\n\nstat|Odd|key|with|pipes|5\n\
             stat|Not a number|abc\nchannel|Energy Model||GPU Energy|mJ\nstat|Float|0.5\n",
        );
        assert_eq!(
            pairs,
            vec![
                ("Device Utilization %".to_string(), 12.0),
                // Keys may carry `|`; the value is always the LAST field.
                ("Odd|key|with|pipes".to_string(), 5.0),
                ("Float".to_string(), 0.5),
            ]
        );
    }

    #[test]
    fn perf_stats_m1_fixture_maps_every_tier_b_metric() {
        let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m1.txt")));
        assert_eq!(s.device_util_pct, Some(23.0));
        assert_eq!(s.renderer_util_pct, Some(21.0));
        assert_eq!(s.tiler_util_pct, Some(7.0));
        // In-use, not allocation, and not the "(driver)" variant (which reads 0 there).
        assert_eq!(s.in_use_system_memory_bytes, Some(1_610_612_736));
        assert_eq!(s.alloc_system_memory_bytes, Some(2_147_483_648));
        let engines = s.engines().expect("both engine keys present");
        let named: Vec<(&str, f32)> = engines.iter().map(|e| (e.name.as_str(), e.pct)).collect();
        assert_eq!(named, vec![("Renderer", 21.0), ("Tiler", 7.0)]);
    }

    #[test]
    fn perf_stats_m2_idle_zeros_are_readings_and_decoy_is_ignored() {
        let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m2.txt")));
        // 0% is a measured idle GPU — Some(0), never folded into absence.
        assert_eq!(
            s.device_util_pct,
            Some(0.0),
            "the p-state decoy (87) must not map"
        );
        assert_eq!(s.renderer_util_pct, Some(0.0));
        assert_eq!(s.in_use_system_memory_bytes, Some(402_653_184));
    }

    #[test]
    fn perf_stats_m3_keeps_100_and_refuses_out_of_range() {
        let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m3.txt")));
        assert_eq!(s.device_util_pct, Some(100.0), "100 is the inclusive bound");
        assert_eq!(
            s.tiler_util_pct, None,
            "250% is garbage: None, never clamped"
        );
        // One engine unreadable: the other is still an honest, independent reading.
        let engines = s.engines().expect("renderer still present");
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0].name, "Renderer");
        assert_eq!(s.in_use_system_memory_bytes, Some(12 << 30));
    }

    #[test]
    fn perf_stats_paravirt_transcription_has_memory_but_no_util() {
        let s = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture(
            "perfstats-paravirt-macos15.txt",
        )));
        // The 2026-08-09 addendum: memory IS readable on the CI guest, util is not.
        assert_eq!(s.in_use_system_memory_bytes, Some(35_195_904));
        assert_eq!(s.alloc_system_memory_bytes, Some(28_278_784));
        assert_eq!(s.device_util_pct, None);
        assert_eq!(
            s.engines(),
            None,
            "no engine keys: None, never an empty list"
        );
        // Combined with an absent Tier C (no GPU channels on the guest — see the real
        // channel capture), the published sample is memory-only.
        let c = combine(Some(&s), None);
        assert_eq!(c.util_pct, None);
        assert_eq!(c.mem_used_bytes, Some(35_195_904));
        assert_eq!(c.power_mw, None);
        assert_eq!(c.sm_clock_mhz, None);
        assert_eq!(c.engines, None);
    }

    fn m2_tier_c() -> TierCReading {
        let raw: Vec<(String, i64)> = parse_states(&fixture("gpuph-m2.txt"))
            .into_iter()
            .map(|(n, t)| (n, t as i64))
            .collect();
        let dvfs = parse_voltage_states(
            &parse_hex(&fixture("voltage-states9-m2.hex")).expect("valid hex fixture"),
        );
        let energy = [EnergyReading {
            unit: "mJ".into(),
            delta: 4_200,
        }];
        tier_c_reading(&energy, &[raw], &dvfs, 1_000)
    }

    #[test]
    fn tier_c_reading_from_m2_fixtures() {
        let c = m2_tier_c();
        assert_eq!(c.power_mw, Some(4_200), "4200 mJ over 1 s = 4.2 W");
        let u = c.residency_util_pct.expect("ticks present");
        assert!((u - 40.0).abs() < 0.01, "{u}");
        assert_eq!(c.freq_mhz, Some(798));
    }

    #[test]
    fn absence_causes_name_the_tier_that_did_not_answer() {
        use crate::absence::cause;
        fn get(v: &[(&'static str, &'static str)], f: &str) -> Option<&'static str> {
            v.iter().find(|(k, _)| *k == f).map(|x| x.1)
        }
        // Both tiers live and answering: nothing absent → no causes at all.
        let b = PerfStats {
            device_util_pct: Some(40.0),
            in_use_system_memory_bytes: Some(1 << 30),
            renderer_util_pct: Some(30.0),
            tiler_util_pct: Some(5.0),
            ..Default::default()
        };
        let c = TierCReading {
            power_mw: Some(4_000),
            residency_util_pct: Some(41.0),
            freq_mhz: Some(900),
        };
        let t = combine(Some(&b), Some(&c));
        assert!(absence_causes(Some(&b), true, Some(&c), &t).is_empty());

        // Tier B silent this tick, Tier C live but on its first (interval-less) tick.
        let t = combine(None, None);
        let v = absence_causes(None, true, None, &t);
        assert_eq!(get(&v, "mem_used_bytes"), Some(cause::TIER_B_SILENT));
        assert_eq!(get(&v, "util_pct"), Some(cause::TIER_B_SILENT));
        assert_eq!(get(&v, "power_mw"), Some(cause::TIER_C_NO_READING));
        assert_eq!(get(&v, "sm_clock_mhz"), Some(cause::TIER_C_NO_READING));

        // IOReport unavailable on this machine: power/clock say so — and Tier B, which
        // answered without a memory key, is not blamed as silent.
        let no_mem = PerfStats {
            device_util_pct: Some(10.0),
            ..Default::default()
        };
        let t = combine(Some(&no_mem), None);
        let v = absence_causes(Some(&no_mem), false, None, &t);
        assert_eq!(get(&v, "power_mw"), Some(cause::TIER_C_OFF));
        assert_eq!(get(&v, "mem_used_bytes"), Some(cause::KEY_ABSENT));
        assert_eq!(get(&v, "util_pct"), None, "util was read");

        // Tier C answered but without a clock (no DVFS table): the key is absent, the
        // tier is not "off".
        let c_no_clock = TierCReading {
            power_mw: Some(3_000),
            ..Default::default()
        };
        let t = combine(Some(&b), Some(&c_no_clock));
        let v = absence_causes(Some(&b), true, Some(&c_no_clock), &t);
        assert_eq!(get(&v, "sm_clock_mhz"), Some(cause::KEY_ABSENT));
        assert_eq!(get(&v, "power_mw"), None);
    }

    #[test]
    fn combine_prefers_tier_b_util_and_falls_back_to_residency() {
        let b = perf_stats_from_pairs(&parse_perf_stat_lines(&fixture("perfstats-m1.txt")));
        let c = m2_tier_c();
        let both = combine(Some(&b), Some(&c));
        assert_eq!(both.util_pct, Some(23.0), "Tier B Device Utilization wins");
        assert_eq!(both.mem_used_bytes, Some(1_610_612_736));
        assert_eq!(both.power_mw, Some(4_200));
        assert_eq!(both.sm_clock_mhz, Some(798));
        assert!(both.engines.is_some());

        // A chip without `Device Utilization %` (the CI guest's shape): residency fallback.
        let no_util = PerfStats {
            in_use_system_memory_bytes: Some(1),
            ..PerfStats::default()
        };
        let fb = combine(Some(&no_util), Some(&c));
        let u = fb.util_pct.expect("residency fallback");
        assert!((u - 40.0).abs() < 0.01);

        // Neither tier: total absence, never a zero.
        assert_eq!(combine(None, None), Combined::default());
    }

    #[test]
    fn ultra_dies_sum_energy_and_merge_residency() {
        let die = |off: i64, p1: i64, p2: i64| {
            vec![
                ("OFF".to_string(), off),
                ("P1".to_string(), p1),
                ("P2".to_string(), p2),
            ]
        };
        let energy = [
            EnergyReading {
                unit: "mJ".into(),
                delta: 3_000,
            },
            // A second die reporting nJ: each die's own label is honored.
            EnergyReading {
                unit: "nJ".into(),
                delta: 2_000_000_000,
            },
        ];
        let c = tier_c_reading(
            &energy,
            &[die(500, 300, 200), die(700, 100, 200)],
            &[500, 1000],
            1_000,
        );
        assert_eq!(c.power_mw, Some(5_000), "3 W + 2 W across both dies");
        // Merged: OFF 1200, P1 400, P2 400 of 2000 → 40% active; (400·500+400·1000)/800.
        let u = c.residency_util_pct.expect("ticks");
        assert!((u - 40.0).abs() < 0.01, "{u}");
        assert_eq!(c.freq_mhz, Some(750));
    }

    #[test]
    fn merge_residencies_refuses_mismatched_dies() {
        let a = vec![("OFF".to_string(), 1u64), ("P1".to_string(), 2)];
        let b = vec![("OFF".to_string(), 1u64), ("P2".to_string(), 2)];
        assert_eq!(
            merge_residencies(&[a.clone(), b]),
            None,
            "different state names"
        );
        assert_eq!(
            merge_residencies(&[a.clone(), vec![]]),
            None,
            "different lengths"
        );
        assert_eq!(merge_residencies(&[]), None, "nothing observed");
        assert_eq!(merge_residencies(std::slice::from_ref(&a)), Some(a));
    }

    #[test]
    fn gpu_power_is_all_or_nothing_across_dies() {
        let ok = EnergyReading {
            unit: "mJ".into(),
            delta: 1_000,
        };
        assert_eq!(gpu_power_mw(std::slice::from_ref(&ok), 1_000), Some(1_000));
        // No channel: unobserved, never 0 W.
        assert_eq!(gpu_power_mw(&[], 1_000), None);
        // One die with an unknown unit poisons the sum (a half-Ultra is a silent lie).
        let bad_unit = EnergyReading {
            unit: "J".into(),
            delta: 1,
        };
        assert_eq!(gpu_power_mw(&[ok.clone(), bad_unit], 1_000), None);
        // A negative delta is a broken interface, not negative power.
        let negative = EnergyReading {
            unit: "mJ".into(),
            delta: -5,
        };
        assert_eq!(gpu_power_mw(&[ok.clone(), negative], 1_000), None);
        assert_eq!(gpu_power_mw(&[ok], 0), None, "zero-length interval");
    }

    #[test]
    fn negative_residency_ticks_blank_util_and_clock() {
        let raw = vec![("OFF".to_string(), 10i64), ("P1".to_string(), -1)];
        assert_eq!(residencies_from_raw(&raw), None);
        let c = tier_c_reading(&[], &[raw], &[500], 1_000);
        assert_eq!(c, TierCReading::default(), "every Tier C field None");
    }

    #[test]
    fn blind_residency_interval_is_no_clock_not_zero_mhz() {
        let zeros = vec![("OFF".to_string(), 0u64), ("P1".to_string(), 0)];
        assert_eq!(weighted_freq_mhz(&zeros, &[500]), None);
        let c = tier_c_reading(
            &[],
            &[vec![("OFF".to_string(), 0i64), ("P1".to_string(), 0)]],
            &[500],
            1_000,
        );
        assert_eq!(c.residency_util_pct, None);
        assert_eq!(c.freq_mhz, None);
    }

    #[test]
    fn down_state_is_idle_like_macmon() {
        assert!(is_idle_state("DOWN"));
        let states = vec![("DOWN".to_string(), 500u64), ("P1".to_string(), 500)];
        assert_eq!(util_pct_from_residency(&states), Some(50.0));
    }

    #[test]
    fn source_caveat_joins_private_labels_only_when_a_private_tier_is_live() {
        // Tier A only: exactly the old label, nothing about private interfaces.
        assert_eq!(source_caveat(Some(true), false, false), MEM_TOTAL_CAVEAT);
        // Tier B live: private-interface caveat, memory-used label, unverified note.
        let b = source_caveat(Some(true), true, false);
        assert!(b.starts_with(MEM_TOTAL_CAVEAT), "{b}");
        assert!(b.contains(SOURCE_CAVEAT), "{b}");
        assert!(b.contains(MEM_USED_CAVEAT_UNIFIED), "{b}");
        assert!(b.contains("not VRAM"), "{b}");
        assert!(b.contains(UNVERIFIED_NOTE), "{b}");
        // Tier C only: no memory-used label (Tier C reports no memory).
        let c = source_caveat(None, false, true);
        assert!(
            c.contains(SOURCE_CAVEAT) && c.contains(UNVERIFIED_NOTE),
            "{c}"
        );
        assert!(!c.contains("memory used"), "{c}");
        // Hardware said "not unified": no unified-memory claim anywhere.
        let d = source_caveat(Some(false), true, true);
        assert!(!d.contains("unified"), "{d}");
        assert!(d.contains(MEM_USED_CAVEAT_SYSTEM), "{d}");
    }

    /// macOS-only, REAL backend (design §4.5): runs on the macos-15 paravirt runner in CI
    /// and on a real Apple Silicon Mac via `cargo test -p gpuviewer-core --lib
    /// apple_backend_real -- --nocapture`. It asserts honest OUTCOMES, never hardware
    /// values: every reading is `None` or inside its physical range, nothing panics, and
    /// the caveat matches what answered. It also PRINTS everything it read (`stat|…`
    /// lines in the fixture form, then one line per tick) so the CI log is ground truth
    /// that can be committed as a fixture.
    #[cfg(all(feature = "apple", target_os = "macos"))]
    #[test]
    fn apple_backend_real_readings_are_honest() {
        use crate::backend::GpuBackend;
        let Ok(mut b) = AppleBackend::init() else {
            // No Metal device (headless CI oddity): absence is a normal outcome — the
            // registry would skip to the mock. Nothing further to assert.
            println!("apple-ci|no Metal device — backend skipped");
            return;
        };
        let devs = b.devices();
        assert_eq!(devs.len(), 1, "Apple Silicon has exactly one GPU");
        assert!(devs[0].0.starts_with("apple:"));

        let info = b.static_info(&devs[0]).expect("static info for own device");
        let (tier_b, tier_c) = b.private_tiers_live();
        println!(
            "apple-ci|device|{}|{}|unified={:?}|budget={:?}|tier_b={tier_b}|tier_c={tier_c}|max_clock={:?}",
            info.name,
            info.id,
            b.unified_memory(),
            info.mem_total_bytes,
            info.max_sm_clock_mhz
        );
        assert!(!info.name.is_empty(), "paravirt device still has a name");
        assert_eq!(
            info.process_hint.as_deref(),
            Some(PROCESS_HINT),
            "the OS-prohibition explainer must always ship"
        );
        let caveat = info
            .source_caveat
            .clone()
            .expect("Apple always ships a caveat");
        assert_eq!(caveat, source_caveat(b.unified_memory(), tier_b, tier_c));
        if tier_b || tier_c {
            assert!(caveat.contains(SOURCE_CAVEAT), "{caveat}");
            assert!(caveat.contains(UNVERIFIED_NOTE), "{caveat}");
        }
        if let Some(max) = info.max_sm_clock_mhz {
            assert!((1..=10_000).contains(&max), "DVFS max {max} MHz");
        }

        match b.raw_perf_stats() {
            Some(pairs) => {
                for (k, v) in &pairs {
                    println!("stat|{k}|{v}");
                }
            }
            None => println!("apple-ci|no PerformanceStatistics dictionary"),
        }

        for tick in 0..3 {
            if tick > 0 {
                std::thread::sleep(std::time::Duration::from_millis(1_000));
            }
            let s = b
                .refresh_dynamic(&devs[0])
                .expect("dynamic refresh never errors");
            let engines = s.engines.as_ref().map(|e| {
                e.iter()
                    .map(|x| format!("{}={}", x.name, x.pct))
                    .collect::<Vec<_>>()
            });
            println!(
                "apple-ci|tick={tick}|util={:?}|engines={engines:?}|mem_used={:?}|power_mw={:?}|clock_mhz={:?}",
                s.util_pct, s.mem_used_bytes, s.power_mw, s.sm_clock_mhz
            );
            assert!(s.ts_ms > 0);
            if let Some(u) = s.util_pct {
                assert!(u.is_finite() && (0.0..=100.0).contains(&u), "util {u}");
            }
            if let Some(engines) = &s.engines {
                assert!(
                    !engines.is_empty(),
                    "no engines is None, never an empty list"
                );
                for e in engines {
                    assert!(e.name == "Renderer" || e.name == "Tiler", "{}", e.name);
                    assert!(e.pct.is_finite() && (0.0..=100.0).contains(&e.pct), "{e:?}");
                }
            }
            if let Some(m) = s.mem_used_bytes {
                assert!(m > 0 && m < (1u64 << 40), "mem_used {m}");
            }
            if let Some(p) = s.power_mw {
                assert!(p < 500_000, "GPU power {p} mW is beyond any Apple SoC");
            }
            if let Some(f) = s.sm_clock_mhz {
                assert!(f <= 10_000, "clock {f} MHz");
                if let Some(max) = info.max_sm_clock_mhz {
                    assert!(f <= max, "weighted clock {f} above the DVFS max {max}");
                }
            }
            if tick == 0 {
                // Tier C is an interval measurement: the first tick has no interval.
                assert_eq!(s.power_mw, None, "first tick cannot have a power delta");
                assert_eq!(s.sm_clock_mhz, None, "first tick cannot have residency");
            }
            // Never filled on macOS without a public source (§4.4).
            assert!(s.temp_c.is_none() && s.fan_pct.is_none());
            assert!(s.energy_mj.is_none() && s.mem_clock_mhz.is_none());
            // Throttle is unobservable on this source: None, never an asserted all-false.
            assert_eq!(s.throttle, None);

            // The CI guest, as captured 2026-08-09 (design addendum): Tier B memory is
            // readable, utilization keys and every Tier C GPU channel are absent. If the
            // runner image changes, recapture and tighten to the new reality (§4.5).
            if info.name.contains("Paravirtual") {
                assert!(
                    tier_b,
                    "the guest's IOAccelerator publishes PerformanceStatistics"
                );
                assert!(!tier_c, "the guest exposes no GPU IOReport channels");
                assert!(
                    s.mem_used_bytes.is_some(),
                    "guest In use system memory reads"
                );
                assert_eq!(s.util_pct, None, "guest has no utilization source");
                assert_eq!(s.power_mw, None);
                assert_eq!(s.sm_clock_mhz, None);
            }
        }

        let procs = b.refresh_processes(&devs[0]).expect("process refresh");
        assert!(procs.is_empty(), "per-process is OS-prohibited on macOS");

        // Wrong device id is DeviceNotFound, not a panic or a wrong device's data.
        let bogus = crate::model::DeviceId("apple:not-this-one".into());
        assert!(b.static_info(&bogus).is_err());
        assert!(b.refresh_dynamic(&bogus).is_err());
    }
}

/// Break-it: fixed-seed randomized inputs over the pure IOReport / PerformanceStatistics
/// layer. Invariants: never panic; utilizations are `None` or finite 0..=100; byte
/// counts never saturate into a fabricated u64::MAX.
#[cfg(test)]
mod fuzz {
    use super::parse::*;
    use crate::fuzz::{assert_pct, Rng};

    #[test]
    fn ioreport_text_parsers_never_panic() {
        let mut rng = Rng::new(0x10E);
        let real = "channel|Energy Model|GPU Energy|GPU Energy|mJ\n\
                    state|OFF|100\nstate|P1|50\nstat|Device Utilization %|42\n\
                    00 00 00 00 00 00 00 00 # off row\n";
        for _ in 0..30_000 {
            let t = if rng.chance(2) {
                rng.text(80)
            } else {
                rng.mutate(real)
            };
            let _ = parse_channels(&t);
            let _ = parse_states(&t);
            let _ = parse_hex(&t);
            let pairs = parse_perf_stat_lines(&t);
            let p = perf_stats_from_pairs(&pairs);
            assert_pct(p.device_util_pct, &t);
            let _ = energy_unit(&t);
            let _ = parse_voltage_states(&rng.bytes(200));
        }
    }

    #[test]
    fn tier_b_and_c_maths_stay_in_range() {
        let mut rng = Rng::new(0x7135);
        let keys = [
            "Device Utilization %",
            "Renderer Utilization %",
            "Tiler Utilization %",
            "In use system memory",
            "Alloc system memory",
        ];
        for _ in 0..30_000 {
            let pairs: Vec<(String, f64)> = (0..rng.below(6))
                .map(|_| (rng.pick(&keys).to_string(), rng.f64_any()))
                .collect();
            let p = perf_stats_from_pairs(&pairs);
            assert_pct(p.device_util_pct, &pairs);
            assert_pct(p.renderer_util_pct, &pairs);
            assert_pct(p.tiler_util_pct, &pairs);
            for b in [p.in_use_system_memory_bytes, p.alloc_system_memory_bytes] {
                assert_ne!(
                    b,
                    Some(u64::MAX),
                    "a saturated cast is not a reading: {pairs:?}"
                );
            }
            let names = ["OFF", "DOWN", "IDLE", "P1", "P2", "P3", "P15"];
            let dies: Vec<Vec<(String, i64)>> = (0..rng.below(3))
                .map(|_| {
                    (0..rng.below(6))
                        .map(|_| (rng.pick(&names).to_string(), rng.next() as i64))
                        .collect()
                })
                .collect();
            let energy: Vec<EnergyReading> = (0..rng.below(3))
                .map(|_| EnergyReading {
                    unit: rng.pick(&["mJ", "uJ", "nJ", "J", ""]).to_string(),
                    delta: rng.next() as i64,
                })
                .collect();
            let dvfs: Vec<u32> = (0..rng.below(6)).map(|_| rng.next() as u32).collect();
            let c = tier_c_reading(&energy, &dies, &dvfs, rng.u64_edge());
            assert_pct(c.residency_util_pct, &dies);
            let comb = combine(Some(&p), Some(&c));
            assert_pct(comb.util_pct, &(pairs, dies));
            let _ = power_mw_from_energy(rng.u64_edge(), EnergyUnit::Nanojoules, rng.u64_edge());
        }
    }
}
