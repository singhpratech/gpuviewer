//! The series-derived premises of the "why" rules, written ONCE: the event engine
//! (`events/device.rs`, `events/vram.rs`) narrates from them, the GUI's banner
//! (`gpuviewer-gui` `why.rs`) re-derives its richer text from the same code over its own
//! series, and the TUI's overview badge and the GUI both judge the idle cadence through
//! [`low_power_cadence`]. Before grading cycle 4 the GUI carried near-copies that had
//! already drifted: a 20 s VRAM trend span where the engine needs 60 s, no sharp-drop
//! reset, a PCIe run that ignored whether the link stayed below its maximum, and a
//! different idle-cadence threshold — so the window could say "VRAM 90% and climbing;
//! likely full in …" while the engine and the TUI said nothing over the same stream.

use std::collections::VecDeque;

use crate::events::{
    PCIE_BUSY_UTIL_PCT, PCIE_DEGRADED_MIN_MS, VRAM_MIN_SLOPE_BYTES_PER_MIN, VRAM_MIN_SPAN_MS,
    VRAM_PRESSURE_FRAC, VRAM_WINDOW_MS,
};
use crate::model::DynamicSample;

/// What one sample did to a [`PcieRun`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcieStep {
    /// No baseline maximum or a blind tick (no generation read): the "unbroken" premise
    /// is gone, the run restarts.
    Unknown,
    /// Observed at its maximum generation: the run is over (and a narrated episode with it).
    AtMax,
    /// Below the maximum but not busy enough to judge — idle link power management is
    /// normal, never a story. The run restarts.
    NotBusy,
    /// Below the maximum under load: the run continues (or starts).
    Running,
}

/// The degraded-link premise: an unbroken run of samples with the PCIe link GENERATION
/// below its maximum while the device is ≥[`PCIE_BUSY_UTIL_PCT`] busy. Only the
/// generation is judged; the width rides along for the narration (a laptop x8 link under
/// load against a reported x16 maximum is healthy — see `events/device.rs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PcieRun {
    start_ms: Option<u64>,
    util_sum: f64,
    util_n: u32,
    min_gen: u32,
    min_width: u32,
}

impl PcieRun {
    /// Fold one sample (`max_gen` = the device's reported maximum generation).
    pub fn observe(&mut self, s: &DynamicSample, max_gen: Option<u32>) -> PcieStep {
        let (Some(max), Some(gen)) = (max_gen, s.pcie_gen) else {
            *self = Self::default();
            return PcieStep::Unknown;
        };
        if gen >= max {
            *self = Self::default();
            return PcieStep::AtMax;
        }
        let Some(util) = s.util_pct.filter(|u| *u >= PCIE_BUSY_UTIL_PCT) else {
            *self = Self::default();
            return PcieStep::NotBusy;
        };
        if self.start_ms.is_none() {
            *self = Self {
                start_ms: Some(s.ts_ms),
                min_gen: gen,
                ..Self::default()
            };
        }
        self.util_sum += f64::from(util);
        self.util_n += 1;
        self.min_gen = self.min_gen.min(gen);
        if let Some(w) = s.pcie_width {
            self.min_width = if self.min_width == 0 {
                w
            } else {
                self.min_width.min(w)
            };
        }
        PcieStep::Running
    }

    /// Fold a whole series, oldest first, from a fresh run.
    pub fn over<'s>(
        series: impl IntoIterator<Item = &'s DynamicSample>,
        max_gen: Option<u32>,
    ) -> Self {
        let mut run = Self::default();
        for s in series {
            run.observe(s, max_gen);
        }
        run
    }

    /// When the current run began (`None` = no run).
    pub fn start_ms(&self) -> Option<u64> {
        self.start_ms
    }

    /// How long the run has held at `now_ms`.
    pub fn held_ms(&self, now_ms: u64) -> Option<u64> {
        self.start_ms.map(|t| now_ms.saturating_sub(t))
    }

    /// The run's start once it has held for [`PCIE_DEGRADED_MIN_MS`] — the premise of a
    /// "likely degraded link" verdict.
    pub fn degraded_since(&self, now_ms: u64) -> Option<u64> {
        self.held_ms(now_ms)
            .filter(|&h| h >= PCIE_DEGRADED_MIN_MS)
            .and(self.start_ms)
    }

    /// Mean device utilization across the run.
    pub fn mean_util(&self) -> f64 {
        self.util_sum / f64::from(self.util_n.max(1))
    }

    /// Lowest generation seen in the run.
    pub fn min_gen(&self) -> u32 {
        self.min_gen
    }

    /// Narrowest width seen in the run (0 = never reported).
    pub fn min_width(&self) -> u32 {
        self.min_width
    }
}

/// The VRAM-pressure verdict of a [`VramTrend`]: usage ≥[`VRAM_PRESSURE_FRAC`] of the
/// total and climbing ≥[`VRAM_MIN_SLOPE_BYTES_PER_MIN`] over at least
/// [`VRAM_MIN_SPAN_MS`] of the trend window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VramPressure {
    /// `used / total`.
    pub frac: f64,
    pub slope_bytes_per_min: f64,
    /// The span the slope was measured over, minutes.
    pub span_min: f64,
    /// Linear time to full at that slope, minutes (an extrapolation — always "likely").
    pub eta_min: f64,
}

/// The VRAM trend window: the last [`VRAM_WINDOW_MS`] of `(ts, used)` readings, restarted
/// by a sharp drop (a process exit or allocator reset: an endpoint slope across the old
/// peak would understate the current climb — wrong in the dangerous direction).
#[derive(Clone, Debug, Default)]
pub struct VramTrend {
    window: VecDeque<(u64, u64)>,
}

impl VramTrend {
    /// Fold one reading. A drop of more than 5% of `total` restarts the window.
    pub fn observe(&mut self, ts_ms: u64, used: u64, total: u64) {
        if let Some(&(_, last)) = self.window.back() {
            if last.saturating_sub(used) > total / 20 {
                self.window.clear();
            }
        }
        self.window.push_back((ts_ms, used));
        while let Some(&(t0, _)) = self.window.front() {
            if ts_ms.saturating_sub(t0) > VRAM_WINDOW_MS {
                self.window.pop_front();
            } else {
                break;
            }
        }
    }

    /// Fold a whole series (readings without a VRAM value are skipped, as the engine
    /// skips them), oldest first, from an empty window.
    pub fn over<'s>(series: impl IntoIterator<Item = &'s DynamicSample>, total: u64) -> Self {
        let mut t = Self::default();
        for s in series {
            if let Some(used) = s.mem_used_bytes {
                t.observe(s.ts_ms, used, total);
            }
        }
        t
    }

    /// `(bytes per minute, span in minutes)` across the window, once it spans at least
    /// [`VRAM_MIN_SPAN_MS`].
    pub fn slope_per_min(&self) -> Option<(f64, f64)> {
        let (&(t0, b0), &(t1, b1)) = (self.window.front()?, self.window.back()?);
        if t1.saturating_sub(t0) < VRAM_MIN_SPAN_MS {
            return None;
        }
        let span_min = (t1 - t0) as f64 / 60_000.0;
        Some(((b1 as f64 - b0 as f64) / span_min, span_min))
    }

    /// The pressure verdict for the current reading `used` of `total`, or `None`.
    pub fn pressure(&self, used: u64, total: u64) -> Option<VramPressure> {
        if total == 0 {
            return None;
        }
        let frac = used as f64 / total as f64;
        if frac < VRAM_PRESSURE_FRAC {
            return None;
        }
        let (slope, span_min) = self.slope_per_min()?;
        (slope >= VRAM_MIN_SLOPE_BYTES_PER_MIN).then(|| VramPressure {
            frac,
            slope_bytes_per_min: slope,
            span_min,
            eta_min: total.saturating_sub(used) as f64 / slope,
        })
    }
}

/// A device (or any of its processes) at or above this utilization is not idle: the
/// collector's backoff idle test, and the premise the "idle, low-power cadence" verdict
/// re-checks on the CURRENT sample — the collector keeps its stretched cadence through a
/// light blip (under 25%, the TUI's `BLIP_*` rule), so a stretched cadence alone does not
/// mean this GPU reads idle now.
pub const IDLE_UTIL_PCT: f32 = 5.0;

/// The collector's adaptive backoff: after a minute of all-idle ticks the cadence
/// stretches to this multiple of the configured interval…
pub const BACKOFF_MULTIPLIER: u64 = 5;
/// …capped here.
pub const BACKOFF_CAP_MS: u64 = 10_000;

/// The cadence the backoff stretches `interval_ms` to: 5× the interval, at most 10 s,
/// and never FASTER than the interval itself (a 20 s `--interval` stays 20 s — capping
/// it at 10 s once made an idle machine poll twice as often).
pub fn backoff_cadence_ms(interval_ms: u64) -> u64 {
    interval_ms
        .saturating_mul(BACKOFF_MULTIPLIER)
        .min(BACKOFF_CAP_MS)
        .max(interval_ms)
}

/// The collector is on its low-power cadence: `cadence_ms` reached at least halfway from
/// the configured interval to [`backoff_cadence_ms`]. The TUI passes the exact cadence
/// the collector sleeps; the GUI the one the stream announces (or, from a binary that
/// predates the announcement, the observed one — whose jitter the midpoint absorbs). An
/// interval the backoff cannot stretch is never "low power".
pub fn low_power_cadence(cadence_ms: u64, interval_ms: u64) -> bool {
    let target = backoff_cadence_ms(interval_ms);
    target > interval_ms && cadence_ms.saturating_mul(2) >= interval_ms.saturating_add(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ts: u64, util: f32, gen: Option<u32>, used: Option<u64>) -> DynamicSample {
        DynamicSample {
            ts_ms: ts,
            util_pct: Some(util),
            pcie_gen: gen,
            pcie_width: Some(8),
            mem_used_bytes: used,
            ..Default::default()
        }
    }

    #[test]
    fn a_pcie_run_needs_unbroken_load_below_the_max_generation() {
        let busy_low: Vec<_> = (0..=60).map(|i| s(i * 1000, 80.0, Some(3), None)).collect();
        let run = PcieRun::over(&busy_low, Some(4));
        assert_eq!(run.degraded_since(60_000), Some(0));
        assert_eq!(run.min_gen(), 3);
        assert_eq!(run.min_width(), 8);
        assert!((run.mean_util() - 80.0).abs() < 1e-9);
        // Held 59 s: not yet.
        assert_eq!(
            PcieRun::over(&busy_low[..60], Some(4)).degraded_since(59_000),
            None
        );
        // One tick at the max generation in the middle breaks it.
        let mut broken = busy_low.clone();
        broken[30].pcie_gen = Some(4);
        assert_eq!(PcieRun::over(&broken, Some(4)).degraded_since(60_000), None);
        // A tick under 50% breaks it; so does a blind tick and an unknown maximum.
        let mut idle = busy_low.clone();
        idle[30].util_pct = Some(10.0);
        assert_eq!(PcieRun::over(&idle, Some(4)).degraded_since(60_000), None);
        let mut blind = busy_low.clone();
        blind[30].pcie_gen = None;
        assert_eq!(PcieRun::over(&blind, Some(4)).degraded_since(60_000), None);
        assert_eq!(PcieRun::over(&busy_low, None).degraded_since(60_000), None);
    }

    #[test]
    fn the_vram_trend_needs_a_minute_and_restarts_on_a_sharp_drop() {
        let total: u64 = 16 << 30;
        let base = (total as f64 * 0.90) as u64;
        let climb = |secs: u64| -> Vec<DynamicSample> {
            (0..=secs)
                .map(|i| s(i * 1000, 90.0, None, Some(base + i * (20 << 20) / 60)))
                .collect()
        };
        // 20 MiB/min for 30 s at 90%: the old GUI copy said "likely full"; not yet.
        let short = climb(30);
        let t = VramTrend::over(&short, total);
        assert_eq!(
            t.pressure(short.last().unwrap().mem_used_bytes.unwrap(), total),
            None
        );
        // For 61 s: pressure, ~20 MiB/min.
        let long = climb(61);
        let used = long.last().unwrap().mem_used_bytes.unwrap();
        let p = VramTrend::over(&long, total).pressure(used, total).unwrap();
        assert!(
            (p.slope_bytes_per_min - (20 << 20) as f64).abs() < 1024.0,
            "{p:?}"
        );
        assert!(p.frac >= VRAM_PRESSURE_FRAC && p.eta_min > 0.0);
        // A sharp drop restarts the window: the climb after it is too short to judge.
        let mut sawtooth = long.clone();
        sawtooth.push(s(62_000, 90.0, None, Some(base - total / 10)));
        sawtooth.push(s(70_000, 90.0, None, Some(base + (1 << 30))));
        let t = VramTrend::over(&sawtooth, total);
        assert_eq!(t.pressure(base + (1 << 30), total), None);
        // Under 85% is never pressure, whatever the slope.
        assert_eq!(
            VramTrend::over(&long, total).pressure(total / 2, total),
            None
        );
        assert_eq!(VramTrend::default().pressure(1, 0), None);
    }

    #[test]
    fn low_power_is_the_backoff_cadence_never_jitter() {
        assert_eq!(backoff_cadence_ms(1000), 5000);
        assert_eq!(backoff_cadence_ms(5000), 10_000);
        assert_eq!(
            backoff_cadence_ms(20_000),
            20_000,
            "never faster than asked"
        );
        assert!(low_power_cadence(5000, 1000));
        assert!(!low_power_cadence(1000, 1000));
        assert!(
            !low_power_cadence(1003, 1000),
            "observed jitter is not low power"
        );
        assert!(
            low_power_cadence(10_000, 8000),
            "8 s stretched to the 10 s cap"
        );
        assert!(!low_power_cadence(20_000, 20_000), "nothing to stretch");
        assert!(!low_power_cadence(u64::MAX, u64::MAX));
    }
}
