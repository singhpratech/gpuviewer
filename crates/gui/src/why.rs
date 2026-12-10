//! "Why it's slow": the banner over the readings and the badge on each device card.
//!
//! The two-tier contract applies verbatim: a throttle reason the driver ASSERTS is a
//! FACT; a slow PCIe link or a VRAM time-to-full is an inference and says LIKELY; a source
//! that cannot observe throttling says exactly that instead of reading as "all clear".

use crate::fmt::{self, Units};
use crate::live::Device;
use gpuviewer_core::{session, ThrottleReasons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Critical,
    Warning,
    Info,
    Calm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    Fact,
    Likely,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhyKind {
    Lost,
    Throttle,
    PcieBelowMax,
    VramPressure,
    IdleBackoff,
    Unobservable,
    Clear,
    NoData,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Why {
    pub kind: WhyKind,
    pub level: Level,
    pub basis: Basis,
    pub headline: String,
    /// The compact form the chart's "why" pill shows ("Thermal throttling since
    /// 02:14:31 · clocks −28%"); the headline and detail are one hover away.
    pub short: String,
    pub detail: String,
    /// The provenance chip: "FACT · driver throttle bit", "LIKELY · …".
    pub chip: String,
    /// Where "Rewind to onset" goes.
    pub onset_ms: Option<u64>,
}

/// The PCIe-link inference's load rule (same as `events.rs` `pcie_link_events`): ≥50%
/// busy, unbroken, for a minute.
/// The constants ARE the engine's (`core::session` re-exports them), so the pill can
/// never apply a different rule than the event it summarizes.
pub const PCIE_LOAD_PCT: f32 = session::PCIE_BUSY_UTIL_PCT;
pub const PCIE_LOAD_MS: u64 = session::PCIE_DEGRADED_MIN_MS;
/// VRAM-pressure rule (the engine's `vram_pressure` thresholds).
pub const VRAM_FRAC: f64 = session::VRAM_PRESSURE_FRAC;
pub const VRAM_SLOPE_PER_MIN: f64 = session::VRAM_MIN_SLOPE_BYTES_PER_MIN;

/// Assess one device. `cadence_ms` is the observed frame cadence, `interval_ms` the
/// configured one (their ratio is the idle backoff).
pub fn assess(d: &Device, cadence_ms: Option<u64>, interval_ms: u64, units: Units) -> Why {
    if d.is_lost() {
        let since = d
            .lost_since
            .map(|t| format!(" since {}", fmt::clock(t)))
            .unwrap_or_default();
        return Why {
            kind: WhyKind::Lost,
            level: Level::Critical,
            basis: Basis::Fact,
            headline: format!("This GPU stopped answering{since}"),
            short: format!("Stopped answering{since}"),
            detail: "No samples are arriving from the driver; the last values are frozen. \
                     The cause (driver reset, unplug, library failure) is not asserted."
                .into(),
            chip: "FACT · no answer from the driver".into(),
            onset_ms: d.lost_since,
        };
    }
    let Some(s) = d.latest() else {
        return Why {
            kind: WhyKind::NoData,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: "Waiting for the first reading".into(),
            short: "Waiting for the first reading".into(),
            detail: "No sample has arrived from this device yet.".into(),
            chip: "no data yet".into(),
            onset_ms: None,
        };
    };

    if let (Some(t), Some(onset)) = (s.throttle.filter(|t| t.any()), d.throttle_since) {
        let reasons = t.labels().join(" + ");
        let mut parts = Vec::new();
        let mut short = format!(
            "{} throttling since {}",
            capitalize(&reasons),
            fmt::clock(onset)
        );
        if let (Some(was), Some(now)) = (d.clock_before_throttle, s.sm_clock_mhz) {
            if was > 0 {
                let delta = (now as f64 - was as f64) / was as f64 * 100.0;
                short.push_str(&format!(
                    " · clocks {}{:.0}%",
                    if delta < 0.0 { "−" } else { "+" },
                    delta.abs()
                ));
                parts.push(format!(
                    "SM clock {was} → {now} MHz ({}{:.0}%)",
                    if delta < 0.0 { "−" } else { "+" },
                    delta.abs()
                ));
            }
        } else if let Some(now) = s.sm_clock_mhz {
            parts.push(format!("SM clock {now} MHz"));
        }
        let mut temps = Vec::new();
        if let Some(c) = s.temp_c {
            temps.push(format!(
                "{} {}",
                gpuviewer_core::readings::temp_label(
                    d.info.backend.as_deref().unwrap_or(""),
                    d.info.vendor()
                ),
                units.temp(c)
            ));
        }
        if let Some(c) = s.temp_junction_c {
            temps.push(format!("junction {}", units.temp(c)));
        }
        if !temps.is_empty() {
            parts.push(temps.join(", "));
        }
        if t.thermal {
            if let Some(sd) = d.info.temp_slowdown_c {
                parts.push(format!("slowdown at {}", units.temp(sd)));
            }
        }
        if t.power_cap {
            if let (Some(p), Some(l)) = (s.power_mw, s.power_limit_mw) {
                parts.push(format!(
                    "power {} at enforced limit {}",
                    fmt::watts(p),
                    fmt::watts(l)
                ));
            }
        }
        return Why {
            kind: WhyKind::Throttle,
            level: if t.thermal || t.hw_slowdown {
                Level::Critical
            } else {
                Level::Warning
            },
            basis: Basis::Fact,
            headline: format!(
                "Why it's slow: {reasons} throttling since {}",
                fmt::clock(onset)
            ),
            short,
            detail: parts.join(" · "),
            chip: "FACT · driver throttle bit".into(),
            onset_ms: Some(onset),
        };
    }

    if let (Some(gen), Some(max)) = (s.pcie_gen, d.info.pcie_max_gen) {
        if gen < max {
            if let Some(since) = sustained_load_since(d, s.ts_ms) {
                let width = s.pcie_width.map(|w| format!(" x{w}")).unwrap_or_default();
                return Why {
                    kind: WhyKind::PcieBelowMax,
                    level: Level::Warning,
                    basis: Basis::Likely,
                    headline: format!(
                        "Likely held back by the PCIe link: Gen{gen}{width} under load (supports Gen{max})"
                    ),
                    short: format!(
                        "Likely PCIe-limited: Gen{gen}{width} under load, max Gen{max}"
                    ),
                    detail: "Busy ≥50% for a minute with the link below its maximum generation. \
                             Width is shown, never judged. A riser, loose seat or signal \
                             integrity are the usual causes — none is asserted."
                        .into(),
                    chip: "LIKELY · link generation below max".into(),
                    onset_ms: Some(since),
                };
            }
        }
    }

    if let (Some(used), Some(total)) = (s.mem_used_bytes, d.mem_total) {
        let frac = used as f64 / total.max(1) as f64;
        if frac >= VRAM_FRAC {
            if let Some(slope) = d
                .vram_slope_per_min(180_000)
                .filter(|&v| v >= VRAM_SLOPE_PER_MIN)
            {
                let eta_min = (total.saturating_sub(used)) as f64 / slope;
                return Why {
                    kind: WhyKind::VramPressure,
                    level: Level::Warning,
                    basis: Basis::Likely,
                    headline: format!(
                        "VRAM {:.0}% and climbing; likely full in about {}",
                        frac * 100.0,
                        fmt::dur((eta_min * 60_000.0) as u64)
                    ),
                    short: format!(
                        "VRAM {:.0}% and climbing · likely full in ~{}",
                        frac * 100.0,
                        fmt::dur((eta_min * 60_000.0) as u64)
                    ),
                    detail: format!(
                        "+{}/min over the last 3 minutes, extrapolated linearly — an \
                         allocation pattern change would move this estimate.",
                        units.bytes(slope as u64)
                    ),
                    chip: "LIKELY · linear extrapolation".into(),
                    onset_ms: None,
                };
            }
        }
    }

    let idle = s.util_pct.is_some_and(|u| u < 5.0);
    if let Some(c) = cadence_ms {
        if idle && c * 2 >= interval_ms * 3 {
            return Why {
                kind: WhyKind::IdleBackoff,
                level: Level::Info,
                basis: Basis::Fact,
                headline: format!("Idle — sampling every {} to save power", fmt::dur(c)),
                short: format!("Idle · sampling every {}", fmt::dur(c)),
                detail: "Every GPU has been idle for a minute, so the collector stretched its \
                         cadence (polling keeps GPUs awake). Any activity snaps it back."
                    .into(),
                chip: "FACT · observed cadence".into(),
                onset_ms: None,
            };
        }
    }

    if s.throttle.is_none() {
        return Why {
            kind: WhyKind::Unobservable,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: "Throttling is not observable on this source".into(),
            short: "Throttling not observable here".into(),
            detail: d.info.source_caveat.clone().unwrap_or_else(|| {
                "This driver does not report throttle reasons, so a slowdown can be \
                 neither ruled in nor out here."
                    .into()
            }),
            chip: "throttle: not observable".into(),
            onset_ms: None,
        };
    }
    Why {
        kind: WhyKind::Clear,
        level: Level::Calm,
        basis: Basis::Fact,
        headline: "Nothing is holding this GPU back right now".into(),
        short: "No throttle reason active".into(),
        detail: "The driver reports no active throttle reason.".into(),
        chip: "FACT · throttle bits clear".into(),
        onset_ms: None,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// When the device has been ≥[`PCIE_LOAD_PCT`] busy without a break for at least
/// [`PCIE_LOAD_MS`] up to `now`, the start of that run; else `None`.
fn sustained_load_since(d: &Device, now: u64) -> Option<u64> {
    let mut start = None;
    for s in d.series.iter().rev() {
        match s.util_pct {
            Some(u) if u >= PCIE_LOAD_PCT => start = Some(s.ts_ms),
            _ => break,
        }
    }
    start.filter(|&t| now.saturating_sub(t) >= PCIE_LOAD_MS)
}

/// The short card badge for a verdict (`None` = nothing worth a badge). A throttle
/// verdict uses the TUI's ranked text from the asserted bits (`throttle`, the sample the
/// verdict was assessed on): "HW SLOWDOWN +1", never a guess parsed from the headline.
pub fn badge(w: &Why, throttle: Option<&ThrottleReasons>) -> Option<String> {
    match w.kind {
        WhyKind::Lost => Some("LOST".into()),
        WhyKind::Throttle => Some(
            throttle
                .and_then(session::throttle_badge)
                .unwrap_or_else(|| "THROTTLING".into()),
        ),
        WhyKind::PcieBelowMax => Some("PCIe BELOW MAX · likely".into()),
        WhyKind::VramPressure => Some("VRAM FILLING · likely".into()),
        WhyKind::IdleBackoff => Some("IDLE · low-power cadence".into()),
        WhyKind::Unobservable | WhyKind::Clear | WhyKind::NoData => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::tests::{frame, sample};
    use crate::live::LiveModel;

    fn model_with(samples: impl IntoIterator<Item = gpuviewer_core::DynamicSample>) -> LiveModel {
        let mut m = LiveModel::default();
        for s in samples {
            m.fold_frame(frame(s.ts_ms, Some(s), Some(vec![])));
        }
        m
    }

    /// The card badge ranks the asserted bits like the TUI's overview: a hardware
    /// slowdown beside a power cap reads "HW SLOWDOWN +1" — it used to read "POWER CAP",
    /// parsed from the headline, hiding the louder cause and the second bit.
    #[test]
    fn the_card_badge_ranks_the_asserted_bits_like_the_tui() {
        let m = model_with([sample(0, 95.0, Some(true), 1800)]);
        let w = assess(&m.devices[0], Some(1000), 1000, Units::default());
        assert_eq!(w.kind, WhyKind::Throttle);
        let t = ThrottleReasons {
            hw_slowdown: true,
            power_cap: true,
            ..Default::default()
        };
        assert_eq!(badge(&w, Some(&t)).as_deref(), Some("HW SLOWDOWN +1"));
        assert_eq!(badge(&w, None).as_deref(), Some("THROTTLING"));
    }

    #[test]
    fn observed_throttle_is_a_fact_with_clock_drop() {
        let mut v: Vec<_> = (0..30)
            .map(|i| sample(i * 1000, 95.0, Some(false), 2520))
            .collect();
        let mut hot = sample(30_000, 95.0, Some(true), 1815);
        hot.temp_c = Some(83.0);
        v.push(hot);
        let mut m = model_with(v);
        m.devices[0].info.temp_slowdown_c = Some(87.0);
        let w = assess(&m.devices[0], Some(1000), 1000, Units::default());
        assert_eq!(
            (w.kind, w.basis, w.level),
            (WhyKind::Throttle, Basis::Fact, Level::Critical)
        );
        assert!(
            w.headline.contains("thermal throttling since"),
            "{}",
            w.headline
        );
        assert!(w.detail.contains("2520 → 1815 MHz (−28%)"), "{}", w.detail);
        assert!(
            w.short.starts_with("Thermal throttling since") && w.short.ends_with("· clocks −28%"),
            "{}",
            w.short
        );
        assert!(w.detail.contains("slowdown at 87 °C"), "{}", w.detail);
        assert_eq!(w.onset_ms, Some(30_000));
        assert_eq!(
            badge(&w, m.devices[0].latest().and_then(|s| s.throttle.as_ref())).as_deref(),
            Some("THERMAL THROTTLE")
        );
    }

    #[test]
    fn unobservable_throttle_never_reads_as_clear() {
        let m = model_with([sample(0, 95.0, None, 2000)]);
        let w = assess(&m.devices[0], None, 1000, Units::default());
        assert_eq!(w.kind, WhyKind::Unobservable);
        assert!(badge(&w, None).is_none());
        let m = model_with([sample(0, 95.0, Some(false), 2000)]);
        assert_eq!(
            assess(&m.devices[0], None, 1000, Units::default()).kind,
            WhyKind::Clear
        );
    }

    #[test]
    fn pcie_below_max_is_likely_and_needs_sustained_load() {
        let mk = |n: u64, util: f32| {
            let mut m = model_with((0..n).map(|i| {
                let mut s = sample(i * 1000, util, Some(false), 2000);
                s.pcie_gen = Some(1);
                s.pcie_width = Some(8);
                s
            }));
            m.devices[0].info.pcie_max_gen = Some(4);
            m
        };
        let w = assess(&mk(62, 90.0).devices[0], Some(1000), 1000, Units::default());
        assert_eq!((w.kind, w.basis), (WhyKind::PcieBelowMax, Basis::Likely));
        assert!(w.headline.contains("Gen1 x8") && w.headline.starts_with("Likely"));
        // Too short a load run, or idle (links downclock at idle by design): no claim.
        assert_eq!(
            assess(&mk(30, 90.0).devices[0], Some(1000), 1000, Units::default()).kind,
            WhyKind::Clear
        );
        assert_eq!(
            assess(&mk(62, 3.0).devices[0], Some(1000), 1000, Units::default()).kind,
            WhyKind::Clear
        );
    }

    #[test]
    fn vram_pressure_and_idle_backoff() {
        let total: u64 = 16 << 30;
        let mut m = model_with((0..181u64).map(|i| {
            let mut s = sample(i * 1000, 80.0, Some(false), 2000);
            s.mem_used_bytes = Some((total as f64 * 0.86) as u64 + i * 2 * 1024 * 1024);
            s
        }));
        m.devices[0].mem_total = Some(total);
        let w = assess(&m.devices[0], Some(1000), 1000, Units::default());
        assert_eq!((w.kind, w.basis), (WhyKind::VramPressure, Basis::Likely));
        assert!(
            w.headline.contains("likely full in about"),
            "{}",
            w.headline
        );

        let m = model_with([sample(0, 1.0, Some(false), 210)]);
        let w = assess(&m.devices[0], Some(5000), 1000, Units::default());
        assert_eq!(w.kind, WhyKind::IdleBackoff);
        assert!(w.headline.contains("every 5s"), "{}", w.headline);
        // At the normal cadence an idle GPU is just clear.
        assert_eq!(
            assess(&m.devices[0], Some(1000), 1000, Units::default()).kind,
            WhyKind::Clear
        );
    }

    #[test]
    fn lost_beats_everything() {
        let mut m = model_with([sample(0, 95.0, Some(true), 1000)]);
        m.devices[0].lost_since = Some(5000);
        let w = assess(&m.devices[0], None, 1000, Units::default());
        assert_eq!((w.kind, w.level), (WhyKind::Lost, Level::Critical));
        assert_eq!(badge(&w, None).as_deref(), Some("LOST"));
    }
}
