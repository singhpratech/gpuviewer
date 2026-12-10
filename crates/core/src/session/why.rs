//! The one "why is this GPU slow" verdict both frontends show: the TUI's overview badge
//! and the GUI's device-card badge and banner. Before grading cycle 3 each frontend
//! ranked its own causes, and the GUI never said "hang suspected" or "CPU-bound" while
//! the TUI did, over the same stream.
//!
//! The ranking, first match wins:
//! 1. an ASSERTED throttle bit (Fact) — [`super::throttle_badge`]'s ranked text;
//! 2. hang suspected, 3. PCIe below its max generation, 4. VRAM pressure, 5. CPU-bound —
//!    each Likely, and each needs BOTH the event engine to have narrated it for this
//!    device within [`WHY_EVENT_WINDOW_MS`] AND its premise to still hold in the current
//!    sample (a stale narration never labels a recovered device);
//! 6. the low-power idle cadence (a Fact about the collector, not the workload) — only
//!    while the current sample also reads idle (util under [`super::IDLE_UTIL_PCT`], or
//!    no util reading at all: a util-less Intel iGPU's idleness is the collector's own
//!    fallback judgment, which the stretched cadence already reports). The collector
//!    keeps its stretched cadence through a light blip (<25%), so the cadence alone once
//!    labeled a 20%-busy GPU "idle".
//!
//! `throttle: None` (unobservable) yields no throttle verdict — never "not throttling".

use crate::events::{
    Event, EventKind, HANG_DEVICE_UTIL_PCT, SPILLOVER_MAX_MEAN_UTIL_PCT, VRAM_PRESSURE_FRAC,
};
use crate::model::{DeviceId, DynamicSample};

/// How far back an inference event may sit and still explain the current reading. The
/// longest-premised inference (HangSuspected) needs 600 s of unbroken idleness, so a
/// narration older than that cannot describe what is on screen now.
pub const WHY_EVENT_WINDOW_MS: u64 = 600_000;

/// What the verdict asserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictKind {
    Throttle,
    HangSuspected,
    PcieBelowMax,
    VramPressure,
    CpuBound,
    IdleBackoff,
}

impl VerdictKind {
    /// An inference (labeled "likely" everywhere it is shown).
    pub fn is_likely(self) -> bool {
        matches!(
            self,
            Self::HangSuspected | Self::PcieBelowMax | Self::VramPressure | Self::CpuBound
        )
    }
}

/// A verdict and its short badge text ("HW SLOWDOWN +1", "HANG suspected (likely)").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub kind: VerdictKind,
    pub badge: String,
}

/// The device facts a verdict's premises read.
#[derive(Clone, Copy, Debug)]
pub struct DeviceFacts<'a> {
    pub id: &'a DeviceId,
    pub pcie_max_gen: Option<u32>,
    pub mem_total_bytes: Option<u64>,
}

/// The verdict for one device's current `sample` (see the module docs for the rules).
/// `events` is the session's event log (any devices, any order); `now_ms` is the
/// renderer's clock; `low_power` = the collector stretched its cadence (the idle verdict
/// also needs the sample itself to read idle).
pub fn verdict<'e>(
    sample: &DynamicSample,
    dev: DeviceFacts<'_>,
    events: impl IntoIterator<Item = &'e Event>,
    now_ms: u64,
    low_power: bool,
) -> Option<Verdict> {
    if let Some(badge) = sample.throttle.as_ref().and_then(super::throttle_badge) {
        return Some(Verdict {
            kind: VerdictKind::Throttle,
            badge,
        });
    }
    let since = now_ms.saturating_sub(WHY_EVENT_WINDOW_MS);
    // One pass over the log: which inferences were narrated for this device recently.
    let mut narrated = Vec::new();
    for e in events {
        if e.ts_ms >= since && e.device == *dev.id && !narrated.contains(&e.kind) {
            narrated.push(e.kind);
        }
    }
    let util = sample.util_pct;
    let below_max_gen = sample
        .pcie_gen
        .zip(dev.pcie_max_gen)
        .is_some_and(|(g, max)| g < max);
    let vram_high = sample
        .mem_used_bytes
        .zip(dev.mem_total_bytes.filter(|t| *t > 0))
        .is_some_and(|(u, t)| u as f64 / t as f64 >= VRAM_PRESSURE_FRAC);
    // Each premise mirrors the event's own (events.rs) and must still hold NOW.
    let ranked = [
        (
            EventKind::HangSuspected,
            util.is_some_and(|u| u <= HANG_DEVICE_UTIL_PCT),
            VerdictKind::HangSuspected,
            "HANG suspected",
        ),
        (
            EventKind::PcieLinkDegraded,
            below_max_gen,
            VerdictKind::PcieBelowMax,
            "PCIe below max gen",
        ),
        (
            EventKind::VramPressure,
            vram_high,
            VerdictKind::VramPressure,
            "VRAM pressure",
        ),
        (
            EventKind::CpuSpillover,
            util.is_some_and(|u| f64::from(u) < SPILLOVER_MAX_MEAN_UTIL_PCT),
            VerdictKind::CpuBound,
            "CPU-bound",
        ),
    ];
    for (event, premise, kind, text) in ranked {
        if premise && narrated.contains(&event) {
            return Some(Verdict {
                kind,
                badge: format!("{text} (likely)"),
            });
        }
    }
    let reads_idle = util.is_none_or(|u| u < super::IDLE_UTIL_PCT);
    (low_power && reads_idle).then(|| Verdict {
        kind: VerdictKind::IdleBackoff,
        badge: "IDLE — low-power cadence".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Confidence, Severity};
    use crate::model::ThrottleReasons;

    fn ev(kind: EventKind, ts_ms: u64, dev: &str) -> Event {
        Event {
            ts_ms,
            device: DeviceId(dev.into()),
            kind,
            severity: Severity::Warning,
            confidence: Confidence::Likely,
            title: "t".into(),
            evidence: String::new(),
        }
    }

    fn facts(id: &DeviceId) -> DeviceFacts<'_> {
        DeviceFacts {
            id,
            pcie_max_gen: Some(4),
            mem_total_bytes: Some(100),
        }
    }

    #[test]
    fn the_ranking_and_every_premise_hold() {
        let id = DeviceId("a".into());
        let now = 1_000_000;
        let s = DynamicSample {
            ts_ms: now,
            util_pct: Some(1.0),
            pcie_gen: Some(3),
            mem_used_bytes: Some(90),
            throttle: Some(ThrottleReasons::default()),
            ..Default::default()
        };
        let all = [
            ev(EventKind::CpuSpillover, now - 10, "a"),
            ev(EventKind::VramPressure, now - 10, "a"),
            ev(EventKind::PcieLinkDegraded, now - 10, "a"),
            ev(EventKind::HangSuspected, now - 10, "a"),
        ];
        let v = |s: &DynamicSample, evs: &[Event], low: bool| {
            verdict(s, facts(&id), evs, now, low).map(|v| (v.kind, v.badge))
        };
        assert_eq!(
            v(&s, &all, true),
            Some((VerdictKind::HangSuspected, "HANG suspected (likely)".into()))
        );
        // The hang premise gone (device busy again): the next narrated cause whose
        // premise holds — PCIe (still below max gen under load).
        let busy = DynamicSample {
            util_pct: Some(60.0),
            ..s.clone()
        };
        assert_eq!(v(&busy, &all, false).unwrap().0, VerdictKind::PcieBelowMax);
        let gen_ok = DynamicSample {
            pcie_gen: Some(4),
            ..busy.clone()
        };
        assert_eq!(
            v(&gen_ok, &all, false).unwrap().0,
            VerdictKind::VramPressure
        );
        let vram_ok = DynamicSample {
            mem_used_bytes: Some(10),
            util_pct: Some(5.0),
            ..gen_ok.clone()
        };
        assert_eq!(v(&vram_ok, &all, false).unwrap().0, VerdictKind::CpuBound);
        // Another device's narration, or an old one, never labels this one.
        let other = [ev(EventKind::HangSuspected, now - 10, "b")];
        assert_eq!(v(&s, &other, false), None);
        let stale = [ev(
            EventKind::HangSuspected,
            now - WHY_EVENT_WINDOW_MS - 1,
            "a",
        )];
        assert_eq!(v(&s, &stale, false), None);
        // An asserted bit beats every inference; an unobservable one is no verdict.
        let thr = DynamicSample {
            throttle: Some(ThrottleReasons {
                thermal: true,
                ..Default::default()
            }),
            ..s.clone()
        };
        assert_eq!(v(&thr, &all, false).unwrap().0, VerdictKind::Throttle);
        let blind = DynamicSample {
            throttle: None,
            util_pct: Some(60.0),
            pcie_gen: Some(4),
            mem_used_bytes: Some(10),
            ..s.clone()
        };
        assert_eq!(v(&blind, &[], false), None);
        // A stretched cadence over a 60%-busy reading is not "idle" (the collector
        // snaps back next tick; the verdict must not run ahead of it).
        assert_eq!(v(&blind, &[], true), None);
        assert!(VerdictKind::CpuBound.is_likely() && !VerdictKind::Throttle.is_likely());
    }

    /// Checklist cycle 2: the collector keeps its stretched cadence through a LIGHT blip
    /// (<25% util), so `low_power` alone once labeled a 20%-busy GPU "IDLE". The idle
    /// verdict needs the current reading under the backoff's own idle threshold; a
    /// util-less device (Intel iGPU) keeps the collector's judgment.
    #[test]
    fn the_idle_verdict_needs_an_idle_reading() {
        let id = DeviceId("a".into());
        let at = |util: Option<f32>| {
            let s = DynamicSample {
                ts_ms: 1_000,
                util_pct: util,
                throttle: Some(ThrottleReasons::default()),
                ..Default::default()
            };
            verdict(&s, facts(&id), &[], 1_000, true).map(|v| v.kind)
        };
        assert_eq!(at(Some(1.0)), Some(VerdictKind::IdleBackoff));
        assert_eq!(at(Some(4.9)), Some(VerdictKind::IdleBackoff));
        assert_eq!(at(Some(super::super::IDLE_UTIL_PCT)), None);
        assert_eq!(at(Some(20.0)), None, "a light blip is not idle");
        assert_eq!(at(None), Some(VerdictKind::IdleBackoff), "util-less iGPU");
    }
}
