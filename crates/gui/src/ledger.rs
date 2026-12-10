//! The GUI session's process ledger — every process seen on a GPU since the window
//! opened, including the ones that already left the GPU ("Left the GPU").
//!
//! The same rules as the TUI's `proc_ledger.rs` (the GUI talks to the collector over
//! NDJSON, so it keeps its own copy of the session memory rather than linking the TUI):
//! - a process is remembered by (device, pid); its observed span is first→last frame it
//!   was listed in, and a process already attached at the device's FIRST observed list is
//!   flagged `before_session` — its first sighting is not its start;
//! - "device energy while it ran" integrates DEVICE power over the intervals the process
//!   was attached (power first, the cumulative counter only where power is unread,
//!   labeled), with the co-resident processes counted — per-process energy is not
//!   measurable and is never claimed;
//! - only a frame with a successful process probe is folded (`processes: null` is an
//!   unknown list: no exit is derived from it);
//! - leaving the GPU is not exiting: each departure records what the OS says about the
//!   process (still running / exited / unknown — never asked for a simulated device),
//!   and the same identity re-attaching moves its record back to the running list.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use gpuviewer_core::{DeviceId, DynamicSample, ProcessSample};

pub use gpuviewer_core::session::{
    interval_energy, EnergyTally, PowerPoint, ProcPoint, EXITED_CAP, OTHERS_CAP, SERIES_WINDOW_MS,
};

/// Identity of one process run on one device: a recycled pid is a different run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcKey {
    pub dev: DeviceId,
    pub pid: u32,
    pub first_seen_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcRecord {
    pub dev: DeviceId,
    pub sample: ProcessSample,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
    pub before_session: bool,
    pub peak_mem: Option<u64>,
    pub peak_mem_ms: Option<u64>,
    pub series: VecDeque<ProcPoint>,
    pub energy: EnergyTally,
}

impl ProcRecord {
    pub fn key(&self) -> ProcKey {
        ProcKey {
            dev: self.dev.clone(),
            pid: self.sample.pid,
            first_seen_ms: self.first_seen_ms,
        }
    }

    /// First to last observation — what was SEEN, not the process's lifetime.
    pub fn seen_for_ms(&self) -> u64 {
        self.last_seen_ms.saturating_sub(self.first_seen_ms)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExitedRecord {
    pub rec: ProcRecord,
    /// First frame it was observed GONE: it left between `rec.last_seen_ms` and this.
    pub gone_ms: u64,
    /// The PROCESS's state per the OS: `Some(true)` still running (it only released
    /// the GPU), `Some(false)` exited, `None` cannot tell. Re-asked while `Some(true)`.
    pub still_running: Option<bool>,
}

/// Asks the OS whether `(pid, start_ms)` is still the same running process
/// ([`gpuviewer_core::proc_signal::still_running`] for a real device).
pub type LivenessProbe = fn(u32, Option<u64>) -> Option<bool>;

/// The same process: pid plus the OS start time when both know it, else the name.
fn same_identity(a: &ProcessSample, b: &ProcessSample) -> bool {
    a.pid == b.pid
        && match (a.start_ms, b.start_ms) {
            (Some(x), Some(y)) => x == y,
            (None, None) => a.name == b.name,
            _ => false,
        }
}

/// "running" / "exited" / "" — what became of a process that left the GPU.
pub fn fate_label(still_running: Option<bool>) -> &'static str {
    match still_running {
        Some(true) => " · still running",
        Some(false) => " · exited",
        None => "",
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ledger {
    live: HashMap<DeviceId, BTreeMap<u32, ProcRecord>>,
    exited: VecDeque<ExitedRecord>,
    exited_dropped: usize,
    seen_first: HashSet<DeviceId>,
    prev: HashMap<DeviceId, PowerPoint>,
}

impl Ledger {
    /// Fold one device's frame, asking the OS nothing (tests: simulated pids).
    #[cfg(test)]
    pub fn observe(&mut self, dev: &DeviceId, sample: &DynamicSample, procs: &[ProcessSample]) {
        self.observe_probed(dev, sample, procs, None);
    }

    /// Fold one device's frame. Call only with a SUCCESSFUL probe's list; `probe` asks
    /// whether a process that left the GPU is still
    /// running (`None` for a simulated device: its pids are made up).
    pub fn observe_probed(
        &mut self,
        dev: &DeviceId,
        sample: &DynamicSample,
        procs: &[ProcessSample],
        probe: Option<LivenessProbe>,
    ) {
        let ts = sample.ts_ms;
        let point = PowerPoint::of(sample);
        let interval = self
            .prev
            .get(dev)
            .filter(|p| p.ts_ms < ts)
            .map(|p| (interval_energy(p, &point), ts - p.ts_ms));
        let first_obs = !self.seen_first.contains(dev);
        let pids: BTreeSet<u32> = procs.iter().map(|p| p.pid).collect();
        let live = self.live.entry(dev.clone()).or_default();

        let gone: Vec<u32> = live
            .keys()
            .filter(|pid| !pids.contains(pid))
            .copied()
            .collect();
        for pid in gone {
            if let Some(rec) = live.remove(&pid) {
                let still_running = probe.and_then(|f| f(pid, rec.sample.start_ms));
                self.exited.push_front(ExitedRecord {
                    rec,
                    gone_ms: ts,
                    still_running,
                });
                if self.exited.len() > EXITED_CAP {
                    self.exited.pop_back();
                    self.exited_dropped += 1;
                }
            }
        }

        for p in procs {
            // The same process re-attaching is ONE run: back to the running list, never
            // listed as gone while it is on the GPU again.
            if let std::collections::btree_map::Entry::Vacant(slot) = live.entry(p.pid) {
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
            let rec = live.entry(p.pid).or_insert_with(|| ProcRecord {
                dev: dev.clone(),
                sample: p.clone(),
                first_seen_ms: ts,
                last_seen_ms: ts,
                before_session: first_obs,
                peak_mem: None,
                peak_mem_ms: None,
                series: VecDeque::new(),
                energy: EnergyTally::default(),
            });
            if rec.last_seen_ms < ts {
                if let Some((e, dt)) = interval {
                    rec.energy.add(e, dt);
                }
            }
            rec.sample = p.clone();
            rec.last_seen_ms = ts;
            if let Some(m) = p.mem_bytes {
                if rec.peak_mem.is_none_or(|pk| m > pk) {
                    rec.peak_mem = Some(m);
                    rec.peak_mem_ms = Some(ts);
                }
            }
            if rec.series.back().is_none_or(|b| b.ts_ms != ts) {
                rec.series.push_back(ProcPoint {
                    ts_ms: ts,
                    mem: p.mem_bytes,
                    util: p.util_pct,
                });
            }
            // Older than the window — or AHEAD of this frame (a wall clock stepped back):
            // `saturating_sub` read a future point as 0 ms old, so one frame from a
            // corrected forward jump pinned the series and it grew without bound.
            while rec
                .series
                .front()
                .is_some_and(|f| f.ts_ms > ts || ts - f.ts_ms > SERIES_WINDOW_MS)
            {
                rec.series.pop_front();
            }
            // Co-residents: nothing more to learn once saturated, and stop at the first
            // unseen pid past the cap — the full pid × pid scan was O(N²) per frame.
            if !rec.energy.others_saturated {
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
            if e.rec.dev == *dev && e.still_running == Some(true) {
                e.still_running = probe.and_then(|f| f(e.rec.sample.pid, e.rec.sample.start_ms));
            }
        }
        self.seen_first.insert(dev.clone());
        self.prev.insert(dev.clone(), point);
    }

    /// Processes currently attached to `dev`, by pid.
    pub fn running(&self, dev: &DeviceId) -> impl Iterator<Item = &ProcRecord> {
        self.live.get(dev).into_iter().flat_map(|m| m.values())
    }

    /// Exited processes, newest first (all devices).
    pub fn exited(&self) -> impl Iterator<Item = &ExitedRecord> {
        self.exited.iter()
    }

    pub fn exited_dropped(&self) -> usize {
        self.exited_dropped
    }

    /// Find a run by key, live or exited (with its gone time when exited).
    pub fn find(&self, key: &ProcKey) -> Option<(&ProcRecord, Option<u64>)> {
        if let Some(r) = self
            .live
            .get(&key.dev)
            .and_then(|m| m.get(&key.pid))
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
mod tests {
    use super::*;

    fn s(ts: u64, mw: Option<u32>) -> DynamicSample {
        DynamicSample {
            ts_ms: ts,
            power_mw: mw,
            ..Default::default()
        }
    }

    fn p(pid: u32, mem: Option<u64>) -> ProcessSample {
        ProcessSample {
            pid,
            name: format!("p{pid}"),
            mem_bytes: mem,
            ..Default::default()
        }
    }

    #[test]
    fn exits_lifetimes_and_before_session() {
        let d = DeviceId("gpu0".into());
        let mut l = Ledger::default();
        l.observe(
            &d,
            &s(1000, Some(100_000)),
            &[p(1, Some(10)), p(2, Some(5))],
        );
        l.observe(&d, &s(2000, Some(100_000)), &[p(1, Some(30)), p(2, None)]);
        l.observe(&d, &s(3000, Some(100_000)), &[p(1, Some(20)), p(3, None)]);
        // pid 2 left between 2000 and 3000; pid 3 is new this session.
        let ex: Vec<_> = l.exited().collect();
        assert_eq!(ex.len(), 1);
        assert_eq!((ex[0].rec.sample.pid, ex[0].gone_ms), (2, 3000));
        assert!(
            ex[0].rec.before_session,
            "attached at the first observation"
        );
        let one = l.running(&d).find(|r| r.sample.pid == 1).unwrap();
        assert_eq!(one.peak_mem, Some(30));
        assert_eq!(one.peak_mem_ms, Some(2000));
        assert_eq!(one.seen_for_ms(), 2000);
        let three = l.running(&d).find(|r| r.sample.pid == 3).unwrap();
        assert!(!three.before_session);
        assert_eq!(three.peak_mem, None, "never-read memory stays unknown");
        assert!(l.find(&one.key()).is_some_and(|(_, gone)| gone.is_none()));
        assert!(l
            .find(&ex[0].rec.key())
            .is_some_and(|(_, g)| g == Some(3000)));
    }

    #[test]
    fn device_energy_is_shared_and_unobserved_time_counted() {
        let d = DeviceId("gpu0".into());
        let mut l = Ledger::default();
        l.observe(&d, &s(0, Some(100_000)), &[p(1, None), p(2, None)]);
        // 1 s at 100 W = 100 J = 100_000 mJ.
        l.observe(&d, &s(1000, Some(100_000)), &[p(1, None), p(2, None)]);
        // Power unread → that second is unobserved, never zero.
        l.observe(&d, &s(2000, None), &[p(1, None)]);
        // A 60 s gap (suspend) is never bridged.
        l.observe(&d, &s(62_000, Some(100_000)), &[p(1, None)]);
        let one = l.running(&d).next().unwrap();
        assert_eq!(one.energy.mj, Some(100_000.0));
        assert_eq!(one.energy.unobserved_ms, 61_000);
        assert_eq!(one.energy.others.len(), 1, "shared with pid 2");
    }

    /// Break-it (time): one frame a year ahead, then the corrected clock — the series must
    /// stay bounded by its window, not pinned behind the future point.
    #[test]
    fn a_corrected_forward_clock_jump_never_pins_the_series() {
        let d = DeviceId("gpu0".into());
        let mut l = Ledger::default();
        let t0 = 1_780_000_000_000;
        l.observe(&d, &s(t0, None), &[p(1, Some(1))]);
        l.observe(&d, &s(t0 + 365 * 86_400_000, None), &[p(1, Some(1))]);
        let frames = 3 * SERIES_WINDOW_MS / 1000;
        for i in 0..frames {
            l.observe(&d, &s(t0 + 1000 + i * 1000, None), &[p(1, Some(1))]);
        }
        let n = l.running(&d).next().unwrap().series.len() as u64;
        assert!(n <= SERIES_WINDOW_MS / 1000 + 1, "pinned: {n} points");
    }

    /// Break-it (scale): the co-resident scan must not be every pid × every pid.
    #[test]
    fn co_resident_tracking_is_not_quadratic() {
        let d = DeviceId("gpu0".into());
        let mut l = Ledger::default();
        let procs: Vec<ProcessSample> = (0..5_000).map(|pid| p(pid, Some(1))).collect();
        let started = std::time::Instant::now();
        for i in 0..5 {
            l.observe(&d, &s(1_000 + i * 1000, Some(100_000)), &procs);
        }
        let took = started.elapsed();
        let r = l.running(&d).find(|r| r.sample.pid == 4_999).unwrap();
        assert_eq!(r.energy.others.len(), OTHERS_CAP);
        assert!(r.energy.others_saturated);
        assert!(
            took < std::time::Duration::from_secs(5),
            "5 frames × 5,000 processes took {took:?}"
        );
    }

    /// Cycle-2 grading: a process that only released its GPU context was listed as
    /// exited ("gone by") while the same pid was running on the GPU again.
    #[test]
    fn left_the_gpu_is_not_exited_and_reattach_returns_to_running() {
        fn probe(pid: u32, start: Option<u64>) -> Option<bool> {
            start.map(|_| pid == 1)
        }
        let d = DeviceId("gpu0".into());
        let started = |pid| ProcessSample {
            start_ms: Some(5),
            ..p(pid, None)
        };
        let mut l = Ledger::default();
        l.observe_probed(&d, &s(1_000, None), &[started(1), started(2)], Some(probe));
        l.observe_probed(&d, &s(2_000, None), &[], Some(probe));
        let fates: Vec<_> = l
            .exited()
            .map(|e| (e.rec.sample.pid, e.still_running))
            .collect();
        assert!(fates.contains(&(1, Some(true))) && fates.contains(&(2, Some(false))));
        assert_eq!(fate_label(Some(true)), " · still running");
        l.observe_probed(&d, &s(3_000, None), &[started(1)], Some(probe));
        assert!(l.exited().all(|e| e.rec.sample.pid != 1), "back on the GPU");
        assert_eq!(l.running(&d).next().unwrap().first_seen_ms, 1_000);
        // A simulated device is never probed.
        let mut m = Ledger::default();
        m.observe(&d, &s(1_000, None), &[started(1)]);
        m.observe(&d, &s(2_000, None), &[]);
        assert_eq!(m.exited().next().unwrap().still_running, None);
    }

    #[test]
    fn exited_list_is_capped_and_counted() {
        let d = DeviceId("gpu0".into());
        let mut l = Ledger::default();
        for i in 0..(EXITED_CAP as u64 + 5) {
            l.observe(&d, &s(i * 2000, None), &[p(1000 + i as u32, None)]);
        }
        l.observe(&d, &s(10_000_000, None), &[]);
        assert_eq!(l.exited().count(), EXITED_CAP);
        assert_eq!(l.exited_dropped(), 5);
    }
}
