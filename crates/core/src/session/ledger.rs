//! The session's process ledger — ONE implementation both frontends fold into (the TUI
//! keys devices by tab index, the GUI by [`crate::DeviceId`]; they used to keep
//! near-line-for-line copies that drifted: the GUI lacked the big-frame co-resident fast
//! path and counted dropped exits globally).
//!
//! Fed once per collected frame (per device, and only alongside a SUCCESSFUL process
//! probe — `processes: null` is an unknown list, and no exit may be derived from it), it
//! keeps for each process:
//! - a bounded per-pid series of its VRAM/util/CPU/host memory (the sparklines),
//! - its observed span (first/last frame it was listed in) and peak VRAM with its time,
//! - the DEVICE energy integrated over the intervals it was attached — per-process
//!   energy is not measurable, so this is only ever presented as "device energy while it
//!   ran", with the co-resident processes counted alongside,
//!
//! and moves a process to the "left the GPU" list (newest first, capped, overflow
//! counted per device) the frame it is no longer listed. Leaving the GPU is not exiting:
//! each departure records what the OS says about the process ([`LivenessProbe`]), and
//! the same identity re-attaching moves its record back to the live list. A process
//! already attached at a device's FIRST observed list is flagged `before_session`: its
//! first sighting is not its start.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::hash::Hash;

use super::SERIES_WINDOW_MS;
use super::{interval_energy, EnergyTally, PowerPoint, ProcPoint, EXITED_CAP, OTHERS_CAP};
use crate::model::{DynamicSample, ProcessSample};

/// An exited process keeps its sparkline series this long after it left; afterwards only
/// its summary (seen-for, peak VRAM, energy) is kept.
pub const EXITED_DETAIL_KEEP_MS: u64 = 10 * 60_000;

/// Per device, the sparkline series keeps one point per frame for up to this many
/// attached processes. Past it, each process keeps one point every `ceil(n / this)`
/// frames, so a device's series memory is bounded by this × the window's frames
/// whatever the process count: at the documented scale (5,000 processes per GPU, 16
/// GPUs, all long-running) one point per process per frame for the 10-minute window
/// was 48M points — gigabytes. The points carry their own timestamps, and the span the
/// popup states ("last 10m observed") is unchanged; only the resolution is coarser.
pub const SERIES_FULL_PROCS: usize = 256;

/// Signals remembered per process (the oldest fall off).
pub const SIGNALS_KEPT: usize = 8;

/// A device key: the TUI's tab index or the GUI's `DeviceId`.
pub trait DevKey: Clone + Eq + Hash + std::fmt::Debug {}
impl<T: Clone + Eq + Hash + std::fmt::Debug> DevKey for T {}

/// One signal this session delivered to a process: what was sent and when — never what
/// the process did with it (a SIGSTOP someone else answered with SIGCONT is not tracked
/// as "paused").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SentSignal {
    pub ts_ms: u64,
    pub name: &'static str,
}

/// Identity of one process run on one device: a recycled pid is a different run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcKey<K> {
    pub dev: K,
    pub pid: u32,
    pub first_seen_ms: u64,
}

/// Everything the session knows about one process on one device.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcRecord<K> {
    pub dev: K,
    /// The latest observation (identity, cmdline, user, current metrics).
    pub sample: ProcessSample,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
    /// Already attached at this device's FIRST observed process list: it was running
    /// before gpuviewer looked, so `first_seen_ms` is not when it started.
    pub before_session: bool,
    pub peak_mem: Option<u64>,
    /// The frame the peak was first reached.
    pub peak_mem_ms: Option<u64>,
    /// Last [`SERIES_WINDOW_MS`] of observations, oldest first.
    pub series: VecDeque<ProcPoint>,
    pub energy: EnergyTally,
    /// Signals THIS session delivered to it, oldest first, at most [`SIGNALS_KEPT`].
    pub signals: Vec<SentSignal>,
}

impl<K: Clone> ProcRecord<K> {
    pub fn key(&self) -> ProcKey<K> {
        ProcKey {
            dev: self.dev.clone(),
            pid: self.sample.pid,
            first_seen_ms: self.first_seen_ms,
        }
    }

    /// How long the process was SEEN on the GPU — first to last observation. Not its
    /// lifetime: only attach→leave as observed.
    pub fn seen_for_ms(&self) -> u64 {
        self.last_seen_ms.saturating_sub(self.first_seen_ms)
    }
}

/// A process that left the GPU this session.
#[derive(Clone, Debug, PartialEq)]
pub struct ExitedRecord<K> {
    pub rec: ProcRecord<K>,
    /// The frame at which it was first observed GONE — it left somewhere between
    /// `rec.last_seen_ms` and this.
    pub gone_ms: u64,
    /// What the OS says about the PROCESS (not its GPU use): `Some(true)` = the same
    /// process (pid + start time) is still running — it only released the GPU;
    /// `Some(false)` = it exited; `None` = cannot tell (no start time, no probe, or a
    /// simulated device). Re-checked each frame while `Some(true)`.
    pub still_running: Option<bool>,
}

/// Asks the OS whether `(pid, start_ms)` is still the same running process
/// ([`crate::proc_signal::still_running`] for a real device).
pub type LivenessProbe = fn(u32, Option<u64>) -> Option<bool>;

/// The same process identity: pid plus the OS start time when both sides know it, else
/// the name (a recycled pid with an unknown start is only matched by name).
pub fn same_identity(a: &ProcessSample, b: &ProcessSample) -> bool {
    a.pid == b.pid
        && match (a.start_ms, b.start_ms) {
            (Some(x), Some(y)) => x == y,
            (None, None) => a.name == b.name,
            _ => false,
        }
}

/// One device's part of the ledger.
#[derive(Clone, Debug)]
struct DevState<K> {
    live: BTreeMap<u32, ProcRecord<K>>,
    /// Frames folded for this device (the series stride's clock).
    frames: u64,
    /// Exited records of this device pushed past [`EXITED_CAP`].
    exited_dropped: usize,
    seen_first: bool,
    prev: Option<PowerPoint>,
}

impl<K> Default for DevState<K> {
    fn default() -> Self {
        Self {
            live: BTreeMap::new(),
            frames: 0,
            exited_dropped: 0,
            seen_first: false,
            prev: None,
        }
    }
}

/// See the module docs.
#[derive(Clone, Debug)]
pub struct Ledger<K> {
    devs: HashMap<K, DevState<K>>,
    /// Newest first, at most [`EXITED_CAP`] (all devices).
    exited: VecDeque<ExitedRecord<K>>,
    /// The probe [`Ledger::observe`] uses. `None` = never ask the OS (tests, mock and
    /// replay sessions).
    probe: Option<LivenessProbe>,
    /// Keep per-process sparkline series (the TUI's popup draws them; the GUI's views
    /// read the recording instead, so it turns them off).
    series: bool,
}

impl<K> Default for Ledger<K> {
    fn default() -> Self {
        Self {
            devs: HashMap::new(),
            exited: VecDeque::new(),
            probe: None,
            series: true,
        }
    }
}

impl<K: DevKey> Ledger<K> {
    /// Ask `probe` (in [`Ledger::observe`]) whether a process that left the GPU is still
    /// running.
    pub fn with_liveness_probe(mut self, probe: LivenessProbe) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Keep no per-process series (a frontend that never draws them).
    pub fn without_series(mut self) -> Self {
        self.series = false;
        self
    }

    /// Fold one device's frame with the ledger's own probe.
    pub fn observe(&mut self, dev: &K, sample: &DynamicSample, procs: &[ProcessSample]) {
        let probe = self.probe;
        self.observe_probed(dev, sample, procs, probe);
    }

    /// Fold one device's frame: its sample and the process list collected with it. Call
    /// only with a SUCCESSFUL probe's list. `probe` asks whether a process that left the
    /// GPU is still running (`None` for a simulated device: its pids are made up).
    pub fn observe_probed(
        &mut self,
        dev: &K,
        sample: &DynamicSample,
        procs: &[ProcessSample],
        probe: Option<LivenessProbe>,
    ) {
        let ts = sample.ts_ms;
        let point = PowerPoint::of(sample);
        let st = self.devs.entry(dev.clone()).or_default();
        // Energy for the interval since this device's previous frame; credited only to
        // processes present at BOTH ends of it.
        let interval = st
            .prev
            .filter(|p| p.ts_ms < ts)
            .map(|p| (interval_energy(&p, &point), ts - p.ts_ms));
        let first_obs = !st.seen_first;
        let pids: BTreeSet<u32> = procs.iter().map(|p| p.pid).collect();
        // Series stride: every frame up to SERIES_FULL_PROCS processes, then coarser.
        let frame_no = st.frames;
        st.frames += 1;
        let stride = pids.len().div_ceil(SERIES_FULL_PROCS).max(1) as u64;
        let series_on = self.series;
        // The first OTHERS_CAP (+1) pids of this frame, for the co-resident fast path.
        let big_frame = pids.len() > OTHERS_CAP;
        let (head, head_plus): (BTreeSet<u32>, BTreeSet<u32>) = if big_frame {
            let plus: BTreeSet<u32> = pids.iter().take(OTHERS_CAP + 1).copied().collect();
            (plus.iter().take(OTHERS_CAP).copied().collect(), plus)
        } else {
            Default::default()
        };

        // Exits of OTHER devices pushed past the cap by this one's departures: still
        // theirs to count (applied once this device's borrow ends).
        let mut dropped_elsewhere: Vec<K> = Vec::new();
        let gone: Vec<u32> = st
            .live
            .keys()
            .filter(|pid| !pids.contains(pid))
            .copied()
            .collect();
        for pid in gone {
            if let Some(rec) = st.live.remove(&pid) {
                let still_running = probe.and_then(|f| f(pid, rec.sample.start_ms));
                self.exited.push_front(ExitedRecord {
                    rec,
                    gone_ms: ts,
                    still_running,
                });
                if self.exited.len() > EXITED_CAP {
                    if let Some(old) = self.exited.pop_back() {
                        if old.rec.dev == *dev {
                            st.exited_dropped += 1;
                        } else {
                            dropped_elsewhere.push(old.rec.dev);
                        }
                    }
                }
            }
        }

        for p in procs {
            // The same process re-attaching after it left the GPU (a context released
            // and re-created) is ONE process: its record moves back to the live list,
            // so it is never listed as gone while it is on the GPU again.
            if let std::collections::btree_map::Entry::Vacant(slot) = st.live.entry(p.pid) {
                if let Some(i) = self
                    .exited
                    .iter()
                    .position(|e| e.rec.dev == *dev && same_identity(&e.rec.sample, p))
                {
                    if let Some(e) = self.exited.remove(i) {
                        slot.insert(e.rec);
                    }
                }
            }
            // A fresh record already holds this frame's sample; cloning it a second time
            // doubled the first tick's cost (80,000 processes × five strings at scale).
            let mut fresh = false;
            let rec = st.live.entry(p.pid).or_insert_with(|| {
                fresh = true;
                ProcRecord {
                    dev: dev.clone(),
                    sample: p.clone(),
                    first_seen_ms: ts,
                    last_seen_ms: ts,
                    before_session: first_obs,
                    peak_mem: None,
                    peak_mem_ms: None,
                    series: VecDeque::new(),
                    energy: EnergyTally::default(),
                    signals: Vec::new(),
                }
            });
            if rec.last_seen_ms < ts {
                // Present at the previous frame too: the interval was spent attached.
                if let Some((e, dt)) = interval {
                    rec.energy.add(e, dt);
                }
            }
            if !fresh {
                rec.sample = p.clone();
            }
            rec.last_seen_ms = ts;
            if let Some(m) = p.mem_bytes {
                if rec.peak_mem.is_none_or(|pk| m > pk) {
                    rec.peak_mem = Some(m);
                    rec.peak_mem_ms = Some(ts);
                }
            }
            // One point per frame even if a backend lists a pid twice in one frame; one
            // per `stride` frames on a crowded device (its first sighting always).
            if series_on
                && rec.series.back().is_none_or(|b| b.ts_ms != ts)
                && (rec.series.is_empty() || frame_no.is_multiple_of(stride))
            {
                rec.series.push_back(ProcPoint::of(ts, p));
            }
            // Older than the window — or AHEAD of this frame: after the wall clock steps
            // back, `ts - front` saturated to 0 and the pre-step points were never aged
            // out, so a clock that jumped forward (then got corrected) pinned the series
            // and it grew by a point a frame for as long as the jump was wide.
            while rec
                .series
                .front()
                .is_some_and(|f| f.ts_ms > ts || ts - f.ts_ms > SERIES_WINDOW_MS)
            {
                rec.series.pop_front();
            }
            // Co-residents. Once saturated there is nothing left to learn, and the scan
            // stops at the first unseen pid past the cap: the unbounded `for other in
            // pids` (every pid × every pid, every frame) was O(N²) per device — at 5,000
            // processes, 25M set probes per GPU per tick, far past the interval.
            if !rec.energy.others_saturated && rec.energy.others.is_empty() && big_frame {
                // Fast path for a record with no co-residents yet in a frame past the cap
                // — every process on a session's first tick at scale. The loop below
                // would insert exactly the first OTHERS_CAP other pids (ascending) and
                // then saturate; cloning a prebuilt set is the same result without
                // OTHERS_CAP inserts per process (20M on the first 16 × 5,000 tick).
                rec.energy.others = if head_plus.contains(&p.pid) {
                    let mut s = head_plus.clone();
                    s.remove(&p.pid);
                    s
                } else {
                    head.clone()
                };
                rec.energy.others_saturated = pids.len() - 1 > OTHERS_CAP;
            } else if !rec.energy.others_saturated {
                for &other in pids.iter().filter(|&&o| o != p.pid) {
                    if rec.energy.others.len() < OTHERS_CAP {
                        rec.energy.others.insert(other);
                    } else if !rec.energy.others.contains(&other) {
                        rec.energy.others_saturated = true;
                        break;
                    }
                }
            }
        }

        for e in self.exited.iter_mut() {
            if ts.saturating_sub(e.gone_ms) > EXITED_DETAIL_KEEP_MS && !e.rec.series.is_empty() {
                e.rec.series = VecDeque::new();
            }
            // A detached process may exit later: re-ask while it was still running.
            if e.rec.dev == *dev && e.still_running == Some(true) {
                e.still_running = probe.and_then(|f| f(e.rec.sample.pid, e.rec.sample.start_ms));
            }
        }
        st.seen_first = true;
        st.prev = Some(point);
        for other in dropped_elsewhere {
            if let Some(d) = self.devs.get_mut(&other) {
                d.exited_dropped += 1;
            }
        }
    }

    /// The process currently attached to `dev` under `pid`.
    pub fn live(&self, dev: &K, pid: u32) -> Option<&ProcRecord<K>> {
        self.devs.get(dev)?.live.get(&pid)
    }

    /// Processes currently attached to `dev`, by pid.
    pub fn running(&self, dev: &K) -> impl Iterator<Item = &ProcRecord<K>> {
        self.devs.get(dev).into_iter().flat_map(|d| d.live.values())
    }

    /// Note a signal this session delivered to the live process `pid` on `dev` (the
    /// detail views list them — SIGSTOP/SIGCONT included, which never end a process and
    /// so never reach the recording's exit narration). `false` when the ledger does not
    /// hold that process (it left before the signal was noted).
    pub fn note_signal(&mut self, dev: &K, pid: u32, ts_ms: u64, name: &'static str) -> bool {
        let Some(rec) = self.devs.get_mut(dev).and_then(|d| d.live.get_mut(&pid)) else {
            return false;
        };
        rec.signals.push(SentSignal { ts_ms, name });
        if rec.signals.len() > SIGNALS_KEPT {
            rec.signals.remove(0);
        }
        true
    }

    /// Exited processes, newest first (all devices).
    pub fn exited(&self) -> impl Iterator<Item = &ExitedRecord<K>> {
        self.exited.iter()
    }

    /// The exit of `pid` on `dev` at `gone_ms` — or, with `gone_ms` `None`, its most
    /// recent exit (a selected live process that just left is followed here).
    pub fn exited_one(&self, dev: &K, pid: u32, gone_ms: Option<u64>) -> Option<&ExitedRecord<K>> {
        self.exited.iter().find(|e| {
            e.rec.dev == *dev && e.rec.sample.pid == pid && gone_ms.is_none_or(|g| g == e.gone_ms)
        })
    }

    /// Exits pushed past [`EXITED_CAP`] — for one device, or all with `None`.
    pub fn exited_dropped(&self, dev: Option<&K>) -> usize {
        match dev {
            Some(d) => self.devs.get(d).map_or(0, |s| s.exited_dropped),
            None => self.devs.values().map(|s| s.exited_dropped).sum(),
        }
    }

    /// Find a run by key, live or exited (with its gone time when exited).
    pub fn find(&self, key: &ProcKey<K>) -> Option<(&ProcRecord<K>, Option<u64>)> {
        if let Some(r) = self
            .live(&key.dev, key.pid)
            .filter(|r| r.first_seen_ms == key.first_seen_ms)
        {
            return Some((r, None));
        }
        self.exited
            .iter()
            .find(|e| e.rec.key() == *key)
            .map(|e| (&e.rec, Some(e.gone_ms)))
    }
}

#[cfg(test)]
mod tests;
