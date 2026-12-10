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
    c.group == "GPU Stats" && c.subgroup == "GPU Performance States" && c.channel.contains("GPUPH")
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
