//! Session logic both frontends share, with no UI dependency: the TUI (in-process) and
//! the GUI (over NDJSON) each keep a per-session process ledger, and the rules that make
//! it honest live here ONCE —
//! - "device energy while it ran" integrates DEVICE power over the intervals a process
//!   was attached (power first — the same source the chart draws — the cumulative
//!   counter only where power is unread, labeled); per-process energy is not measurable
//!   and is never claimed; an interval that cannot be observed is counted, never zero;
//! - the "why" badge's ranked throttle text and the thresholds the badges' premises
//!   share with the event engine (`events.rs`), so a badge can never contradict the
//!   narration it summarizes.
//!
//! WHY core and not a new crate: both frontends already depend on core for the model
//! types this logic is written over; it is pure (no IO, no deps beyond core's serde), so
//! a separate crate would add a publish step and version lockstep for no isolation.

use std::collections::BTreeSet;

use crate::model::{DynamicSample, ThrottleReasons};

pub mod ledger;
pub mod premise;
pub mod why;
pub use ledger::{
    same_identity, DevKey, ExitedRecord, Ledger, LivenessProbe, ProcKey, ProcRecord, SentSignal,
    EXITED_DETAIL_KEEP_MS, SERIES_FULL_PROCS, SIGNALS_KEPT,
};
pub use premise::{
    backoff_cadence_ms, low_power_cadence, PcieRun, PcieStep, VramPressure, VramTrend,
    BACKOFF_CAP_MS, BACKOFF_MULTIPLIER, IDLE_UTIL_PCT,
};
pub use why::{verdict, DeviceFacts, Verdict, VerdictKind, WHY_EVENT_WINDOW_MS};

pub use crate::events::{
    HANG_DEVICE_UTIL_PCT, PCIE_BUSY_UTIL_PCT, PCIE_DEGRADED_MIN_MS, SPILLOVER_MAX_MEAN_UTIL_PCT,
    VRAM_MIN_SLOPE_BYTES_PER_MIN, VRAM_PRESSURE_FRAC,
};

/// How much per-pid VRAM/util history the ledger keeps: the popup's sparkline window.
pub const SERIES_WINDOW_MS: u64 = 10 * 60_000;
/// Most exited processes remembered; older ones are counted, never silently lost.
pub const EXITED_CAP: usize = 50;
/// A frame-to-frame interval longer than this is never integrated: the collector backs
/// off to at most 10s, so a longer gap is a pause, a suspend, or a stalled probe —
/// unobserved time, counted as such rather than bridged with an invented power level.
pub const ENERGY_MAX_INTERVAL_MS: u64 = 15_000;
/// Distinct co-resident pids remembered per process (the count saturates beyond this).
pub const OTHERS_CAP: usize = 256;

/// Millijoules per watt-hour.
pub const MJ_PER_WH: f64 = 3_600_000.0;

/// One observation of a process: the popup's sparkline points (nvitop's process
/// metrics: GPU memory, GPU util, CPU and host memory).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcPoint {
    pub ts_ms: u64,
    pub mem: Option<u64>,
    pub util: Option<f32>,
    /// CPU, % of ONE core (can exceed 100).
    pub cpu: Option<f32>,
    /// HOST resident memory — CPU-side, never GPU memory.
    pub host_mem: Option<u64>,
}

impl ProcPoint {
    /// The point for `p` observed in the frame at `ts_ms`.
    pub fn of(ts_ms: u64, p: &crate::model::ProcessSample) -> Self {
        Self {
            ts_ms,
            mem: p.mem_bytes,
            util: p.util_pct,
            cpu: p.cpu_pct,
            host_mem: p.host_mem_bytes,
        }
    }
}

/// The device's power state at one frame — all the energy integration needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerPoint {
    pub ts_ms: u64,
    pub power_mw: Option<u32>,
    pub energy_mj: Option<u64>,
}

impl PowerPoint {
    pub fn of(s: &DynamicSample) -> Self {
        Self {
            ts_ms: s.ts_ms,
            power_mw: s.power_mw,
            energy_mj: s.energy_mj,
        }
    }
}

/// Device energy over one frame-to-frame interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IntervalEnergy {
    /// Millijoules the DEVICE drew over the interval, from its power readings.
    Measured(f64),
    /// Millijoules from the device's cumulative energy counter — used only where power
    /// was unread at an end, and labeled, because the two can disagree (an RTX 4090
    /// Laptop's NVML counter ran at ~31 W while its power reading said ~7 W).
    Counter(f64),
    /// Power was not observable at both ends (or the interval was too long to bridge).
    Unobserved,
}

/// Device energy between two frames: the trapezoid of the two power readings — the
/// same source the power chart draws and replay's 10s averages integrate, so live,
/// replay and the chart agree — else the cumulative energy counter's delta when both
/// frames carry it (and it did not reset). Anything else — a missing reading at either
/// end, a zero or over-long interval — is [`IntervalEnergy::Unobserved`], never zero.
pub fn interval_energy(prev: &PowerPoint, cur: &PowerPoint) -> IntervalEnergy {
    let dt = cur.ts_ms.saturating_sub(prev.ts_ms);
    if dt == 0 || dt > ENERGY_MAX_INTERVAL_MS {
        return IntervalEnergy::Unobserved;
    }
    if let (Some(a), Some(b)) = (prev.power_mw, cur.power_mw) {
        // mW × ms = µJ; /1000 → mJ.
        return IntervalEnergy::Measured((a as f64 + b as f64) / 2.0 * dt as f64 / 1000.0);
    }
    match (prev.energy_mj, cur.energy_mj) {
        // A counter that went backwards was reset (driver reload): unobserved.
        (Some(a), Some(b)) if b >= a => IntervalEnergy::Counter((b - a) as f64),
        _ => IntervalEnergy::Unobserved,
    }
}

/// Device energy accumulated over the intervals a process was attached.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnergyTally {
    /// Integrated DEVICE energy in millijoules; `None` until at least one interval had
    /// observable power — an unobservable device reads "—", never "0 Wh".
    pub mj: Option<f64>,
    /// Attached time whose device power could not be observed (or bridged).
    pub unobserved_ms: u64,
    /// Other pids seen on the same device while this process was there.
    pub others: BTreeSet<u32>,
    /// More than [`OTHERS_CAP`] distinct co-residents: the count is a floor.
    pub others_saturated: bool,
    /// Some intervals came from the energy counter (power was unread there).
    pub from_counter: bool,
}

impl EnergyTally {
    pub fn add(&mut self, e: IntervalEnergy, dt_ms: u64) {
        match e {
            IntervalEnergy::Measured(mj) => self.mj = Some(self.mj.unwrap_or(0.0) + mj),
            IntervalEnergy::Counter(mj) => {
                self.mj = Some(self.mj.unwrap_or(0.0) + mj);
                self.from_counter = true;
            }
            IntervalEnergy::Unobserved => self.unobserved_ms += dt_ms,
        }
    }

    pub fn wh(&self) -> Option<f64> {
        self.mj.map(|mj| mj / MJ_PER_WH)
    }
}

/// The badge text for asserted throttle reasons, most-explanatory first (heat and
/// hardware slowdown are louder causes than a power cap, routine on many boards under
/// load), with "+N" for the others also asserted. `None` when no bit is set — a clear or
/// unobservable throttle state is never badged as throttling.
pub fn throttle_badge(t: &ThrottleReasons) -> Option<String> {
    let ranked = [
        (t.thermal, "THERMAL THROTTLE"),
        (t.hw_slowdown, "HW SLOWDOWN"),
        (t.power_cap, "POWER CAP"),
        (t.sync_boost, "SYNC BOOST"),
        (t.other, "THROTTLE (other)"),
    ];
    let mut active = ranked.iter().filter(|(on, _)| *on).map(|r| r.1);
    let first = active.next()?;
    let more = active.count();
    Some(if more == 0 {
        first.to_string()
    } else {
        format!("{first} +{more}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pp(ts_ms: u64, power_mw: Option<u32>, energy_mj: Option<u64>) -> PowerPoint {
        PowerPoint {
            ts_ms,
            power_mw,
            energy_mj,
        }
    }

    /// Power first; the counter only where power is unread; anything else unobserved.
    #[test]
    fn interval_energy_prefers_power_and_never_invents_zero() {
        assert_eq!(
            interval_energy(&pp(0, Some(100_000), None), &pp(1_000, Some(300_000), None)),
            IntervalEnergy::Measured(200_000.0)
        );
        assert_eq!(
            interval_energy(&pp(0, None, Some(10)), &pp(1_000, Some(1), Some(510))),
            IntervalEnergy::Counter(500.0)
        );
        // A counter that went backwards was reset: unobserved.
        assert_eq!(
            interval_energy(&pp(0, None, Some(900)), &pp(1_000, None, Some(10))),
            IntervalEnergy::Unobserved
        );
        // Too long to bridge, or a zero interval.
        let long = ENERGY_MAX_INTERVAL_MS + 1;
        assert_eq!(
            interval_energy(&pp(0, Some(1), None), &pp(long, Some(1), None)),
            IntervalEnergy::Unobserved
        );
        assert_eq!(
            interval_energy(&pp(5, Some(1), None), &pp(5, Some(1), None)),
            IntervalEnergy::Unobserved
        );
    }

    #[test]
    fn throttle_badge_ranks_and_counts() {
        let t = |thermal, power_cap, other| ThrottleReasons {
            thermal,
            power_cap,
            other,
            ..Default::default()
        };
        assert_eq!(throttle_badge(&t(false, false, false)), None);
        assert_eq!(
            throttle_badge(&t(false, true, false)).as_deref(),
            Some("POWER CAP")
        );
        assert_eq!(
            throttle_badge(&t(true, true, true)).as_deref(),
            Some("THERMAL THROTTLE +2")
        );
        let hw = ThrottleReasons {
            hw_slowdown: true,
            power_cap: true,
            ..Default::default()
        };
        assert_eq!(throttle_badge(&hw).as_deref(), Some("HW SLOWDOWN +1"));
    }
}
