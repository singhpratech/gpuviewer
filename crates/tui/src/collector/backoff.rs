//! The adaptive idle cadence: what counts as idle (incl. Intel's util-less fallback) and
//! how far the interval stretches (tested constants — change with `ui/footer.rs`).

use super::*;

/// Whether a single device's frame reads as idle for the adaptive-backoff decision. Pure so
/// the backoff state machine is unit-tested without a tick loop.
///
/// `util_pct`, when reported, is authoritative: below the threshold AND no attached process
/// itself showing real GPU use → idle. When the device CANNOT report utilization — Intel
/// never does (the device-level PMU needs root/CAP_PERFMON; intel.rs hardcodes honest
/// `None`), so the old "None → not idle" rule pinned the whole loop at full cadence forever
/// on any machine containing such a device, killing the bottom #1291 mitigation exactly
/// where it matters (docs/research/06-production-platform-deepdive.md, "cross-cutting
/// defect") — fall back to activity signals the device DOES report, via
/// [`util_less_activity`]. With no signal at all the device is backoff-eligible: unknown
/// must not mean "busy". The worry behind the old rule — backing off through a throttle
/// onset — is covered by the fallback: an onset asserts a throttle reason and moves clocks,
/// both of which snap the cadence back. No utilization value is fabricated anywhere;
/// absence stays absence in everything rendered or recorded.
///
/// A failed probe (`sample` = `None`) still reads as NOT idle: that is a fault to watch at
/// full rate, not an unknown-but-quiet device.
pub fn device_is_idle(
    prev: Option<&DynamicSample>,
    sample: Option<&DynamicSample>,
    procs: &[ProcessSample],
) -> bool {
    let Some(s) = sample else { return false };
    // An attached process provably computing holds full cadence regardless of how (or
    // whether) the device-level story is told.
    if procs
        .iter()
        .any(|p| p.util_pct.map(|u| u >= IDLE_UTIL_PCT).unwrap_or(false))
    {
        return false;
    }
    match s.util_pct {
        Some(util) => util < IDLE_UTIL_PCT,
        None => !util_less_activity(prev, s),
    }
}

/// Activity signals for a device that cannot report utilization. Every check is a genuine
/// observation already carried by the model — nothing here invents a util number.
pub(super) fn util_less_activity(prev: Option<&DynamicSample>, s: &DynamicSample) -> bool {
    // Video engines busy: encode/decode is real work even with zero 3D/compute load.
    if s.encoder_pct.map(|u| u >= IDLE_UTIL_PCT).unwrap_or(false)
        || s.decoder_pct.map(|u| u >= IDLE_UTIL_PCT).unwrap_or(false)
    {
        return true;
    }
    // An asserted throttle reason means the device is being limited, hence working.
    // (`None` — throttle unobservable on this source — asserts nothing either way.)
    if s.throttle.is_some_and(|t| t.any()) {
        return true;
    }
    // The remaining signals are deltas against the last good sample; with no baseline yet
    // there is nothing to compare (the streak threshold absorbs the first tick anyway).
    let Some(p) = prev else { return false };
    // VRAM moved since we last looked: something allocated or freed.
    if let (Some(a), Some(b)) = (p.mem_used_bytes, s.mem_used_bytes) {
        if a.abs_diff(b) >= IDLE_MEM_DELTA_BYTES {
            return true;
        }
    }
    // Clocks moved past wobble — or the device left a parked state where the actual
    // frequency reads as absent (Intel act-freq is None inside RC6): it woke up to work.
    match (p.sm_clock_mhz, s.sm_clock_mhz) {
        (Some(a), Some(b)) => a.abs_diff(b) > IDLE_CLOCK_JITTER_MHZ,
        (None, Some(_)) => true,
        _ => false,
    }
}

/// Whether a NON-idle device tick is only a light blip the idle streak may absorb
/// ([`Backoff::observe`]'s hysteresis): the probe answered, no throttle reason is
/// asserted, and neither the device nor any process reached [`BLIP_MAX_UTIL_PCT`]. A
/// desktop-driving GPU flickers to 5–15% on a redraw; that must not cost a minute of full-
/// rate polling, while real work (≥25%), a throttle onset or a failed probe still snaps the
/// cadence back on the spot.
pub(super) fn device_tick_is_light(
    sample: Option<&DynamicSample>,
    procs: &[ProcessSample],
) -> bool {
    let Some(s) = sample else { return false };
    let heavy = |u: Option<f32>| u.is_some_and(|u| u >= BLIP_MAX_UTIL_PCT);
    !s.throttle.is_some_and(|t| t.any())
        && !heavy(s.util_pct)
        && !heavy(s.encoder_pct)
        && !heavy(s.decoder_pct)
        && !procs.iter().any(|p| heavy(p.util_pct))
}

/// A device counts as idle below this util (device or any process). Matches the "low-power
/// cadence" wedge: a desktop GPU at <5% with nothing computing is genuinely asleep. Shared
/// with the "why" verdict's idle premise (`gpuviewer_core::session::IDLE_UTIL_PCT`).
pub(super) const IDLE_UTIL_PCT: f32 = gpuviewer_core::session::IDLE_UTIL_PCT;

/// VRAM movement between consecutive good samples below this is allocator churn (a desktop
/// compositor recycles small buffers constantly), not activity worth full cadence.
pub(super) const IDLE_MEM_DELTA_BYTES: u64 = 4 * 1024 * 1024;

/// Clock movement at or below this is sensor wobble around a parked frequency. Any real
/// load (or throttle onset) shifts clocks by hundreds of MHz, so the signal still catches
/// a wake-up within one tick.
pub(super) const IDLE_CLOCK_JITTER_MHZ: u32 = 25;

/// Ceiling of a "light blip" ([`device_tick_is_light`]): below this, an isolated busy tick
/// does not reset the idle streak.
pub(super) const BLIP_MAX_UTIL_PCT: f32 = 25.0;

/// Light blips are absorbed only while fewer than [`BLIP_BUDGET`] non-idle ticks sit in the
/// last this-many ticks: a redraw blip of a few seconds once a minute is absorbed, while
/// sustained light activity resets the streak like any other activity.
pub(super) const BLIP_WINDOW_TICKS: u32 = 30;

/// Non-idle ticks tolerated inside one [`BLIP_WINDOW_TICKS`] window (see there).
pub(super) const BLIP_BUDGET: u32 = 3;

/// Consecutive all-idle ticks before the cadence stretches.
pub const BACKOFF_AFTER_IDLE_TICKS: u32 = 60;

/// Idle cadence is this multiple of the configured interval, capped at [`BACKOFF_CAP`]
/// (`gpuviewer_core::session`: the GUI's "idle, low-power cadence" banner judges the
/// announced cadence against the same numbers).
pub(super) const BACKOFF_MULTIPLIER: u32 = gpuviewer_core::session::BACKOFF_MULTIPLIER as u32;
pub(super) const BACKOFF_CAP: Duration =
    Duration::from_millis(gpuviewer_core::session::BACKOFF_CAP_MS);

/// The effective sleep for the next loop iteration given how many consecutive all-idle ticks
/// have elapsed. A non-idle tick resets `idle_streak` to 0 ([`Backoff::observe`]'s job, which
/// absorbs at most [`BLIP_BUDGET`] light blips per [`BLIP_WINDOW_TICKS`]), snapping the cadence
/// back to the configured interval instantly. Pure for unit testing.
///
/// WHY this exists (CLAUDE.md / bottom #1291): polling has side effects — NVIDIA temp polling
/// has kept GPUs awake and AMD GRBM register reads break GFXOFF. On a genuinely idle GPU the
/// fast 1 Hz cadence buys nothing, so once a GPU has sat idle a full minute the reads are
/// stretched to 5× (≤10s) — fewer wakeups — while still catching a wake-up within one
/// stretched tick. What is measured is the cadence; whether a dGPU then reaches runtime
/// suspend is NOT (docs/performance.md "GPU sleep (not measured)"), so no surface claims it.
///
/// Never FASTER than the configured interval: past the cap (`--interval 20000`) the
/// "stretch" used to be `min(5×, 10 s)` = 10 s, so an idle machine was polled twice as
/// often as asked (`session::backoff_cadence_ms` is the same rule, in ms).
pub fn effective_interval(interval: Duration, idle_streak: u32) -> Duration {
    if idle_streak >= BACKOFF_AFTER_IDLE_TICKS {
        interval
            .saturating_mul(BACKOFF_MULTIPLIER)
            .min(BACKOFF_CAP)
            .max(interval)
    } else {
        interval
    }
}

/// The adaptive-backoff state machine: consecutive all-idle ticks stretch the cadence
/// ([`effective_interval`]); any non-idle tick snaps it back instantly. Owns the
/// previous-sample baseline that [`device_is_idle`]'s util-less fallback diffs against —
/// kept off `Shared` so the whole policy is a plain value a scripted-stream test drives
/// without threads, locks, or a clock. The footer never lies about the result: it renders
/// the same `effective_interval_ms` atomic the loop actually sleeps on.
pub struct Backoff {
    /// `--no-backoff` → false: always the configured interval, streak irrelevant.
    pub(super) enabled: bool,
    pub(super) interval: Duration,
    /// Consecutive all-idle ticks (an absorbed blip neither adds nor resets); any other
    /// non-idle tick resets it to 0.
    pub(super) idle_streak: u32,
    /// Busy-tick history, newest in bit 0, the last [`BLIP_WINDOW_TICKS`] ticks: a light
    /// blip is absorbed only while it holds fewer than [`BLIP_BUDGET`] busy ticks.
    pub(super) recent_busy: u32,
    /// Last good sample per device (collection order) — the delta baseline. Carried across
    /// failed-probe ticks: "VRAM moved since we last could look" is still activity.
    pub(super) prev: Vec<Option<DynamicSample>>,
}

impl Backoff {
    pub fn new(enabled: bool, interval: Duration, devices: usize) -> Self {
        Self {
            enabled,
            interval,
            idle_streak: 0,
            recent_busy: 0,
            prev: vec![None; devices],
        }
    }

    /// Fold one tick's frame in; returns the sleep before the next tick.
    pub fn observe(&mut self, frame: &Frame) -> Duration {
        let mut all_idle = true;
        let mut all_light = true;
        for (i, fd) in frame.devices.iter().enumerate() {
            let prev = self.prev.get(i).and_then(Option::as_ref);
            // Unobservable processes fall back to an empty slice for the IDLE decision
            // only: device_is_idle reads process util as one activity signal among
            // several, and an absent list must not by itself vote "busy" (which would
            // pin a genuinely idle GPU at full poll rate) nor "idle" on its own — the
            // device-level signals still decide. Nothing here is narrated or persisted.
            let procs = fd.processes.as_deref().unwrap_or(&[]);
            if !device_is_idle(prev, fd.sample.as_ref(), procs) {
                all_idle = false;
                all_light &= device_tick_is_light(fd.sample.as_ref(), procs);
            }
            if let (Some(slot), Some(s)) = (self.prev.get_mut(i), &fd.sample) {
                *slot = Some(s.clone());
            }
        }
        if !self.enabled {
            return self.interval;
        }
        let window = (1u32 << BLIP_WINDOW_TICKS) - 1;
        let busy_before = self.recent_busy.count_ones();
        self.recent_busy = ((self.recent_busy << 1) | u32::from(!all_idle)) & window;
        if all_idle {
            self.idle_streak = self.idle_streak.saturating_add(1);
        } else if !(all_light && busy_before < BLIP_BUDGET) {
            self.idle_streak = 0;
        }
        // else — hysteresis: an occasional light blip keeps the streak (and a stretched
        // cadence) without adding to it. Measured on a desktop-driving NVIDIA GPU: 5%
        // redraw blips every minute or so reset the 60-tick streak often enough that the
        // backoff rarely engaged.
        effective_interval(self.interval, self.idle_streak)
    }

    /// A paused tick observes nothing: do not let the idle streak grow (it would back off
    /// on resume against stale state) and poll the pause flag at the configured interval.
    pub fn skip(&mut self) -> Duration {
        self.idle_streak = 0;
        self.interval
    }
}
