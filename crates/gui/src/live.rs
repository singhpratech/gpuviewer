//! Folding the NDJSON stream into the live model the dashboard renders.
//!
//! Pure state: frames and events go in, per-device ring buffers, the process ledger, the
//! event feed and the staleness/loss/cadence facts come out. No clock reads — "now" is
//! passed in — so every rule here is unit-tested.

use std::collections::VecDeque;

use gpuviewer_core::{DeviceId, DynamicSample, Event, EventKind, HostSample, ProcessSample};

use crate::ledger::Ledger;
use crate::wire::{DeviceInfo, Frame};

/// How much raw (per-tick) history each device keeps in memory: the 1m/5m/15m chart
/// ranges read it; 1h/24h read the recorded rollups instead.
pub const LIVE_WINDOW_MS: u64 = 60 * 60_000;
/// Event feed memory (newest kept).
pub const EVENTS_CAP: usize = 2000;
/// A device that missed this many consecutive frames reads LOST even before the
/// collector's own `device_lost` event (which fires at the same count).
pub const LOST_AFTER_MISSES: u32 = 5;

/// One device as the dashboard sees it.
#[derive(Clone, Debug)]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub mem_total: Option<u64>,
    pub info: DeviceInfo,
    /// Successful samples, oldest first, at most [`LIVE_WINDOW_MS`] old.
    pub series: VecDeque<DynamicSample>,
    /// The latest probe's process list: `None` = that probe failed (unknown list).
    pub processes: Option<Vec<ProcessSample>>,
    /// Consecutive frames in which the device did not answer.
    pub missed: u32,
    /// Set by `device_lost` (or [`LOST_AFTER_MISSES`] silent frames); cleared on return.
    pub lost_since: Option<u64>,
    /// Onset of the current OBSERVED throttle episode (`None` when not throttling or
    /// when throttling is unobservable — a blind spot is never an episode).
    pub throttle_since: Option<u64>,
    /// Mean SM clock over the minute before the current episode's onset: the "was" in
    /// "SM clock 2520 → 1815 MHz".
    pub clock_before_throttle: Option<u32>,
}

impl Device {
    /// A mock device: its pids are made up and must never be signalled.
    pub fn is_simulated(&self) -> bool {
        self.id.0.starts_with("mock:") || self.info.backend.as_deref() == Some("mock")
    }

    fn new(id: DeviceId, name: String) -> Self {
        Self {
            id,
            name,
            mem_total: None,
            info: DeviceInfo::default(),
            series: VecDeque::new(),
            processes: None,
            missed: 0,
            lost_since: None,
            throttle_since: None,
            clock_before_throttle: None,
        }
    }

    /// The newest successful sample (may be old if the device stopped answering).
    pub fn latest(&self) -> Option<&DynamicSample> {
        self.series.back()
    }

    pub fn is_lost(&self) -> bool {
        self.lost_since.is_some() || self.missed >= LOST_AFTER_MISSES
    }

    /// Samples within `[from_ms, ∞)`.
    pub fn since(&self, from_ms: u64) -> impl Iterator<Item = &DynamicSample> {
        self.series.iter().filter(move |s| s.ts_ms >= from_ms)
    }

    /// VRAM growth over the last `window_ms`, bytes per minute (`None` without two
    /// readings far enough apart).
    pub fn vram_slope_per_min(&self, window_ms: u64) -> Option<f64> {
        let last = self.series.back()?;
        let (t1, m1) = (last.ts_ms, last.mem_used_bytes?);
        let first = self
            .series
            .iter()
            .find(|s| s.ts_ms.saturating_add(window_ms) >= t1 && s.mem_used_bytes.is_some())?;
        let (t0, m0) = (first.ts_ms, first.mem_used_bytes?);
        if t1.saturating_sub(t0) < 20_000 {
            return None;
        }
        Some((m1 as f64 - m0 as f64) / ((t1 - t0) as f64 / 60_000.0))
    }

    fn fold_sample(&mut self, s: DynamicSample) {
        let throttling = s.throttle.map(|t| t.any());
        match throttling {
            Some(true) if self.throttle_since.is_none() => {
                self.throttle_since = Some(s.ts_ms);
                let from = s.ts_ms.saturating_sub(60_000);
                let clocks: Vec<u32> = self
                    .series
                    .iter()
                    .filter(|p| p.ts_ms >= from && p.throttle.is_some_and(|t| !t.any()))
                    .filter_map(|p| p.sm_clock_mhz)
                    .collect();
                self.clock_before_throttle = (!clocks.is_empty()).then(|| {
                    (clocks.iter().map(|&c| c as u64).sum::<u64>() / clocks.len() as u64) as u32
                });
            }
            Some(true) => {}
            // Observed quiet ends the episode; unobservable drops it silently (no
            // fabricated end, no fabricated continuation).
            Some(false) | None => {
                self.throttle_since = None;
            }
        }
        let (now, cutoff) = (s.ts_ms, s.ts_ms.saturating_sub(LIVE_WINDOW_MS));
        self.series.push_back(s);
        // Older than the window — or AHEAD of the newest sample (the wall clock stepped
        // back): a frame from a corrected forward jump otherwise sat at the front, never
        // older than the cutoff, and nothing behind it was ever evicted again.
        while self
            .series
            .front()
            .is_some_and(|f| f.ts_ms < cutoff || f.ts_ms > now)
        {
            self.series.pop_front();
        }
    }
}

/// Where recording stands, as far as the stream says (when the GUI's own child records).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChildRecording {
    /// The child runs `--no-persist` (the tray records) or has said nothing yet.
    #[default]
    Unknown,
    Recording,
    Degraded,
    Stopped,
}

#[derive(Clone, Debug)]
pub struct LiveModel {
    pub devices: Vec<Device>,
    /// Newest last.
    pub events: VecDeque<Event>,
    pub events_dropped: usize,
    pub host: Option<HostSample>,
    /// Timestamp of the newest frame.
    pub last_frame_ms: Option<u64>,
    /// Recent frame-to-frame deltas (ms), newest last — the observed cadence.
    pub deltas: VecDeque<u64>,
    /// The newest frame's announced `cadence_ms` — the sleep the collector said it would
    /// take. Under adaptive backoff the next gap is this wide BY DESIGN, so staleness must
    /// be judged against it, not only against the median of past gaps (which lags the
    /// moment backoff engages and flashed a false STALE).
    pub announced_cadence_ms: Option<u64>,
    pub frames: u64,
    pub ledger: Ledger,
    pub child_recording: ChildRecording,
}

impl Default for LiveModel {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            events: VecDeque::new(),
            events_dropped: 0,
            host: None,
            last_frame_ms: None,
            deltas: VecDeque::new(),
            announced_cadence_ms: None,
            frames: 0,
            // No per-process sparkline series: no GUI view draws them (the process record
            // reads the recording), and at the documented scale they were the GUI's
            // largest allocation.
            ledger: Ledger::default().without_series(),
            child_recording: ChildRecording::default(),
        }
    }
}

impl LiveModel {
    pub fn device_index(&self, id: &DeviceId) -> Option<usize> {
        self.devices.iter().position(|d| d.id == *id)
    }

    pub fn device(&self, id: &DeviceId) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == *id)
    }

    /// Any mock device in the stream: the "Simulated data" pill must show.
    pub fn is_simulated(&self) -> bool {
        self.devices.iter().any(Device::is_simulated)
    }

    /// Median of recent frame deltas — what the collector is actually doing (it stretches
    /// to 5× interval, at most 10s, when everything is idle).
    pub fn cadence_ms(&self) -> Option<u64> {
        if self.deltas.is_empty() {
            return None;
        }
        let mut v: Vec<u64> = self.deltas.iter().rev().take(5).copied().collect();
        v.sort_unstable();
        Some(v[v.len() / 2])
    }

    /// The stream is STALE when no frame arrived within `max(3×cadence, 5s)` — the
    /// collector's own stall threshold, applied to the GUI's view of it.
    pub fn stale_for(&self, now_ms: u64, interval_ms: u64) -> Option<u64> {
        let last = self.last_frame_ms?;
        let cadence = self
            .cadence_ms()
            .unwrap_or(interval_ms)
            .max(interval_ms)
            .max(self.announced_cadence_ms.unwrap_or(0));
        let threshold = cadence.saturating_mul(3).max(5_000);
        let age = now_ms.saturating_sub(last);
        (age > threshold).then_some(age)
    }

    pub fn fold_frame(&mut self, f: Frame) {
        if let Some(prev) = self.last_frame_ms {
            if f.ts_ms > prev {
                self.deltas.push_back(f.ts_ms - prev);
                if self.deltas.len() > 20 {
                    self.deltas.pop_front();
                }
            }
        }
        self.last_frame_ms = Some(f.ts_ms);
        self.announced_cadence_ms = f.cadence_ms;
        self.frames += 1;
        if f.host.is_some() {
            self.host = f.host;
        }
        for w in f.devices {
            let idx = match self.device_index(&w.id) {
                Some(i) => i,
                None => {
                    self.devices.push(Device::new(w.id.clone(), w.name.clone()));
                    self.devices.len() - 1
                }
            };
            let d = &mut self.devices[idx];
            d.name = w.name;
            if w.mem_total_bytes.is_some() {
                d.mem_total = w.mem_total_bytes;
            }
            if let Some(info) = w.info {
                d.info = info;
            }
            match w.sample {
                Some(s) => {
                    d.missed = 0;
                    if let Some(procs) = &w.processes {
                        // A simulated device's pids are made up: never asked about.
                        let probe = (!d.is_simulated()).then_some(
                            gpuviewer_core::proc_signal::still_running
                                as crate::ledger::LivenessProbe,
                        );
                        self.ledger.observe_probed(&d.id, &s, procs, probe);
                    }
                    d.processes = w.processes;
                    d.fold_sample(s);
                }
                None => {
                    // No answer: a gap, never a zero. Keep the last list but mark it
                    // unknown for this tick.
                    d.missed += 1;
                    d.processes = None;
                }
            }
        }
    }

    pub fn fold_event(&mut self, e: Event) {
        match e.kind {
            EventKind::DeviceLost => {
                if let Some(i) = self.device_index(&e.device) {
                    self.devices[i].lost_since = Some(e.ts_ms);
                }
            }
            EventKind::DeviceReturned => {
                if let Some(i) = self.device_index(&e.device) {
                    self.devices[i].lost_since = None;
                    self.devices[i].missed = 0;
                }
            }
            EventKind::ThrottleStart => {
                // The engine's onset (it may predate our first frame of the episode).
                if let Some(i) = self.device_index(&e.device) {
                    let d = &mut self.devices[i];
                    if d.throttle_since.is_some_and(|t| t > e.ts_ms) || d.throttle_since.is_none() {
                        d.throttle_since = Some(e.ts_ms);
                    }
                }
            }
            EventKind::RecordingStarted => self.child_recording = ChildRecording::Recording,
            EventKind::RecordingStopped => self.child_recording = ChildRecording::Stopped,
            EventKind::RecordingDegraded => {
                // The same kind narrates both directions: failing writes are Critical,
                // "recording resumed" is a Warning.
                self.child_recording = if e.severity == gpuviewer_core::Severity::Critical {
                    ChildRecording::Degraded
                } else {
                    ChildRecording::Recording
                };
            }
            _ => {}
        }
        self.events.push_back(e);
        if self.events.len() > EVENTS_CAP {
            self.events.pop_front();
            self.events_dropped += 1;
        }
    }

    /// Events for one device (or all), newest first.
    pub fn events_for<'a>(
        &'a self,
        dev: Option<&'a DeviceId>,
    ) -> impl Iterator<Item = &'a Event> + 'a {
        self.events
            .iter()
            .rev()
            .filter(move |e| dev.is_none_or(|d| e.device == *d))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::WireDevice;
    use gpuviewer_core::{Confidence, Severity, ThrottleReasons};

    pub fn sample(ts: u64, util: f32, throttle: Option<bool>, clock: u32) -> DynamicSample {
        DynamicSample {
            ts_ms: ts,
            util_pct: Some(util),
            sm_clock_mhz: Some(clock),
            throttle: throttle.map(|t| ThrottleReasons {
                thermal: t,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub fn frame(ts: u64, s: Option<DynamicSample>, procs: Option<Vec<ProcessSample>>) -> Frame {
        Frame {
            ts_ms: ts,
            devices: vec![WireDevice {
                id: DeviceId("gpu0".into()),
                name: "GPU".into(),
                mem_total_bytes: Some(16 << 30),
                sample: s,
                processes: procs,
                info: None,
            }],
            host: None,
            cadence_ms: None,
        }
    }

    pub fn event(ts: u64, kind: EventKind) -> Event {
        Event {
            ts_ms: ts,
            device: DeviceId("gpu0".into()),
            kind,
            severity: Severity::Warning,
            confidence: Confidence::Fact,
            title: format!("{kind:?}"),
            evidence: String::new(),
        }
    }

    #[test]
    fn throttle_onset_and_pre_throttle_clock() {
        let mut m = LiveModel::default();
        for i in 0..30 {
            let ts = i * 1000;
            m.fold_frame(frame(
                ts,
                Some(sample(ts, 95.0, Some(false), 2520)),
                Some(vec![]),
            ));
        }
        m.fold_frame(frame(
            30_000,
            Some(sample(30_000, 95.0, Some(true), 1815)),
            Some(vec![]),
        ));
        let d = &m.devices[0];
        assert_eq!(d.throttle_since, Some(30_000));
        assert_eq!(d.clock_before_throttle, Some(2520));
        // Unobservable throttle drops the episode — never continues it.
        m.fold_frame(frame(
            31_000,
            Some(sample(31_000, 95.0, None, 1815)),
            Some(vec![]),
        ));
        assert_eq!(m.devices[0].throttle_since, None);
    }

    #[test]
    fn missing_samples_mark_lost_and_return_clears() {
        let mut m = LiveModel::default();
        m.fold_frame(frame(0, Some(sample(0, 1.0, None, 1)), Some(vec![])));
        for i in 1..=LOST_AFTER_MISSES as u64 {
            m.fold_frame(frame(i * 1000, None, None));
        }
        assert!(m.devices[0].is_lost());
        assert!(m.devices[0].processes.is_none(), "unknown, not empty");
        assert_eq!(m.devices[0].series.len(), 1, "a silent tick adds no sample");
        m.fold_event(event(6000, EventKind::DeviceReturned));
        assert!(!m.devices[0].is_lost());
        m.fold_event(event(7000, EventKind::DeviceLost));
        assert_eq!(m.devices[0].lost_since, Some(7000));
    }

    #[test]
    fn cadence_and_staleness_follow_the_collectors_rule() {
        let mut m = LiveModel::default();
        for i in 0..6 {
            m.fold_frame(frame(i * 5000, Some(sample(i * 5000, 0.0, None, 1)), None));
        }
        assert_eq!(m.cadence_ms(), Some(5000));
        // 3 × 5 s = 15 s threshold.
        assert_eq!(m.stale_for(25_000 + 14_000, 1000), None);
        assert_eq!(m.stale_for(25_000 + 16_000, 1000), Some(16_000));
        assert_eq!(LiveModel::default().stale_for(10, 1000), None);
    }

    /// The moment backoff engages, past gaps are all 1 s but the collector has announced a
    /// 5 s sleep: a 5.2 s gap is the plan, not a stall.
    #[test]
    fn announced_backoff_cadence_prevents_a_false_stale() {
        let mut m = LiveModel::default();
        for i in 0..6 {
            m.fold_frame(frame(i * 1000, Some(sample(i * 1000, 0.0, None, 1)), None));
        }
        assert_eq!(
            m.stale_for(5_000 + 5_200, 1000),
            Some(5_200),
            "no announcement"
        );
        let mut f = frame(6_000, Some(sample(6_000, 0.0, None, 1)), None);
        f.cadence_ms = Some(5_000);
        m.fold_frame(f);
        assert_eq!(m.stale_for(6_000 + 5_200, 1000), None);
        assert_eq!(m.stale_for(6_000 + 15_100, 1000), Some(15_100));
    }

    /// Break-it (time): a frame stamped a year ahead then the corrected clock, and stamps
    /// at the u64 edges. The window must stay bounded (the future sample pinned eviction:
    /// unbounded growth at a sample per frame) and no staleness/slope math may overflow.
    #[test]
    fn clock_jumps_and_u64_edges_keep_the_window_bounded() {
        let mut m = LiveModel::default();
        let t0 = 1_780_000_000_000;
        m.fold_frame(frame(t0, Some(sample(t0, 1.0, None, 1)), None));
        let fut = t0 + 365 * 86_400_000;
        m.fold_frame(frame(fut, Some(sample(fut, 1.0, None, 1)), None));
        let frames = 2 * LIVE_WINDOW_MS / 10_000;
        for i in 1..=frames {
            let t = t0 + i * 10_000;
            m.fold_frame(frame(t, Some(sample(t, 1.0, None, 1)), None));
        }
        let n = m.devices[0].series.len() as u64;
        assert!(n <= LIVE_WINDOW_MS / 10_000 + 1, "pinned: {n} samples");

        // ts 0 then u64::MAX: the learned cadence is ~u64::MAX; 3× it overflowed.
        let mut e = LiveModel::default();
        for t in [0, u64::MAX] {
            let mut s = sample(t, 1.0, None, 1);
            s.mem_used_bytes = Some(1 << 30);
            e.fold_frame(frame(t, Some(s), None));
        }
        assert_eq!(e.stale_for(u64::MAX, 1000), None);
        let _ = e.devices[0].vram_slope_per_min(60_000);
        let _ = e.devices[0].vram_slope_per_min(u64::MAX);
    }

    #[test]
    fn window_is_bounded_and_failed_probes_are_not_folded_into_the_ledger() {
        let mut m = LiveModel::default();
        let p = ProcessSample {
            pid: 7,
            ..Default::default()
        };
        m.fold_frame(frame(0, Some(sample(0, 1.0, None, 1)), Some(vec![p])));
        // A failed probe must not read as "pid 7 exited".
        m.fold_frame(frame(1000, Some(sample(1000, 1.0, None, 1)), None));
        assert_eq!(m.ledger.exited().count(), 0);
        m.fold_frame(frame(
            LIVE_WINDOW_MS + 5000,
            Some(sample(LIVE_WINDOW_MS + 5000, 1.0, None, 1)),
            Some(vec![]),
        ));
        assert_eq!(m.ledger.exited().count(), 1);
        assert_eq!(
            m.devices[0].series.len(),
            1,
            "older than the window is dropped"
        );
    }

    #[test]
    fn events_are_capped_and_recording_state_follows_marks() {
        let mut m = LiveModel::default();
        m.fold_event(event(1, EventKind::RecordingStarted));
        assert_eq!(m.child_recording, ChildRecording::Recording);
        let mut deg = event(2, EventKind::RecordingDegraded);
        deg.severity = Severity::Critical;
        m.fold_event(deg);
        assert_eq!(m.child_recording, ChildRecording::Degraded);
        for i in 0..EVENTS_CAP as u64 {
            m.fold_event(event(10 + i, EventKind::IdleGap));
        }
        assert_eq!(m.events.len(), EVENTS_CAP);
        assert_eq!(m.events_dropped, 2);
        assert_eq!(
            m.events_for(None).next().unwrap().ts_ms,
            10 + EVENTS_CAP as u64 - 1
        );
    }

    #[test]
    fn vram_slope() {
        let mut m = LiveModel::default();
        for i in 0..61u64 {
            let mut s = sample(i * 1000, 50.0, None, 1);
            s.mem_used_bytes = Some((1 << 30) + i * 1024 * 1024);
            m.fold_frame(frame(i * 1000, Some(s), None));
        }
        let slope = m.devices[0].vram_slope_per_min(60_000).unwrap();
        assert!((slope - 60.0 * 1024.0 * 1024.0).abs() < 1.0, "{slope}");
    }
}
