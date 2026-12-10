//! Event derivation — the "story" layer.
//!
//! Two-tier honesty contract (non-negotiable, see docs/research/04-synthesis.md §5 risk 2):
//! - `Confidence::Fact` events assert observed state transitions plainly (throttle bit set,
//!   process exited). They carry the raw evidence that produced them.
//! - `Confidence::Likely` events are inferences (extrapolated OOM ETA, suspected dataloader
//!   stall) and must always read as hedged.

use std::collections::{HashMap, VecDeque};

use crate::model::{
    fmt_bytes, DeviceId, DynamicSample, ProcessKind, ProcessSample, ThrottleReasons,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Fact,
    Likely,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    ThrottleStart,
    ThrottleEnd,
    ProcessAttached,
    ProcessExited,
    VramPressure,
    IdleGap,
    /// The collector itself fell behind its tick cadence — the recording has a hole, and
    /// the recorder must say so rather than let the gap masquerade as device idleness.
    /// Emitted by the tui collector (the engine owns tick timing, not this module).
    CollectorStall,
    /// History was truncated or restarted (ring wrap on resize, store re-init); consumers
    /// must not treat the discontinuity as device behavior.
    HistoryReset,
    /// Device stopped answering queries while a workload was attached — possibly a hung
    /// kernel or driver. An inference by nature: always `Confidence::Likely`.
    HangSuspected,
    /// A registered device stopped answering its dynamic probe entirely (consecutive
    /// whole-probe failures, not per-metric absence — `NOT_SUPPORTED` stays `None` in the
    /// sample and is never this). Driver reset, NVML dying, eGPU unplug, and an xe rebind
    /// all look identical from this side of the probe, so the kind asserts only the
    /// observed silence — the CAUSE is never claimed. Emitted by the tui collector (it
    /// owns the probe loop and its tick counting). Always `Confidence::Fact`.
    DeviceLost,
    /// A device previously declared lost answered again. The samples between loss and
    /// return were never collected; that gap stays blank in history — a hole, never
    /// zeros. Always `Confidence::Fact`.
    DeviceReturned,
    /// A GPU-attached process is burning CPU while the GPU sits idle — the classic
    /// CPU-bound dataloader. An inference: always `Confidence::Likely`.
    CpuSpillover,
    /// A recording session began folding history into the database — the flight
    /// recorder's own power-on mark. Without it (and its stop twin) the timeline cannot
    /// distinguish "the GPU sat idle" from "gpuviewer wasn't running": unrecorded time
    /// renders blank, and the boundary events are what make that blank legible. Emitted
    /// by the tui collector (it owns the recorder lifecycle). Always `Confidence::Fact`.
    RecordingStarted,
    /// The recording session ended cleanly (the stop mark and the partial rollup tail
    /// reached the store). A session that dies without this mark — SIGKILL, OOM kill,
    /// power loss — writes nothing, which is itself information: the NEXT session's
    /// start mark narrates the missing stop. Always `Confidence::Fact`.
    RecordingStopped,
    /// Writes to the history database started failing (disk full, permissions revoked,
    /// the file removed under a running session) — or, on the recovery edge, started
    /// working again. The recorder swallows the error itself so a bad disk never takes
    /// the live view down with it, but swallowing it SILENTLY is the one thing it must
    /// not do: this product's entire promise is that you can scroll back, and a recorder
    /// that quietly stopped recording breaks that promise exactly when it matters. The
    /// same rule the collector applies to its own stalls, applied to its own storage.
    /// Emitted by the tui collector. Always `Confidence::Fact`.
    RecordingDegraded,
    /// The host was very likely suspended between two ticks: the wall clock advanced far
    /// more than the monotonic clock (which stops during suspend). `Likely`, because a
    /// forward wall-clock step looks identical. Emitted by the tui collector.
    HostSuspended,
    /// The driver's enforced power limit changed between two observations (`nvidia-smi
    /// -pl`, a control panel, a power-capping policy). A FACT about the cap — never a claim
    /// about who changed it or why. Warning when lowered (it caps clocks), Info when raised.
    PowerLimitChanged,
    /// The GPU ran busy for a sustained window while its PCIe link sat below what the
    /// device and slot support together. An inference (`Likely`): link power management
    /// legitimately lowers the speed, which is why it is only narrated under load — a
    /// riser, a bad seat, or a lane-sharing slot is the usual cause, and it is never
    /// claimed as such.
    PcieLinkDegraded,
    /// The device's uncorrectable-ECC counter (volatile, since driver load) rose, or was
    /// already non-zero when first observed. A FACT straight from the driver counter; on
    /// datacenter parts this is the earliest warning before a job dies.
    EccError,
    /// The NVIDIA kernel driver logged an Xid error for this device (read from the kernel
    /// log). A FACT: the driver's own message is quoted verbatim, never reinterpreted.
    /// Emitted by the tui collector, which owns the kernel-log reader.
    XidError,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub ts_ms: u64,
    pub device: DeviceId,
    pub kind: EventKind,
    pub severity: Severity,
    pub confidence: Confidence,
    /// One-line human narration ("GPU0 thermal throttling began — clocks 2520→1815 MHz").
    pub title: String,
    /// The raw evidence behind the narration, always auditable.
    pub evidence: String,
}

impl Event {
    /// The narration made printable in place: the title is one line (any break becomes
    /// `�`), the evidence keeps its own line layout. For events loaded from an untrusted
    /// source (the stream, a `.gpvr`); the device id stays the key it is.
    pub fn make_printable(&mut self) {
        crate::text::make_printable(&mut self.title);
        crate::text::make_printable_text(&mut self.evidence);
    }
}

/// VRAM-trend window length and event cooldown.
const VRAM_WINDOW_MS: u64 = 180_000;
const VRAM_MIN_SPAN_MS: u64 = 60_000;
pub const VRAM_PRESSURE_FRAC: f64 = 0.85;
pub const VRAM_MIN_SLOPE_BYTES_PER_MIN: f64 = 16.0 * 1024.0 * 1024.0;
const VRAM_COOLDOWN_MS: u64 = 90_000;

/// Idle-gap (training stall) thresholds: a gap only narrates after sustained activity,
/// only once it lasted long enough to matter, and only if a real allocation stayed
/// attached throughout — otherwise it is just an idle GPU, not a stall.
const IDLE_ACTIVE_UTIL_PCT: f32 = 50.0;
const IDLE_ACTIVE_MIN_MS: u64 = 30_000;
const IDLE_GAP_UTIL_PCT: f32 = 10.0;
const IDLE_GAP_MIN_MS: u64 = 10_000;
/// How long a signal sent from gpuviewer stays attributable to a later exit of that pid.
pub const SIGNAL_NOTE_TTL_MS: u64 = 10 * 60 * 1000;
const IDLE_HOLDER_MIN_BYTES: u64 = 256 * 1024 * 1024;
/// A holder's OWN util (per-process attribution) must have reached this during the busy
/// run before the gap for it to anchor a stall: a bystander that sat at ~0% the whole
/// time (a Jupyter kernel, a second CUDA process, gpuviewer-gui itself) did not stall —
/// it was never working.
const IDLE_PROC_ACTIVE_PCT: f32 = 10.0;

/// Hang-suspicion thresholds. The most confidently-wrong-prone inference in the product, so
/// the bar is deliberately steep: VRAM held but engines flat-dead, the holder's own util
/// also flat, and the whole pattern sustained for ten unbroken minutes before we dare say
/// "likely hung". A live trough that recovers, or any GPU activity, must not trip it.
pub const HANG_DEVICE_UTIL_PCT: f32 = 2.0;
const HANG_PROC_UTIL_PCT: f32 = 2.0;
const HANG_HOLDER_MIN_BYTES: u64 = 1024 * 1024 * 1024;
const HANG_RESET_UTIL_PCT: f32 = 10.0;
const HANG_MIN_MS: u64 = 600_000;

/// CPU-spillover thresholds. A freshly-loaded model that sits on a near-idle GPU while its
/// own process pegs multiple cores is the signature of a partial CPU offload (the model did
/// not fit in VRAM). We assess over a fixed window so a model still warming up is not judged
/// prematurely, and demand a high CPU bar plus a near-dead GPU before claiming it.
const SPILLOVER_HOLDER_MIN_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const SPILLOVER_WINDOW_MS: u64 = 90_000;
pub const SPILLOVER_MAX_MEAN_UTIL_PCT: f64 = 15.0;
const SPILLOVER_BUSY_UTIL_PCT: f32 = 30.0;
const SPILLOVER_MIN_MEAN_CPU_PCT: f64 = 150.0;
const SPILLOVER_MIN_CPU_SAMPLES: u32 = 3;
/// Minimum observed-util coverage of the assessment window, as a percentage of its ticks.
/// The "GPU stayed ~idle" half of the claim needs the same grounding as the CPU half: when
/// util is `None` throughout (source cannot observe it), the mean would read as 0% and pass
/// the idle gate with zero actual GPU evidence — exactly the confidently-wrong narration the
/// honesty contract bans. Below half-window coverage the judgment is refused, silently.
const SPILLOVER_MIN_UTIL_COVERAGE_PCT: u32 = 50;

#[derive(Default)]
struct DevState {
    prev: Option<DynamicSample>,
    procs: HashMap<u32, ProcessSample>,
    seen_first_procs: bool,
    throttle_since: Option<u64>,
    /// Clock just before throttling began, for the "2520→1815 MHz" narration.
    pre_throttle_clock: Option<u32>,
    /// Highest SM clock seen from the tick before the episode through its last throttled
    /// tick: the "recovered" baseline. The pre-throttle clock alone is the IDLE clock
    /// whenever the throttle began on the first loaded tick (the normal power-cap
    /// pattern), and "recovered to 210 MHz" off that was a false fact.
    throttle_peak_clock: Option<u32>,
    vram_window: VecDeque<(u64, u64)>,
    last_pressure_evt: Option<u64>,
    /// Last OBSERVED enforced power limit — a blind tick (`None`) keeps the previous value,
    /// so a hiccup is never narrated as a change.
    last_power_limit_mw: Option<u32>,
    /// Last observed volatile uncorrectable-ECC count, and whether one was ever observed.
    last_ecc: Option<u64>,
    /// An under-load PCIe-link episode in flight (see [`PcieEpisode`]).
    pcie: Option<PcieEpisode>,
    /// Latched once a degraded-link episode was narrated; cleared only when the link is
    /// observed back at its maximum, so one bad seat narrates once, not once per minute.
    pcie_narrated: bool,
    /// ts when util first crossed `IDLE_ACTIVE_UTIL_PCT`; None while below it.
    active_since: Option<u64>,
    /// Latched after `IDLE_ACTIVE_MIN_MS` of sustained activity: a trough only reads
    /// as a training stall if real work preceded it (a desktop idling is no story).
    idle_eligible: bool,
    idle_gap: Option<IdleGap>,
    /// Per-process util peak during the run of work before a gap (pid → max own util),
    /// and whether ANY process on this device reported its own util in that run — the
    /// source attributes utilization per process (NVML on Linux, fdinfo). Cleared when a
    /// new run of work begins.
    run_proc_util: HashMap<u32, f32>,
    run_attributed: bool,
    hang: Option<HangEpisode>,
    /// Open CPU-spillover assessments keyed by the holder's pid; one per new big-memory
    /// process, closed (and judged) when its window elapses or it is cancelled.
    spillovers: HashMap<u32, Spillover>,
}

/// An idle gap in flight: narrated (or discarded) only once util recovers and the
/// gap's duration is actually known.
struct IdleGap {
    start_ms: u64,
    /// Util of the sample just before the drop, for the "92% → 2%" evidence.
    pre_util_pct: f32,
    /// Running mean of util inside the gap (sum and sample count).
    util_sum: f64,
    util_n: u32,
    /// pid → (name, mem at gap start, own util peak in the run before) for the
    /// processes that can anchor the stall: holding ≥ `IDLE_HOLDER_MIN_BYTES`, not
    /// graphics-only, and — where the source attributes util per process — ACTIVE before
    /// the gap (own util ≥ `IDLE_PROC_ACTIVE_PCT`). Pruned as they exit.
    holders: HashMap<u32, (String, u64, Option<f32>)>,
    /// The source attributed util per process in the run before the gap, so `holders`
    /// are the processes that were actually working.
    attributed: bool,
    /// A holder left during the gap. Without per-process attribution nobody can tell
    /// whether the one that left or one that stayed was the stalled job, so the
    /// recovery narration is refused rather than pinned on a possible bystander.
    holder_left: bool,
    /// Set when a `HangSuspected` event fired while this gap was open. A hang is just an
    /// idle gap that lasted long enough to look dead; narrating both for one trough would
    /// double-count the same incident, so the gap stays silent on recovery.
    hang_narrated: bool,
}

/// A hang suspicion in flight: VRAM held with both device and holder engines flat-dead,
/// anchored to the largest qualifying holder. Emits once the pattern survives `HANG_MIN_MS`
/// unbroken; reset (without emitting) the moment activity returns, the holder exits, or
/// util goes unobservable.
struct HangEpisode {
    start_ms: u64,
    /// The largest qualifying holder when the episode opened — the anchor of the narration.
    /// A different (or larger) holder appearing later does not move the anchor; the claim is
    /// about *this* allocation having gone quiet.
    holder_pid: u32,
    holder_name: String,
    holder_mem: u64,
    /// Running mean of device util across the episode, for the evidence line.
    util_sum: f64,
    util_n: u32,
    /// Latched once the event has been emitted, so a sustained hang narrates exactly once.
    fired: bool,
}

/// A sustained under-load window with the PCIe link below its maximum.
struct PcieEpisode {
    start_ms: u64,
    util_sum: f64,
    util_n: u32,
    /// Lowest generation and width seen during the episode, for the narration.
    min_gen: u32,
    min_width: u32,
}

/// A CPU-spillover assessment in flight for one freshly-attached big-memory process.
struct Spillover {
    name: String,
    mem_bytes: u64,
    start_ms: u64,
    util_sum: f64,
    util_n: u32,
    cpu_sum: f64,
    cpu_n: u32,
    /// Total ticks the assessment has lived through, observed-util or not — the denominator
    /// for the `SPILLOVER_MIN_UTIL_COVERAGE_PCT` floor.
    tick_n: u32,
}

#[derive(Default)]
pub struct EventEngine {
    state: HashMap<DeviceId, DevState>,
    /// Signals this user sent from gpuviewer (TUI `K`, GUI actions), keyed by pid:
    /// `(start time the row showed, signal name, sent at)`. A matching exit is narrated
    /// with it ([`EventEngine::note_signal`]).
    signals: HashMap<u32, (Option<u64>, String, u64)>,
    /// `(pid, sent at)` of notes already used: notes are re-read from disk every tick
    /// until they expire, and one must never attribute a SECOND exit (a recycled pid).
    signals_used: Vec<(u32, u64)>,
    short_names: HashMap<DeviceId, String>,
    /// Per-device PCIe maxima (device ∧ slot) — the baseline for the degraded-link check.
    pcie_max: HashMap<DeviceId, (u32, u32)>,
}

impl EventEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a friendly short name ("GPU0") used in narration.
    pub fn register_device(&mut self, id: DeviceId, short_name: String) {
        self.short_names.insert(id, short_name);
    }

    /// Register the PCIe link maxima (generation, width) the device and its slot support
    /// together. Without both, the degraded-link inference stays silent for the device —
    /// there is no honest baseline to compare against.
    pub fn register_pcie_max(
        &mut self,
        id: DeviceId,
        max_gen: Option<u32>,
        max_width: Option<u32>,
    ) {
        if let (Some(g), Some(w)) = (max_gen, max_width) {
            if g > 0 && w > 0 {
                self.pcie_max.insert(id, (g, w));
            }
        }
    }

    /// A signal was delivered to `pid` from gpuviewer (by this process or another of the
    /// same user — see `gpuviewer_ipc::signals`). If that pid leaves a GPU within
    /// [`SIGNAL_NOTE_TTL_MS`], its `process_exited` says so: the why of an exit gpuviewer
    /// itself caused must survive into the recording, not just a transient footer line.
    /// A note whose start time disagrees with the exiting process's is a different
    /// process (pid reuse) and is never used.
    pub fn note_signal(&mut self, pid: u32, start_ms: Option<u64>, sig: &str, ts_ms: u64) {
        if self.signals_used.contains(&(pid, ts_ms)) {
            return;
        }
        self.signals.insert(pid, (start_ms, sig.to_string(), ts_ms));
    }

    fn short(&self, id: &DeviceId) -> String {
        self.short_names
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.0.clone())
    }

    /// Derive this tick's events.
    ///
    /// `processes` is `None` when the process list was **unobservable** — the backend's
    /// process probe failed outright. That is emphatically not the same as `Some(&[])`,
    /// which asserts the device really had no processes: an empty list makes every
    /// previously-seen pid look like it exited, and `process_events` would narrate a
    /// fact-grade "python (pid 4521) left GPU0, freeing 21.3 GiB" off a driver hiccup.
    /// Fact-grade narration of an event that never happened is the failure mode this
    /// project treats as fatal, so the unobservable case gets its own arm: the four
    /// process-dependent derivations are skipped, and any inference resting on
    /// *continuous* process observation is reset, because this tick broke that premise.
    /// Device-level derivations (throttle, VRAM pressure) are unaffected and keep running.
    pub fn observe(
        &mut self,
        device: &DeviceId,
        sample: &DynamicSample,
        processes: Option<&[ProcessSample]>,
        mem_total: Option<u64>,
        temp_slowdown_c: Option<f32>,
    ) -> Vec<Event> {
        let name = self.short(device);
        let pcie_max = self.pcie_max.get(device).copied();
        let signals = &mut self.signals;
        signals.retain(|_, (_, _, ts)| sample.ts_ms.saturating_sub(*ts) <= SIGNAL_NOTE_TTL_MS);
        self.signals_used
            .retain(|(_, ts)| sample.ts_ms.saturating_sub(*ts) <= 2 * SIGNAL_NOTE_TTL_MS);
        let before: Vec<(u32, u64)> = signals.iter().map(|(p, (_, _, t))| (*p, *t)).collect();
        let st = self.state.entry(device.clone()).or_default();
        let mut out = Vec::new();

        throttle_events(st, device, &name, sample, temp_slowdown_c, &mut out);
        match processes {
            Some(processes) => {
                // Before process_events flips `seen_first_procs` / overwrites `st.procs`,
                // so the newness diff that opens a spillover window sees this tick's
                // arrivals.
                spillover_events(st, device, &name, sample, processes, &mut out);
                process_events(
                    st,
                    device,
                    &name,
                    sample.ts_ms,
                    processes,
                    signals,
                    &mut out,
                );
                // After process_events, so holder tracking sees this tick's process list.
                hang_events(st, device, &name, sample, &mut out);
                // After hang_events, so a hang that just fired can suppress the gap it
                // lived in.
                idle_gap_events(st, device, &name, sample, &mut out);
            }
            None => {
                // Same discipline as `util_pct: None` below: drop the in-flight
                // inferences rather than carry them across a blind tick. A hang claims a
                // holder was resident for 10 unbroken minutes and an idle gap claims one
                // stayed attached throughout — neither can be said across a tick where
                // nobody could see the process list, and an open spillover window is
                // judging a pid it can no longer observe.
                st.hang = None;
                st.idle_gap = None;
                st.spillovers.clear();
                // `st.procs` is deliberately LEFT INTACT: it is the last observed truth,
                // not a claim about now. Clearing it would make every held process look
                // like it exited on the next good tick — the same false narration by a
                // slower route.
            }
        }
        // Notes consumed this tick are remembered, so a re-read never re-arms them.
        for k in before {
            if !self.signals.contains_key(&k.0) {
                self.signals_used.push(k);
            }
        }
        let st = self.state.get_mut(device).expect("inserted above");
        vram_pressure_events(st, device, &name, sample, mem_total, &mut out);
        // State-change facts and the link inference ride last: they read only the device
        // sample, so their position cannot disturb the load-bearing order above.
        power_limit_events(st, device, &name, sample, &mut out);
        ecc_events(st, device, &name, sample, &mut out);
        pcie_link_events(st, device, &name, sample, pcie_max, &mut out);

        st.prev = Some(sample.clone());
        out
    }
}

// The detectors, one file each (derivation order is fixed in `EventEngine::observe`).
mod device;
mod hang;
mod idle;
mod process;
mod spillover;
mod throttle;
mod vram;
use device::{ecc_events, pcie_link_events, power_limit_events};
pub use device::{PCIE_BUSY_UTIL_PCT, PCIE_DEGRADED_MIN_MS};
use hang::hang_events;
use idle::idle_gap_events;
use process::{own_util_note, process_events};
use spillover::spillover_events;
use throttle::throttle_events;
use vram::vram_pressure_events;

/// Milliwatts → a compact watts string ("450", "287.5").
fn fmt_watts(mw: u32) -> String {
    if mw.is_multiple_of(1000) {
        format!("{}", mw / 1000)
    } else {
        format!("{:.1}", mw as f64 / 1000.0)
    }
}

fn severity_for(t: &ThrottleReasons) -> Severity {
    if t.hw_slowdown {
        Severity::Critical
    } else {
        Severity::Warning
    }
}

fn t_span(a: &(u64, u64), b: &(u64, u64)) -> u64 {
    b.0.saturating_sub(a.0)
}

fn fmt_dur_ms(ms: u64) -> String {
    // Round to nearest second — a 3.9s episode is "4s", not "3s". Saturating: a span
    // between a clock-at-zero frame and one near u64::MAX panicked in debug and WRAPPED
    // to "0s" in release — a confidently wrong duration in the narration.
    let s = ms.saturating_add(500) / 1000;
    if s >= 60 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests;

/// Break-it: the event engine under hostile streams — garbage metrics (NaN, ±inf,
/// negative, >100%), absent fields, process lists that churn or fail, and timestamps
/// that jump backwards, forwards by years, sit at 0 or near u64::MAX. Invariants: never
/// panic; every event names the observed device and carries a non-empty title.
#[cfg(test)]
mod fuzz;
