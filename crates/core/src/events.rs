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

/// VRAM-trend window length and event cooldown.
const VRAM_WINDOW_MS: u64 = 180_000;
const VRAM_MIN_SPAN_MS: u64 = 60_000;
const VRAM_PRESSURE_FRAC: f64 = 0.85;
const VRAM_MIN_SLOPE_BYTES_PER_MIN: f64 = 16.0 * 1024.0 * 1024.0;
const VRAM_COOLDOWN_MS: u64 = 90_000;

/// Idle-gap (training stall) thresholds: a gap only narrates after sustained activity,
/// only once it lasted long enough to matter, and only if a real allocation stayed
/// attached throughout — otherwise it is just an idle GPU, not a stall.
const IDLE_ACTIVE_UTIL_PCT: f32 = 50.0;
const IDLE_ACTIVE_MIN_MS: u64 = 30_000;
const IDLE_GAP_UTIL_PCT: f32 = 10.0;
const IDLE_GAP_MIN_MS: u64 = 10_000;
const IDLE_HOLDER_MIN_BYTES: u64 = 256 * 1024 * 1024;

/// Hang-suspicion thresholds. The most confidently-wrong-prone inference in the product, so
/// the bar is deliberately steep: VRAM held but engines flat-dead, the holder's own util
/// also flat, and the whole pattern sustained for ten unbroken minutes before we dare say
/// "likely hung". A live trough that recovers, or any GPU activity, must not trip it.
const HANG_DEVICE_UTIL_PCT: f32 = 2.0;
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
const SPILLOVER_MAX_MEAN_UTIL_PCT: f64 = 15.0;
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
    /// pid → (name, mem at gap start) for processes holding ≥ `IDLE_HOLDER_MIN_BYTES`
    /// when the gap opened; pruned as they exit. Empty at gap end means nobody stayed
    /// attached, so the process_exited event already tells the story.
    holders: HashMap<u32, (String, u64)>,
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
        let st = self.state.entry(device.clone()).or_default();
        let mut out = Vec::new();

        throttle_events(st, device, &name, sample, temp_slowdown_c, &mut out);
        match processes {
            Some(processes) => {
                // Before process_events flips `seen_first_procs` / overwrites `st.procs`,
                // so the newness diff that opens a spillover window sees this tick's
                // arrivals.
                spillover_events(st, device, &name, sample, processes, &mut out);
                process_events(st, device, &name, sample.ts_ms, processes, &mut out);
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

fn throttle_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    temp_slowdown_c: Option<f32>,
    out: &mut Vec<Event>,
) {
    // Throttle unobservable on this source (`None` ≠ "not throttling" — design §5.4):
    // neither a start nor an end can be asserted, so drop the open episode silently —
    // the same blind-spot rule util uses for idle gaps and hangs. Narrating an "end"
    // off a blind spot would be a fabricated fact.
    let Some(throttle) = sample.throttle else {
        st.throttle_since = None;
        st.pre_throttle_clock = None;
        return;
    };
    let prev_any = st
        .prev
        .as_ref()
        .and_then(|p| p.throttle)
        .map(|t| t.any())
        .unwrap_or(false);
    let now_any = throttle.any();

    if !prev_any && now_any {
        let labels = throttle.labels().join(", ");
        let pre_clock = st.prev.as_ref().and_then(|p| p.sm_clock_mhz);
        st.pre_throttle_clock = pre_clock;
        st.throttle_since = Some(sample.ts_ms);

        let clocks = match (pre_clock, sample.sm_clock_mhz) {
            (Some(a), Some(b)) if b < a => format!(" — clocks {a}→{b} MHz"),
            _ => String::new(),
        };
        let temp_part = match (sample.temp_c, temp_slowdown_c) {
            (Some(t), Some(thr)) => format!("; {t:.0}°C vs {thr:.0}°C slowdown threshold"),
            (Some(t), None) => format!("; {t:.0}°C"),
            _ => String::new(),
        };
        out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::ThrottleStart,
            severity: severity_for(&throttle),
            confidence: Confidence::Fact,
            title: format!("{name} began throttling ({labels}){clocks}"),
            evidence: format!("throttle bits: [{labels}]{temp_part}"),
        });
    } else if prev_any && !now_any {
        let dur = st
            .throttle_since
            .take()
            .map(|t0| format!(" after {}", fmt_dur_ms(sample.ts_ms.saturating_sub(t0))))
            .unwrap_or_default();
        // Only claim "recovered" when clocks are actually back near pre-throttle levels;
        // a throttle that ends because the GPU went idle is not a recovery.
        let clocks = match (st.pre_throttle_clock.take(), sample.sm_clock_mhz) {
            (Some(a), Some(b)) if b as f64 >= a as f64 * 0.9 => {
                format!("; clocks recovered to {b} MHz")
            }
            (Some(a), Some(b)) => format!("; clocks now {b} MHz ({a} MHz pre-throttle)"),
            _ => String::new(),
        };
        out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::ThrottleEnd,
            severity: Severity::Info,
            confidence: Confidence::Fact,
            title: format!("{name} stopped throttling{dur}"),
            evidence: format!("throttle bits cleared{clocks}"),
        });
    }
}

fn process_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    ts_ms: u64,
    processes: &[ProcessSample],
    out: &mut Vec<Event>,
) {
    let now: HashMap<u32, &ProcessSample> = processes.iter().map(|p| (p.pid, p)).collect();

    // Suppress the attach-flood on the very first observation: those processes were already
    // there; narrating them as new would be a lie.
    if st.seen_first_procs {
        for (pid, p) in &now {
            if !st.procs.contains_key(pid) {
                let mem = p
                    .mem_bytes
                    .map(|b| format!(", using {}", fmt_bytes(b)))
                    .unwrap_or_default();
                out.push(Event {
                    ts_ms,
                    device: device.clone(),
                    kind: EventKind::ProcessAttached,
                    severity: Severity::Info,
                    confidence: Confidence::Fact,
                    title: format!("{} (pid {}) attached to {name}{mem}", p.name, pid),
                    evidence: format!("new {} client in process list", p.kind.prose()),
                });
            }
        }
        let gone: Vec<ProcessSample> = st
            .procs
            .values()
            .filter(|p| !now.contains_key(&p.pid))
            .cloned()
            .collect();
        for p in gone {
            let freed = p
                .mem_bytes
                .map(|b| format!(", freeing {}", fmt_bytes(b)))
                .unwrap_or_default();
            out.push(Event {
                ts_ms,
                device: device.clone(),
                kind: EventKind::ProcessExited,
                severity: Severity::Info,
                confidence: Confidence::Fact,
                title: format!("{} (pid {}) left {name}{freed}", p.name, p.pid),
                evidence: format!(
                    "pid {} no longer in process list; last seen holding {}",
                    p.pid,
                    p.mem_bytes
                        .map(fmt_bytes)
                        .unwrap_or_else(|| "unknown memory".into())
                ),
            });
        }
    }
    st.seen_first_procs = true;
    st.procs = now.into_iter().map(|(k, v)| (k, v.clone())).collect();
}

fn idle_gap_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(util) = sample.util_pct else {
        // Utilization went unavailable: we can no longer see activity or idleness, so
        // any gap claim from here on would be guesswork. Drop all tracking instead.
        st.active_since = None;
        st.idle_eligible = false;
        st.idle_gap = None;
        return;
    };

    if let Some(mut gap) = st.idle_gap.take() {
        // Holders must stay attached for the WHOLE gap; one that exits mid-gap is
        // already narrated by process_exited — an idle_gap on top would double-count.
        gap.holders.retain(|pid, _| st.procs.contains_key(pid));

        if util < IDLE_ACTIVE_UTIL_PCT {
            gap.util_sum += util as f64;
            gap.util_n += 1;
            st.idle_gap = Some(gap);
            return;
        }

        // Gap over — its duration is finally known, so decide whether it narrates.
        let dur_ms = sample.ts_ms.saturating_sub(gap.start_ms);
        let holder = gap
            .holders
            .iter()
            .max_by_key(|(_, (_, mem))| *mem)
            .map(|(pid, (pname, mem))| (*pid, pname.clone(), *mem));
        if dur_ms >= IDLE_GAP_MIN_MS && !gap.hang_narrated {
            if let Some((pid, pname, mem)) = holder {
                let dur = fmt_dur_ms(dur_ms);
                let mean_util = gap.util_sum / gap.util_n.max(1) as f64;
                out.push(Event {
                    ts_ms: sample.ts_ms,
                    device: device.clone(),
                    kind: EventKind::IdleGap,
                    severity: Severity::Info,
                    confidence: Confidence::Likely,
                    title: format!(
                        "{name} sat idle {dur} while {pname} (pid {pid}) stayed attached \
                         — likely a dataloader or checkpoint stall"
                    ),
                    evidence: format!(
                        "util {:.0}% → mean {mean_util:.1}% over {dur} ({}..{} ms); \
                         {pname} (pid {pid}) held {} for the whole gap",
                        gap.pre_util_pct,
                        gap.start_ms,
                        sample.ts_ms,
                        fmt_bytes(mem),
                    ),
                });
            }
        }
        // Recovery starts a fresh activity clock: the next gap only narrates after the
        // device has re-earned IDLE_ACTIVE_MIN_MS of sustained work.
        st.active_since = Some(sample.ts_ms);
        st.idle_eligible = false;
        return;
    }

    if util >= IDLE_ACTIVE_UTIL_PCT {
        let since = *st.active_since.get_or_insert(sample.ts_ms);
        if sample.ts_ms.saturating_sub(since) >= IDLE_ACTIVE_MIN_MS {
            st.idle_eligible = true;
        }
        return;
    }

    st.active_since = None;
    if util >= IDLE_GAP_UTIL_PCT || !st.idle_eligible {
        return;
    }
    // Gap opens. Capture who is attached with a real allocation right now; only they
    // can anchor the "stayed attached" claim when the gap ends. A GRAPHICS-only holder
    // (the compositor, Xorg, a browser's GPU process) never anchors it: those hold VRAM
    // for the whole session and idle whenever the screen is still, so a "dataloader or
    // checkpoint stall" blamed on gnome-shell is confidently wrong. Compute, C+G and
    // Unknown (fdinfo sources that cannot tell) still qualify.
    let holders: HashMap<u32, (String, u64)> = st
        .procs
        .values()
        .filter(|p| p.kind != ProcessKind::Graphics)
        .filter_map(|p| {
            let mem = p.mem_bytes?;
            (mem >= IDLE_HOLDER_MIN_BYTES).then(|| (p.pid, (p.name.clone(), mem)))
        })
        .collect();
    st.idle_gap = Some(IdleGap {
        start_ms: sample.ts_ms,
        pre_util_pct: st.prev.as_ref().and_then(|p| p.util_pct).unwrap_or(util),
        util_sum: util as f64,
        util_n: 1,
        holders,
        hang_narrated: false,
    });
}

/// `HangSuspected` — VRAM held, engines flat-dead, holder alive: the job has likely hung.
///
/// An inference of the riskiest kind, so the gate is steep: the device must be effectively
/// idle (`≤ HANG_DEVICE_UTIL_PCT`), a holder must be sitting on ≥ 1 GiB while its *own*
/// engine activity is also flat (or unreported), and that exact pattern must survive a full
/// `HANG_MIN_MS` without a break before we narrate. We anchor to the largest qualifying
/// holder at episode start and never re-anchor: the claim is that *this* allocation went
/// quiet. The episode is dropped (never narrated) the instant any premise stops holding —
/// the device wakes up, the holder exits, util goes unobservable, or even a sub-throttle
/// flicker of activity — because a hang we cannot stand fully behind is worse than silence.
fn hang_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(util) = sample.util_pct else {
        // Util unobservable: we cannot see "zero engine activity", so we cannot claim a
        // hang. Drop the episode rather than freeze a stale window across the blind spot.
        st.hang = None;
        return;
    };

    // The largest holder that is itself quiet: ≥ 1 GiB resident with its own util flat or
    // simply not reported (a hung kernel reports no per-process util — absence is expected).
    let candidate = st
        .procs
        .values()
        // Graphics-only holders (compositor, display server) sit idle on a still screen
        // by design — "likely hung" about gnome-shell would be confidently wrong.
        .filter(|p| p.kind != ProcessKind::Graphics)
        .filter(|p| p.mem_bytes.unwrap_or(0) >= HANG_HOLDER_MIN_BYTES)
        .filter(|p| p.util_pct.map(|u| u <= HANG_PROC_UTIL_PCT).unwrap_or(true))
        .max_by_key(|p| p.mem_bytes.unwrap_or(0));
    let condition = util <= HANG_DEVICE_UTIL_PCT && candidate.is_some();

    if let Some(mut ep) = st.hang.take() {
        // The anchored holder must still be alive; if it exited, `process_exited` already
        // told the story and the premise ("process still alive") is gone.
        let holder_alive = st.procs.contains_key(&ep.holder_pid);
        if util > HANG_RESET_UTIL_PCT || !holder_alive || !condition {
            // Any break ends the episode silently — continuity is the whole claim.
            return;
        }
        ep.util_sum += util as f64;
        ep.util_n += 1;
        let elapsed = sample.ts_ms.saturating_sub(ep.start_ms);
        if elapsed >= HANG_MIN_MS && !ep.fired {
            ep.fired = true;
            let mean_util = ep.util_sum / ep.util_n.max(1) as f64;
            let dur = fmt_dur_ms(elapsed);
            out.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::HangSuspected,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: format!(
                    "{name}: {} (pid {}) likely hung — held {} for {dur} with zero GPU \
                     activity, process still alive",
                    ep.holder_name,
                    ep.holder_pid,
                    fmt_bytes(ep.holder_mem),
                ),
                evidence: format!(
                    "device util mean {mean_util:.1}% over {dur} ({}..{} ms); \
                     {} (pid {}) held {} throughout while its own engine activity stayed flat",
                    ep.start_ms,
                    sample.ts_ms,
                    ep.holder_name,
                    ep.holder_pid,
                    fmt_bytes(ep.holder_mem),
                ),
            });
            // A hang is an idle gap that lasted too long to look alive; if a gap is still
            // open over this same trough, mute it so one incident is narrated once.
            if let Some(gap) = st.idle_gap.as_mut() {
                gap.hang_narrated = true;
            }
        }
        st.hang = Some(ep);
        return;
    }

    if condition {
        let holder = candidate.expect("condition implies a candidate");
        st.hang = Some(HangEpisode {
            start_ms: sample.ts_ms,
            holder_pid: holder.pid,
            holder_name: holder.name.clone(),
            holder_mem: holder.mem_bytes.unwrap_or(0),
            util_sum: util as f64,
            util_n: 1,
            fired: false,
        });
    }
}

/// `CpuSpillover` — a freshly-loaded model whose GPU stays idle while its process burns
/// CPU: the signature of a partial CPU offload (the model did not fit in VRAM).
///
/// We open a fixed `SPILLOVER_WINDOW_MS` assessment when a *new* process attaches holding
/// ≥ 2 GiB, then judge at window close: narrate only if the GPU averaged near-idle while the
/// process averaged multiple busy cores, with enough CPU samples to mean it. The assessment
/// is cancelled silently — never narrated — if the process exits mid-window, the GPU shows
/// real use at any point, or (honesty rule) we never once saw its CPU: with no CPU
/// visibility we cannot claim it is "burning CPU", so we say nothing rather than guess.
/// The same honesty rule covers the GPU side: util must have been observed on at least
/// half the window's ticks, else "the GPU is ~idle" would rest on no observation at all.
fn spillover_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    processes: &[ProcessSample],
    out: &mut Vec<Event>,
) {
    let now: HashMap<u32, &ProcessSample> = processes.iter().map(|p| (p.pid, p)).collect();

    // Open a window for each newly-attached big-memory holder. Skip the first observation:
    // those processes were already resident, not freshly loaded, so they are no story.
    if st.seen_first_procs {
        for (pid, p) in &now {
            if st.procs.contains_key(pid) || st.spillovers.contains_key(pid) {
                continue;
            }
            // A graphics-only client (a browser GPU process, a game) is not a compute
            // job that "fell back to the CPU"; only compute-capable holders qualify.
            if p.kind != ProcessKind::Graphics
                && p.mem_bytes.unwrap_or(0) >= SPILLOVER_HOLDER_MIN_BYTES
            {
                st.spillovers.insert(
                    *pid,
                    Spillover {
                        name: p.name.clone(),
                        mem_bytes: p.mem_bytes.unwrap_or(0),
                        start_ms: sample.ts_ms,
                        util_sum: 0.0,
                        util_n: 0,
                        cpu_sum: 0.0,
                        cpu_n: 0,
                        tick_n: 0,
                    },
                );
            }
        }
    }

    if st.spillovers.is_empty() {
        return;
    }

    // A device showing real use cancels every open assessment at once: the premise of the
    // whole inference is that the GPU is idle, and one busy reading refutes it.
    let gpu_busy = sample
        .util_pct
        .map(|u| u >= SPILLOVER_BUSY_UTIL_PCT)
        .unwrap_or(false);

    let mut to_emit: Vec<Event> = Vec::new();
    st.spillovers.retain(|pid, sp| {
        if gpu_busy {
            return false;
        }
        let Some(p) = now.get(pid) else {
            // Exited mid-window: cancelled silently (its `process_exited` fact stands).
            return false;
        };
        sp.tick_n += 1;
        if let Some(u) = sample.util_pct {
            sp.util_sum += u as f64;
            sp.util_n += 1;
        }
        if let Some(c) = p.cpu_pct {
            sp.cpu_sum += c as f64;
            sp.cpu_n += 1;
        }

        if sample.ts_ms.saturating_sub(sp.start_ms) < SPILLOVER_WINDOW_MS {
            return true; // window still open
        }

        // Window closed — judge. Means require samples; no CPU sample at all means no CPU
        // visibility, and we refuse to claim a CPU burn we never observed. Symmetrically,
        // util must have been *observed* on at least half the window's ticks: a blind
        // window (util None throughout) would otherwise mean 0% and fabricate "the GPU
        // is ~idle" with zero actual GPU evidence.
        let util_grounded =
            sp.util_n > 0 && sp.util_n * 100 >= sp.tick_n * SPILLOVER_MIN_UTIL_COVERAGE_PCT;
        let mean_util = sp.util_sum / sp.util_n.max(1) as f64;
        let mean_cpu = sp.cpu_sum / sp.cpu_n.max(1) as f64;
        if util_grounded
            && sp.cpu_n >= SPILLOVER_MIN_CPU_SAMPLES
            && mean_util < SPILLOVER_MAX_MEAN_UTIL_PCT
            && mean_cpu >= SPILLOVER_MIN_MEAN_CPU_PCT
        {
            let span = fmt_dur_ms(sample.ts_ms.saturating_sub(sp.start_ms));
            to_emit.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::CpuSpillover,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: format!(
                    "{} (pid {pid}) loaded {} but {name} is ~idle while its CPU runs hot \
                     — likely partial CPU offload (model may not fit in VRAM)",
                    sp.name,
                    fmt_bytes(sp.mem_bytes),
                ),
                evidence: format!(
                    "over {span} ({}..{} ms): {name} util mean {mean_util:.1}%, \
                     {} (pid {pid}) CPU mean {mean_cpu:.0}% of one core ({} samples)",
                    sp.start_ms, sample.ts_ms, sp.name, sp.cpu_n,
                ),
            });
        }
        false // window done either way
    });
    out.extend(to_emit);
}

fn vram_pressure_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    mem_total: Option<u64>,
    out: &mut Vec<Event>,
) {
    let (Some(used), Some(total)) = (sample.mem_used_bytes, mem_total) else {
        return;
    };
    if total == 0 {
        return;
    }

    // A sharp drop (process exit, allocator reset) invalidates the trend: an endpoint
    // slope over a window straddling the old peak would understate the *current* climb
    // rate — wrong in the dangerous direction. Restart the window instead.
    if let Some(&(_, last_used)) = st.vram_window.back() {
        if last_used.saturating_sub(used) > total / 20 {
            st.vram_window.clear();
        }
    }

    st.vram_window.push_back((sample.ts_ms, used));
    while let Some(&(t0, _)) = st.vram_window.front() {
        if sample.ts_ms.saturating_sub(t0) > VRAM_WINDOW_MS {
            st.vram_window.pop_front();
        } else {
            break;
        }
    }

    let frac = used as f64 / total as f64;
    if frac < VRAM_PRESSURE_FRAC {
        return;
    }
    let (&(t0, b0), &(t1, b1)) = match (st.vram_window.front(), st.vram_window.back()) {
        (Some(a), Some(b)) if t_span(a, b) >= VRAM_MIN_SPAN_MS => (a, b),
        _ => return,
    };
    let span_min = (t1 - t0) as f64 / 60_000.0;
    let slope_per_min = (b1 as f64 - b0 as f64) / span_min;
    if slope_per_min < VRAM_MIN_SLOPE_BYTES_PER_MIN {
        return;
    }
    if let Some(last) = st.last_pressure_evt {
        if sample.ts_ms.saturating_sub(last) < VRAM_COOLDOWN_MS {
            return;
        }
    }
    st.last_pressure_evt = Some(sample.ts_ms);

    let headroom = total.saturating_sub(used) as f64;
    let eta_min = headroom / slope_per_min;
    // Only name a "largest holder" when at least one process has a *known* size —
    // with mem_bytes all-None (WSL2, unprivileged fdinfo) max_by_key would crown an
    // arbitrary process on zero evidence.
    let grower = st
        .procs
        .values()
        .filter(|p| p.mem_bytes.is_some())
        .max_by_key(|p| p.mem_bytes)
        .map(|p| format!(" (largest holder: {} pid {})", p.name, p.pid))
        .unwrap_or_default();

    out.push(Event {
        ts_ms: sample.ts_ms,
        device: device.clone(),
        kind: EventKind::VramPressure,
        severity: Severity::Warning,
        confidence: Confidence::Likely,
        title: format!(
            "{name} VRAM {:.0}% and climbing ~{}/min — likely full in ~{:.0} min{grower}",
            frac * 100.0,
            fmt_bytes(slope_per_min as u64),
            eta_min
        ),
        evidence: format!(
            "used {}/{} ({:.1}%); slope +{}/min over last {:.1} min (linear extrapolation)",
            fmt_bytes(used),
            fmt_bytes(total),
            frac * 100.0,
            fmt_bytes(slope_per_min as u64),
            span_min
        ),
    });
}

/// Smallest power-limit change narrated, milliwatts — below this is rounding between
/// driver reads, not somebody moving the cap.
const POWER_LIMIT_MIN_DELTA_MW: u32 = 1_000;

fn power_limit_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(now) = sample.power_limit_mw else {
        return; // unobservable this tick: keep the last observed value, claim nothing
    };
    if let Some(prev) = st.last_power_limit_mw {
        if prev.abs_diff(now) >= POWER_LIMIT_MIN_DELTA_MW {
            let lowered = now < prev;
            out.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::PowerLimitChanged,
                severity: if lowered {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                confidence: Confidence::Fact,
                title: format!(
                    "{name} power limit {} {}→{} W",
                    if lowered { "lowered" } else { "raised" },
                    fmt_watts(prev),
                    fmt_watts(now)
                ),
                evidence: format!(
                    "enforced power limit read {prev} mW, now {now} mW{}",
                    match sample.power_mw {
                        Some(p) => format!("; drawing {} W at the change", fmt_watts(p)),
                        None => String::new(),
                    }
                ),
            });
        }
    }
    st.last_power_limit_mw = Some(now);
}

fn ecc_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(now) = sample.ecc_uncorrected else {
        return; // no ECC on this part, ECC disabled, or a blind tick — never "zero"
    };
    match st.last_ecc {
        Some(prev) if now > prev => out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::EccError,
            severity: Severity::Critical,
            confidence: Confidence::Fact,
            title: format!(
                "{name} reported {} new uncorrectable ECC memory error{} ({now} since driver load)",
                now - prev,
                if now - prev == 1 { "" } else { "s" }
            ),
            evidence: format!(
                "volatile uncorrected ECC counter {prev} → {now}; uncorrectable errors \
                 corrupt the data a kernel reads and usually precede an Xid or a job abort"
            ),
        }),
        None if now > 0 => out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::EccError,
            severity: Severity::Warning,
            confidence: Confidence::Fact,
            title: format!(
                "{name} already has {now} uncorrectable ECC memory error{} since driver load",
                if now == 1 { "" } else { "s" }
            ),
            evidence: format!(
                "volatile uncorrected ECC counter read {now} at the first observation of \
                 this session; when they occurred is not knowable from the counter"
            ),
        }),
        // Equal, or lower (a driver reload resets the volatile counter): nothing new.
        _ => {}
    }
    st.last_ecc = Some(now);
}

/// Device util that counts as "busy" for the degraded-link check: the link trains up to
/// its full generation under real load, so a low generation is only a story while the GPU
/// is working.
const PCIE_BUSY_UTIL_PCT: f32 = 50.0;
/// How long the busy-and-below-max pattern must hold, unbroken, before it is narrated.
const PCIE_DEGRADED_MIN_MS: u64 = 60_000;

/// Only the link GENERATION is judged; the width never is. Measured on a laptop RTX 4090
/// (driver 580): NVML's "max link width" reads x16 while the board runs x8 under load by
/// design — the "device and system" maximum is in practice the GPU's own capability, so a
/// width comparison would narrate "likely degraded" on healthy x8-wired laptops. The
/// generation, by contrast, trained to its maximum (Gen4) under load on the same machine:
/// a busy GPU stuck below its max generation is the riser/seat/signal-integrity story.
/// The width still rides in the narration and evidence as context.
fn pcie_link_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    max: Option<(u32, u32)>,
    out: &mut Vec<Event>,
) {
    let (Some((max_gen, max_width)), Some(gen)) = (max, sample.pcie_gen) else {
        st.pcie = None; // no baseline or a blind tick: the "unbroken" premise is gone
        return;
    };
    let width = sample.pcie_width;
    if gen >= max_gen {
        // Observed at full generation: the episode (and the narrated latch) are over.
        st.pcie = None;
        st.pcie_narrated = false;
        return;
    }
    let busy = sample.util_pct.filter(|u| *u >= PCIE_BUSY_UTIL_PCT);
    let Some(util) = busy else {
        st.pcie = None; // idle link power management is normal — never a story
        return;
    };
    if st.pcie_narrated {
        return;
    }
    let ep = st.pcie.get_or_insert(PcieEpisode {
        start_ms: sample.ts_ms,
        util_sum: 0.0,
        util_n: 0,
        min_gen: gen,
        min_width: width.unwrap_or(0),
    });
    ep.util_sum += util as f64;
    ep.util_n += 1;
    ep.min_gen = ep.min_gen.min(gen);
    if let Some(w) = width {
        ep.min_width = if ep.min_width == 0 {
            w
        } else {
            ep.min_width.min(w)
        };
    }
    let held = sample.ts_ms.saturating_sub(ep.start_ms);
    if held < PCIE_DEGRADED_MIN_MS {
        return;
    }
    let mean = ep.util_sum / ep.util_n.max(1) as f64;
    let width_note = if ep.min_width > 0 {
        format!(" x{}", ep.min_width)
    } else {
        String::new()
    };
    out.push(Event {
        ts_ms: sample.ts_ms,
        device: device.clone(),
        kind: EventKind::PcieLinkDegraded,
        severity: Severity::Warning,
        confidence: Confidence::Likely,
        title: format!(
            "{name} PCIe link likely degraded — Gen{}{width_note} under load for {} (supports Gen{max_gen})",
            ep.min_gen,
            fmt_dur_ms(held)
        ),
        evidence: format!(
            "link generation at or below Gen{} for {} while device util averaged {mean:.0}% \
             (≥{PCIE_BUSY_UTIL_PCT:.0}% every tick); reported maximum Gen{max_gen} \
             (width x{max_width} reported max, not judged). Links slow down at idle by \
             design, so only a busy GPU is judged; a riser, a loose seat, or signal \
             integrity are common causes",
            ep.min_gen,
            fmt_dur_ms(held)
        ),
    });
    st.pcie = None;
    st.pcie_narrated = true;
}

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
mod tests {
    //! CPU-spillover observed-util coverage floor — regression tests for the honesty rule
    //! that "the GPU is ~idle" must rest on real util observations, never on a mean over
    //! zero (or too few) samples. The broader event-derivation suite lives in `lib.rs`;
    //! these mirror its synthetic 1 Hz trace style.

    use super::*;

    /// A 1 Hz sample whose util may be absent — exercises the coverage-floor paths.
    fn opt_sample(ts_ms: u64, util_pct: Option<f32>) -> DynamicSample {
        DynamicSample {
            ts_ms,
            util_pct,
            util_engine: None,
            mem_used_bytes: Some(8 << 30),
            power_mw: None,
            temp_c: None,
            fan_pct: None,
            sm_clock_mhz: None,
            mem_clock_mhz: None,
            encoder_pct: None,
            decoder_pct: None,
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
            ..Default::default()
        }
    }

    /// Build a process holding `mem` bytes, with optional self-util and CPU%.
    fn proc_with(
        pid: u32,
        name: &str,
        mem: u64,
        util_pct: Option<f32>,
        cpu_pct: Option<f32>,
    ) -> ProcessSample {
        ProcessSample {
            pid,
            name: name.into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(mem),
            util_pct,
            cpu_pct,
            container: None,
            cmdline: None,
            user: None,
            start_ms: None,
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
        }
    }

    /// Drive a 1 Hz trace with an optional util value, holding `procs` constant across it.
    fn drive_opt(
        engine: &mut EventEngine,
        dev: &DeviceId,
        ts_range: std::ops::RangeInclusive<u64>,
        util_pct: Option<f32>,
        procs: &[ProcessSample],
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for ts in ts_range.step_by(1000) {
            out.extend(engine.observe(
                dev,
                &opt_sample(ts, util_pct),
                Some(procs),
                Some(16 << 30),
                None,
            ));
        }
        out
    }

    /// Util `None` on every tick of the window: the source cannot observe the GPU at all.
    /// Before the coverage floor, the mean read as 0/max(1) = 0% and passed the idle gate —
    /// narrating "the GPU is ~idle" with zero actual GPU evidence. Must stay silent.
    #[test]
    fn spillover_silent_when_util_unobserved_all_window() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());

        // Baseline tick with no procs so the model reads as freshly attached.
        drive_opt(&mut engine, &dev, 0..=0, None, &[]);
        // Hot CPU the whole window, but device util is None throughout.
        let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
        let out = drive_opt(&mut engine, &dev, 1_000..=91_000, None, &ollama);
        assert!(
            out.iter().all(|e| e.kind != EventKind::CpuSpillover),
            "util never observed — the GPU-idle claim has no evidence and must stay silent"
        );
    }

    /// Util observed on fewer than half the window's ticks (31 of 91), all of them low:
    /// the observed mean would pass the idle gate, but the coverage floor refuses the
    /// judgment — too much of the window is a blind spot to mean it.
    #[test]
    fn spillover_silent_when_util_coverage_below_half_window() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());

        drive_opt(&mut engine, &dev, 0..=0, None, &[]);
        let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
        // Blind for the first 60 ticks, observed-low for the last 31.
        let mut out = drive_opt(&mut engine, &dev, 1_000..=60_000, None, &ollama);
        out.extend(drive_opt(
            &mut engine,
            &dev,
            61_000..=91_000,
            Some(5.0),
            &ollama,
        ));
        assert!(
            out.iter().all(|e| e.kind != EventKind::CpuSpillover),
            "31 of 91 ticks observed is below half-window coverage — must stay silent"
        );
    }

    /// Coverage just over the floor (46 of 91 ticks observed, all low) restores the claim:
    /// the floor blocks blindness, not legitimate partial visibility.
    #[test]
    fn spillover_fires_once_coverage_reaches_half_window() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());

        drive_opt(&mut engine, &dev, 0..=0, None, &[]);
        let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
        // Blind for 45 ticks, observed-low for 46: 46/91 clears the half-window floor.
        let mut out = drive_opt(&mut engine, &dev, 1_000..=45_000, None, &ollama);
        out.extend(drive_opt(
            &mut engine,
            &dev,
            46_000..=91_000,
            Some(5.0),
            &ollama,
        ));
        let n = out
            .iter()
            .filter(|e| e.kind == EventKind::CpuSpillover)
            .count();
        assert_eq!(
            n, 1,
            "46 of 91 ticks observed clears the floor — the grounded claim must narrate once"
        );
    }

    /// The fully-observed near-idle window still narrates: the floor must not silence the
    /// textbook case it exists to protect.
    #[test]
    fn spillover_still_fires_with_observed_low_util() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());

        drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
        let ollama = vec![proc_with(7777, "ollama", 12 << 30, Some(0.0), Some(310.0))];
        let out = drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &ollama);
        let n = out
            .iter()
            .filter(|e| e.kind == EventKind::CpuSpillover)
            .count();
        assert_eq!(
            n, 1,
            "fully-observed near-idle GPU plus hot CPU must still narrate exactly once"
        );
    }

    /// A graphics-only client that attaches with a big allocation and burns CPU beside a
    /// near-idle GPU (a game loading, a browser GPU process) is not a compute job that
    /// "fell back to the CPU": CpuSpillover must stay silent. A Compute holder with the
    /// identical trace narrates (the control), and C+G / Unknown still qualify.
    #[test]
    fn spillover_never_blames_a_graphics_only_holder() {
        let dev = DeviceId("test".into());
        let run = |kind: ProcessKind| {
            let mut engine = EventEngine::new();
            engine.register_device(dev.clone(), "GPU0".into());
            drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
            let p = ProcessSample {
                kind,
                ..proc_with(4242, "steam-game", 6 << 30, Some(0.0), Some(400.0))
            };
            drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &[p])
                .into_iter()
                .filter(|e| e.kind == EventKind::CpuSpillover)
                .count()
        };
        assert_eq!(
            run(ProcessKind::Graphics),
            0,
            "graphics-only never qualifies"
        );
        assert_eq!(run(ProcessKind::Compute), 1, "control: compute narrates");
        assert_eq!(run(ProcessKind::Both), 1);
        assert_eq!(
            run(ProcessKind::Unknown),
            1,
            "fdinfo that cannot tell still counts"
        );
    }

    /// Hang with BOTH a larger compositor and a compute holder attached: the episode
    /// anchors to the compute holder, never to the bigger graphics allocation.
    #[test]
    fn hang_anchors_to_the_compute_holder_beside_a_bigger_compositor() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());
        let shell = ProcessSample {
            kind: ProcessKind::Graphics,
            ..proc_with(1800, "gnome-shell", 6 << 30, Some(0.0), None)
        };
        let job = proc_with(7000, "python3", 2 << 30, Some(0.0), None);
        let out = drive_opt(&mut engine, &dev, 0..=900_000, Some(0.0), &[shell, job]);
        let hang = out
            .iter()
            .find(|e| e.kind == EventKind::HangSuspected)
            .expect("the compute holder is a hang candidate");
        assert!(hang.title.contains("python3"), "{}", hang.title);
        assert!(!hang.title.contains("gnome-shell"), "{}", hang.title);
    }

    /// A busy 1 Hz sample carrying the state-change fields under test.
    fn state_sample(
        ts_ms: u64,
        util: f32,
        power_limit_mw: Option<u32>,
        link: Option<(u32, u32)>,
        ecc: Option<u64>,
    ) -> DynamicSample {
        DynamicSample {
            power_limit_mw,
            pcie_gen: link.map(|l| l.0),
            pcie_width: link.map(|l| l.1),
            ecc_uncorrected: ecc,
            ..opt_sample(ts_ms, Some(util))
        }
    }

    fn kinds(out: &[Event], k: EventKind) -> Vec<&Event> {
        out.iter().filter(|e| e.kind == k).collect()
    }

    #[test]
    fn power_limit_change_is_a_fact_and_a_blind_tick_is_not_a_change() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("d".into());
        engine.register_device(dev.clone(), "GPU0".into());
        let mut out = Vec::new();
        for (ts, pl) in [
            (0, Some(450_000)),
            (1_000, Some(450_200)), // sub-watt jitter: silent
            (2_000, None),          // blind: silent, value kept
            (3_000, Some(450_000)), // same as before the blind tick: silent
            (4_000, Some(350_000)), // lowered: Warning
            (5_000, Some(400_000)), // raised: Info
        ] {
            out.extend(engine.observe(
                &dev,
                &state_sample(ts, 90.0, pl, None, None),
                Some(&[]),
                None,
                None,
            ));
        }
        let ev = kinds(&out, EventKind::PowerLimitChanged);
        assert_eq!(
            ev.len(),
            2,
            "{:?}",
            ev.iter().map(|e| &e.title).collect::<Vec<_>>()
        );
        assert_eq!(ev[0].severity, Severity::Warning);
        assert_eq!(ev[0].confidence, Confidence::Fact);
        assert!(ev[0].title.contains("lowered 450→350 W"), "{}", ev[0].title);
        assert_eq!(ev[1].severity, Severity::Info);
        assert!(ev[1].title.contains("raised 350→400 W"), "{}", ev[1].title);
    }

    #[test]
    fn ecc_counter_rise_is_critical_and_none_is_never_zero() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("d".into());
        engine.register_device(dev.clone(), "GPU0".into());
        let mut out = Vec::new();
        for (ts, ecc) in [
            (0, None),
            (1_000, Some(0)),
            (2_000, None),
            (3_000, Some(0)),
            (4_000, Some(2)),
        ] {
            out.extend(engine.observe(
                &dev,
                &state_sample(ts, 90.0, None, None, ecc),
                Some(&[]),
                None,
                None,
            ));
        }
        let ev = kinds(&out, EventKind::EccError);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].severity, Severity::Critical);
        assert!(
            ev[0].title.contains("2 new uncorrectable"),
            "{}",
            ev[0].title
        );

        // A counter already non-zero on first sight is narrated once, as pre-existing.
        let mut engine = EventEngine::new();
        let out = engine.observe(
            &dev,
            &state_sample(0, 90.0, None, None, Some(3)),
            Some(&[]),
            None,
            None,
        );
        let ev = kinds(&out, EventKind::EccError);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].severity, Severity::Warning);
        assert!(ev[0].title.contains("already has 3"), "{}", ev[0].title);
        // A driver reload resets the volatile counter downward: nothing new to say.
        let out = engine.observe(
            &dev,
            &state_sample(1_000, 90.0, None, None, Some(0)),
            Some(&[]),
            None,
            None,
        );
        assert!(kinds(&out, EventKind::EccError).is_empty());
    }

    #[test]
    fn pcie_link_degraded_needs_a_busy_unbroken_minute_and_narrates_once() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("d".into());
        engine.register_device(dev.clone(), "GPU0".into());
        engine.register_pcie_max(dev.clone(), Some(4), Some(16));
        let drive = |engine: &mut EventEngine,
                     range: std::ops::RangeInclusive<u64>,
                     util: f32,
                     link: (u32, u32)| {
            let mut out = Vec::new();
            for ts in range.step_by(1000) {
                out.extend(engine.observe(
                    &dev,
                    &state_sample(ts, util, None, Some(link), None),
                    Some(&[]),
                    None,
                    None,
                ));
            }
            out
        };
        // Idle at Gen1: link power management, never a story.
        let out = drive(&mut engine, 0..=120_000, 3.0, (1, 8));
        assert!(
            kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
            "idle downclock is normal"
        );
        // Busy at full generation but x8 against a reported x16 — the measured laptop
        // case: width is never judged, so this is silent.
        let out = drive(&mut engine, 121_000..=300_000, 95.0, (4, 8));
        assert!(
            kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
            "an x8-wired laptop under load is healthy"
        );
        // Busy at Gen2 for 59s, then util drops: the unbroken premise breaks, silent.
        let mut out = drive(&mut engine, 301_000..=359_000, 95.0, (2, 16));
        out.extend(drive(&mut engine, 360_000..=361_000, 20.0, (2, 16)));
        assert!(
            kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
            "59s is under the bar"
        );
        // Busy at Gen2 for a full minute: narrated once, hedged.
        let out = drive(&mut engine, 362_000..=500_000, 95.0, (2, 16));
        let ev = kinds(&out, EventKind::PcieLinkDegraded);
        assert_eq!(ev.len(), 1, "one bad seat narrates once, not every minute");
        assert_eq!(ev[0].confidence, Confidence::Likely);
        assert!(ev[0].title.contains("likely"), "{}", ev[0].title);
        assert!(
            ev[0].title.contains("Gen2 x16") && ev[0].title.contains("supports Gen4"),
            "{}",
            ev[0].title
        );
        // Back at full generation re-arms; a new degraded minute narrates again.
        let mut out = drive(&mut engine, 501_000..=502_000, 95.0, (4, 16));
        out.extend(drive(&mut engine, 503_000..=570_000, 95.0, (3, 16)));
        assert_eq!(kinds(&out, EventKind::PcieLinkDegraded).len(), 1);
    }

    #[test]
    fn pcie_link_check_is_silent_without_a_registered_baseline() {
        let mut engine = EventEngine::new();
        let dev = DeviceId("d".into());
        let mut out = Vec::new();
        for ts in (0..=200_000).step_by(1000) {
            out.extend(engine.observe(
                &dev,
                &state_sample(ts, 95.0, None, Some((1, 4)), None),
                Some(&[]),
                None,
                None,
            ));
        }
        assert!(
            kinds(&out, EventKind::PcieLinkDegraded).is_empty(),
            "no maximum, no claim"
        );
    }

    // ---- graphics-holder exclusion (IdleGap / HangSuspected / CpuSpillover) ----------
    //
    // A compositor (gnome-shell, Xorg, a browser's GPU process) holds VRAM all session and
    // idles whenever the screen is still. Each test drives the SAME trace twice: with a
    // Compute holder it must narrate (so the trace is a real trigger), with that holder
    // marked Graphics it must stay silent — removing the `kind != Graphics` filter at any
    // of the three sites fails exactly one of these.

    fn holder(kind: ProcessKind, mem: u64, cpu: Option<f32>) -> Vec<ProcessSample> {
        vec![ProcessSample {
            kind,
            ..proc_with(4242, "gnome-shell", mem, Some(0.0), cpu)
        }]
    }

    fn count(out: &[Event], k: EventKind) -> usize {
        out.iter().filter(|e| e.kind == k).count()
    }

    /// 40 s busy, 15 s idle, recovery — the IdleGap trigger, holder attached throughout.
    fn idle_gap_trace(kind: ProcessKind) -> Vec<Event> {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());
        let p = holder(kind, 1 << 30, None);
        let mut out = drive_opt(&mut engine, &dev, 0..=40_000, Some(80.0), &p);
        out.extend(drive_opt(&mut engine, &dev, 41_000..=55_000, Some(5.0), &p));
        out.extend(drive_opt(
            &mut engine,
            &dev,
            56_000..=58_000,
            Some(80.0),
            &p,
        ));
        out
    }

    #[test]
    fn idle_gap_never_anchors_on_a_graphics_holder() {
        assert_eq!(
            count(&idle_gap_trace(ProcessKind::Compute), EventKind::IdleGap),
            1,
            "the trace is a real IdleGap trigger for a compute holder"
        );
        assert_eq!(
            count(&idle_gap_trace(ProcessKind::Graphics), EventKind::IdleGap),
            0,
            "a compositor idling on a still screen is not a dataloader stall"
        );
    }

    /// 11 minutes of a flat-dead device with a ≥1 GiB quiet holder — the hang trigger.
    fn hang_trace(kind: ProcessKind) -> Vec<Event> {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());
        let p = holder(kind, 4 << 30, None);
        drive_opt(&mut engine, &dev, 0..=660_000, Some(1.0), &p)
    }

    #[test]
    fn hang_never_anchors_on_a_graphics_holder() {
        assert_eq!(
            count(&hang_trace(ProcessKind::Compute), EventKind::HangSuspected),
            1,
            "the trace is a real hang trigger for a compute holder"
        );
        assert_eq!(
            count(&hang_trace(ProcessKind::Graphics), EventKind::HangSuspected),
            0,
            "gnome-shell holding VRAM at 0% is not 'likely hung'"
        );
    }

    /// A new 12 GiB holder on an idle GPU with a hot CPU — the spillover trigger.
    fn spillover_trace(kind: ProcessKind) -> Vec<Event> {
        let mut engine = EventEngine::new();
        let dev = DeviceId("test".into());
        engine.register_device(dev.clone(), "GPU0".into());
        drive_opt(&mut engine, &dev, 0..=0, Some(3.0), &[]);
        let p = holder(kind, 12 << 30, Some(310.0));
        drive_opt(&mut engine, &dev, 1_000..=91_000, Some(5.0), &p)
    }

    #[test]
    fn spillover_never_judges_a_graphics_client() {
        assert_eq!(
            count(
                &spillover_trace(ProcessKind::Compute),
                EventKind::CpuSpillover
            ),
            1,
            "the trace is a real spillover trigger for a compute holder"
        );
        assert_eq!(
            count(
                &spillover_trace(ProcessKind::Graphics),
                EventKind::CpuSpillover
            ),
            0,
            "a graphics client is not a compute job that fell back to the CPU"
        );
    }
}

/// Break-it: the event engine under hostile streams — garbage metrics (NaN, ±inf,
/// negative, >100%), absent fields, process lists that churn or fail, and timestamps
/// that jump backwards, forwards by years, sit at 0 or near u64::MAX. Invariants: never
/// panic; every event names the observed device and carries a non-empty title.
#[cfg(test)]
mod fuzz {
    use super::*;
    use crate::fuzz::Rng;
    use crate::model::ThrottleReasons;

    #[test]
    fn durations_at_the_u64_edge_never_wrap_to_zero() {
        assert_eq!(fmt_dur_ms(3_900), "4s");
        let huge = fmt_dur_ms(u64::MAX);
        assert_ne!(huge, "0s");
        assert!(huge.ends_with('s') && huge.contains('m'), "{huge}");
    }

    fn opt<T>(rng: &mut Rng, f: impl FnOnce(&mut Rng) -> T) -> Option<T> {
        if rng.chance(4) {
            None
        } else {
            Some(f(rng))
        }
    }

    #[test]
    fn event_engine_survives_hostile_streams_and_clock_jumps() {
        let mut rng = Rng::new(0xE7E);
        let devs: Vec<DeviceId> = (0..3).map(|i| DeviceId(format!("fuzz:{i}"))).collect();
        let mut eng = EventEngine::new();
        for (i, d) in devs.iter().enumerate() {
            eng.register_device(d.clone(), format!("GPU{i}"));
            eng.register_pcie_max(d.clone(), Some(4), Some(16));
        }
        let mut ts: u64 = 1_700_000_000_000;
        for step in 0..40_000u64 {
            ts = match rng.below(20) {
                0 => ts.saturating_sub(rng.below(7_200_000)), // clock stepped back
                1 => ts.saturating_add(rng.below(400 * 86_400_000)), // forward by up to a year
                2 => *rng.pick(&[0, 1, u64::MAX, u64::MAX - 1_000]),
                _ => ts.saturating_add(rng.below(2_000)),
            };
            let d = rng.pick(&devs).clone();
            let s = DynamicSample {
                ts_ms: ts,
                util_pct: opt(&mut rng, |rng| rng.f32_any()),
                mem_used_bytes: opt(&mut rng, |rng| rng.u64_edge()),
                power_mw: opt(&mut rng, |rng| rng.next() as u32),
                temp_c: opt(&mut rng, |rng| rng.f32_any()),
                throttle: opt(&mut rng, |rng| ThrottleReasons {
                    thermal: rng.chance(2),
                    power_cap: rng.chance(3),
                    hw_slowdown: rng.chance(5),
                    sync_boost: false,
                    other: rng.chance(7),
                }),
                power_limit_mw: opt(&mut rng, |rng| rng.next() as u32),
                pcie_gen: opt(&mut rng, |rng| rng.below(6) as u32),
                pcie_width: opt(&mut rng, |rng| rng.below(17) as u32),
                ecc_uncorrected: opt(&mut rng, |rng| rng.u64_edge()),
                ..Default::default()
            };
            let procs: Vec<ProcessSample> = (0..rng.below(6))
                .map(|_| ProcessSample {
                    pid: rng.below(8) as u32,
                    name: rng.text(6),
                    mem_bytes: opt(&mut rng, |rng| rng.u64_edge()),
                    util_pct: opt(&mut rng, |rng| rng.f32_any()),
                    cpu_pct: opt(&mut rng, |rng| rng.f32_any()),
                    ..Default::default()
                })
                .collect();
            let listed = (!rng.chance(10)).then_some(procs.as_slice());
            let mem_total = opt(&mut rng, |rng| rng.u64_edge());
            let slowdown = opt(&mut rng, |rng| rng.f32_any());
            for e in eng.observe(&d, &s, listed, mem_total, slowdown) {
                assert_eq!(e.device, d, "step {step}");
                assert!(!e.title.is_empty(), "step {step}: {e:?}");
            }
        }
    }
}
