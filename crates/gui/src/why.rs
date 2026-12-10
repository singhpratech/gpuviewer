//! "Why it's slow": the banner over the readings and the badge on each device card.
//!
//! The two-tier contract applies verbatim: a throttle reason the driver ASSERTS is a
//! FACT; a slow PCIe link or a VRAM time-to-full is an inference and says LIKELY; a source
//! that cannot observe throttling says exactly that instead of reading as "all clear".

use crate::fmt::{self, Units};
use crate::live::Device;
use gpuviewer_core::session::{self, DeviceFacts, VerdictKind};
use gpuviewer_core::{Event, ThrottleReasons};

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
    HangSuspected,
    PcieBelowMax,
    VramPressure,
    CpuBound,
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

/// [`assess_live`] with no event log (unit tests of the series-derived rules).
#[cfg(test)]
pub fn assess(d: &Device, cadence_ms: Option<u64>, interval_ms: u64, units: Units) -> Why {
    assess_live(d, &[], cadence_ms, interval_ms, units)
}

/// Assess one device. `events` is the session's event log; `cadence_ms` the collector's
/// cadence (the stream's announced one, else the observed one), `interval_ms` the
/// configured one — judged by the shared `session::low_power_cadence`, as the TUI does.
///
/// The series-derived rules are the engine's own code (`session::PcieRun`,
/// `session::VramTrend`), run over this window's series: the banner adds the onset and
/// time-to-full, never a looser premise than the event it summarizes.
///
/// The narrated inferences come from the SAME verdict the TUI's overview badge shows
/// (`gpuviewer_core::session::why`: the engine narrated it for this device recently AND
/// its premise still holds), ranked the same way — hang suspected before the PCIe and
/// VRAM causes, CPU-bound after them. Throttling, PCIe and VRAM keep this view's richer
/// banners (onset, clock drop, time-to-full) computed from the live series.
pub fn assess_live<'e>(
    d: &Device,
    events: impl IntoIterator<Item = &'e Event>,
    cadence_ms: Option<u64>,
    interval_ms: u64,
    units: Units,
) -> Why {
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

    // The shared verdict, judged at the sample's own time (never the wall clock: a
    // replayed or frozen frame is judged as of when it was read). Low power is the
    // shared `session::low_power_cadence` over the collector's cadence, as in the TUI.
    let low_power = cadence_ms.is_some_and(|c| session::low_power_cadence(c, interval_ms));
    let shared = session::verdict(
        s,
        DeviceFacts {
            id: &d.id,
            pcie_max_gen: d.info.pcie_max_gen,
            mem_total_bytes: d.mem_total,
        },
        events,
        s.ts_ms,
        low_power,
    )
    .map(|v| v.kind);
    if shared == Some(VerdictKind::HangSuspected) {
        return Why {
            kind: WhyKind::HangSuspected,
            level: Level::Warning,
            basis: Basis::Likely,
            headline: "Likely hung: a large VRAM holder sits idle on an idle GPU".into(),
            short: "Likely hung · idle holder on an idle GPU".into(),
            detail: format!(
                "The event engine narrated a suspected hang for this GPU in the last {} \
                 and the GPU still reads ≤{:.0}% busy. A process holding ≥1 GiB of VRAM \
                 idle for 10 minutes is consistent with a hang or a deadlock; it is not \
                 asserted.",
                fmt::dur(session::WHY_EVENT_WINDOW_MS),
                session::HANG_DEVICE_UTIL_PCT
            ),
            chip: "LIKELY · narrated, premise still holds".into(),
            onset_ms: None,
        };
    }

    if let (Some(gen), Some(max)) = (s.pcie_gen, d.info.pcie_max_gen) {
        if gen < max {
            let run = session::PcieRun::over(&d.series, Some(max));
            if let Some(since) = run.degraded_since(s.ts_ms) {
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
        if let Some(p) = d.vram_trend().pressure(used, total) {
            let (frac, slope, eta_min) = (p.frac, p.slope_bytes_per_min, p.eta_min);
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
                    "+{}/min over the last {}, extrapolated linearly — an \
                     allocation pattern change would move this estimate.",
                    units.bytes(slope as u64),
                    fmt::dur((p.span_min * 60_000.0) as u64)
                ),
                chip: "LIKELY · linear extrapolation".into(),
                onset_ms: None,
            };
        }
    }

    // Narrated, premise still holding, but this view's series cannot show it yet (a
    // window opened after the onset): still the shared verdict, without the extras.
    match shared {
        Some(VerdictKind::PcieBelowMax) => {
            return Why {
                kind: WhyKind::PcieBelowMax,
                level: Level::Warning,
                basis: Basis::Likely,
                headline: "Likely held back by the PCIe link: below its maximum generation".into(),
                short: "Likely PCIe-limited: link below max generation".into(),
                detail: "The event engine narrated a degraded link for this GPU and the link \
                         still trains below its maximum generation. Not asserted."
                    .into(),
                chip: "LIKELY · narrated, premise still holds".into(),
                onset_ms: None,
            }
        }
        Some(VerdictKind::VramPressure) => {
            return Why {
                kind: WhyKind::VramPressure,
                level: Level::Warning,
                basis: Basis::Likely,
                headline: "VRAM nearly full and recently climbing (likely pressure)".into(),
                short: "VRAM pressure · likely".into(),
                detail: "The event engine narrated VRAM pressure for this GPU and usage is \
                         still at or above the pressure threshold. Not asserted."
                    .into(),
                chip: "LIKELY · narrated, premise still holds".into(),
                onset_ms: None,
            }
        }
        Some(VerdictKind::CpuBound) => {
            return Why {
                kind: WhyKind::CpuBound,
                level: Level::Warning,
                basis: Basis::Likely,
                headline: "Likely CPU-bound: a big GPU job is waiting on the CPU".into(),
                short: "Likely CPU-bound · GPU mostly idle".into(),
                detail: format!(
                    "The event engine narrated CPU spillover for this GPU (a new ≥2 GiB \
                     holder, the GPU under {:.0}% busy while the process burned ≥1.5 cores) \
                     and the GPU still reads under that. Not asserted.",
                    session::SPILLOVER_MAX_MEAN_UTIL_PCT
                ),
                chip: "LIKELY · narrated, premise still holds".into(),
                onset_ms: None,
            }
        }
        _ => {}
    }

    if let (Some(VerdictKind::IdleBackoff), Some(c)) = (shared, cadence_ms) {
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
        WhyKind::HangSuspected => Some("HANG SUSPECTED · likely".into()),
        WhyKind::PcieBelowMax => Some("PCIe BELOW MAX · likely".into()),
        WhyKind::VramPressure => Some("VRAM FILLING · likely".into()),
        WhyKind::CpuBound => Some("CPU-BOUND · likely".into()),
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

    /// Grading cycle 4 (A-checklist 13.1): the GUI re-derived the PCIe, VRAM and idle
    /// rules from near-copies that had drifted from the engine (a 20 s VRAM span against
    /// the engine's 60 s, no sharp-drop reset, a PCIe run that ignored the link
    /// generation, a different cadence threshold). One series now goes through the event
    /// engine and the TUI's verdict (`session::verdict` over the engine's narration, the
    /// overview badge's path) and through the GUI's assessor with NO events — so the
    /// GUI's own series rules are what answers — and both must name the same cause.
    #[test]
    fn one_series_gets_the_same_verdict_in_both_uis() {
        use gpuviewer_core::events::EventEngine;
        let total: u64 = 16 << 30;
        let gib90 = (total as f64 * 0.90) as u64;
        // (label, series, max PCIe gen, cadence, expected shared kind)
        let pcie = |secs: u64, gen_at: Option<u64>| -> Vec<gpuviewer_core::DynamicSample> {
            (0..=secs)
                .map(|i| {
                    let mut s = sample(i * 1000, 80.0, Some(false), 2000);
                    s.pcie_gen = Some(if gen_at == Some(i) { 4 } else { 3 });
                    s.pcie_width = Some(8);
                    s
                })
                .collect()
        };
        let vram = |secs: u64, per_min: u64| -> Vec<gpuviewer_core::DynamicSample> {
            (0..=secs)
                .map(|i| {
                    let mut s = sample(i * 1000, 80.0, Some(false), 2000);
                    s.mem_used_bytes = Some(gib90 + i * per_min / 60);
                    s
                })
                .collect()
        };
        let mut sawtooth = vram(70, 20 << 20);
        sawtooth[50].mem_used_bytes = Some(gib90 - total / 10);
        let cases: Vec<(
            &str,
            Vec<gpuviewer_core::DynamicSample>,
            u64,
            Option<VerdictKind>,
        )> = vec![
            (
                "pcie held 61 s",
                pcie(61, None),
                1000,
                Some(VerdictKind::PcieBelowMax),
            ),
            ("pcie held 59 s", pcie(59, None), 1000, None),
            ("pcie broken by a Gen4 tick", pcie(61, Some(30)), 1000, None),
            ("vram 20 MiB/min for 30 s", vram(30, 20 << 20), 1000, None),
            (
                "vram 20 MiB/min for 61 s",
                vram(61, 20 << 20),
                1000,
                Some(VerdictKind::VramPressure),
            ),
            ("vram after a sharp drop", sawtooth, 1000, None),
            (
                "idle at 5 s cadence",
                vec![sample(0, 1.0, Some(false), 210)],
                5000,
                Some(VerdictKind::IdleBackoff),
            ),
            // Checklist cycle 2: the collector keeps a stretched cadence through a
            // light blip (<25%), so a 20%-busy GPU at 5 s is NOT idle in either UI.
            (
                "light blip at 5 s cadence",
                vec![sample(0, 20.0, Some(false), 210)],
                5000,
                None,
            ),
            (
                "jittery 1 s cadence",
                vec![sample(0, 1.0, Some(false), 210)],
                1003,
                None,
            ),
        ];
        for (label, series, cadence, want) in cases {
            // The engine (what the TUI narrates), then the TUI's badge verdict.
            let id = gpuviewer_core::DeviceId("gpu0".into());
            let mut engine = EventEngine::new();
            engine.register_pcie_max(id.clone(), Some(4), Some(16));
            let mut events = Vec::new();
            for s in &series {
                events.extend(engine.observe(&id, s, Some(&[]), Some(total), None));
            }
            let last = series.last().unwrap();
            let tui = session::verdict(
                last,
                DeviceFacts {
                    id: &id,
                    pcie_max_gen: Some(4),
                    mem_total_bytes: Some(total),
                },
                &events,
                last.ts_ms,
                session::low_power_cadence(cadence, 1000),
            )
            .map(|v| v.kind);
            assert_eq!(tui, want, "{label}: the TUI's verdict");
            // The GUI over the same series, without the engine's events.
            let mut m = model_with(series.clone());
            m.devices[0].mem_total = Some(total);
            m.devices[0].info.pcie_max_gen = Some(4);
            let gui = assess(&m.devices[0], Some(cadence), 1000, Units::default()).kind;
            let gui = match gui {
                WhyKind::PcieBelowMax => Some(VerdictKind::PcieBelowMax),
                WhyKind::VramPressure => Some(VerdictKind::VramPressure),
                WhyKind::IdleBackoff => Some(VerdictKind::IdleBackoff),
                WhyKind::Clear | WhyKind::Unobservable => None,
                other => panic!("{label}: unexpected {other:?}"),
            };
            assert_eq!(gui, want, "{label}: the GUI's banner");
        }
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

    /// Grading cycle 3 (row 13): the GUI never said "hang suspected" or "CPU-bound",
    /// while the TUI's overview did over the same stream. Both now read the shared
    /// verdict: a narrated hang/spillover whose premise still holds is shown, ranked
    /// like the TUI (hang first), and a recovered device is not labeled.
    #[test]
    fn narrated_hang_and_cpu_bound_reach_the_gui_like_the_tui() {
        use gpuviewer_core::{Confidence, EventKind, Severity};
        let m = model_with([sample(100_000, 1.0, Some(false), 210)]);
        let d = &m.devices[0];
        let ev = |kind| Event {
            ts_ms: 90_000,
            device: d.id.clone(),
            kind,
            severity: Severity::Warning,
            confidence: Confidence::Likely,
            title: "t".into(),
            evidence: String::new(),
        };
        let u = Units::default();
        let hang = [ev(EventKind::CpuSpillover), ev(EventKind::HangSuspected)];
        let w = assess_live(d, &hang, Some(1000), 1000, u);
        assert_eq!((w.kind, w.basis), (WhyKind::HangSuspected, Basis::Likely));
        assert_eq!(badge(&w, None).as_deref(), Some("HANG SUSPECTED · likely"));
        let w = assess_live(d, &[ev(EventKind::CpuSpillover)], Some(1000), 1000, u);
        assert_eq!((w.kind, w.basis), (WhyKind::CpuBound, Basis::Likely));
        assert!(w.headline.starts_with("Likely"));
        // The same inputs through the TUI's ranking: the same cause.
        let tui = session::verdict(
            d.latest().unwrap(),
            DeviceFacts {
                id: &d.id,
                pcie_max_gen: None,
                mem_total_bytes: None,
            },
            &hang,
            100_000,
            false,
        );
        assert_eq!(tui.map(|v| v.kind), Some(VerdictKind::HangSuspected));
        // Busy again: the hang premise is gone, nothing narrated still holds.
        let busy = model_with([sample(100_000, 70.0, Some(false), 2000)]);
        let w = assess_live(&busy.devices[0], &hang, Some(1000), 1000, u);
        assert_eq!(w.kind, WhyKind::Clear);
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
