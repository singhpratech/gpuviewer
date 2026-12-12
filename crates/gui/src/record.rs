//! The process record: everything known about one process run, assembled from the
//! recording (its whole run, 10s rollups) and this session's ledger (exact per-tick
//! numbers while the window was open). Pure: the screen renders a [`RecordData`].
//!
//! Wording is part of the honesty contract:
//! - "Seen for" is first→last OBSERVATION, never a lifetime; a process already attached
//!   when gpuviewer first looked says so.
//! - Energy is "device energy while it ran" — the whole GPU's — with the number of
//!   processes that shared it; never the process's own.
//! - Throttled time counts OBSERVED throttle buckets; on a source that cannot observe
//!   throttling it reads "not observable", never 0.

use gpuviewer_core::{DeviceId, Event, EventKind, ProcessKind};
use gpuviewer_history::{ProcessRollup, SampleRollup, Tier};

use crate::chart::{self, Pt, GAP_BRIDGE_MS};
use crate::history::{self, Db};
use crate::ledger::{ProcKey, ProcRecord};
use crate::live::Device;

#[derive(Clone, Debug, Default)]
pub struct RecordData {
    pub key: Option<ProcKey>,
    pub pid: u32,
    pub name: String,
    pub cmdline: Option<String>,
    pub user: Option<String>,
    pub container: Option<String>,
    pub kind: ProcessKind,
    pub dev_id: Option<DeviceId>,
    pub dev_label: String,
    pub mem_total: Option<u64>,
    pub running: bool,
    pub first_ms: u64,
    pub last_ms: u64,
    /// First frame it was seen gone (exited runs, this session only).
    pub gone_ms: Option<u64>,
    pub before_session: bool,
    pub peak_mem: Option<(u64, u64)>,
    /// THIS process's mean GPU util over the run — the driver's per-process attribution
    /// (recorded `ProcessRollup::util_avg`, or the ledger's per-tick series), never the
    /// device's. `None` when no per-process util was attributed.
    pub mean_util: Option<f64>,
    /// `None` = throttling not observable on this source over the run.
    pub throttled_ms: Option<u64>,
    pub throttle_reasons: Vec<&'static str>,
    pub energy_wh: Option<f64>,
    /// "(from 10s averages)" / "(power unobserved for 3m)" / "(from the energy counter)".
    pub energy_note: String,
    /// How long the device's power went unread while the process was attached.
    pub energy_unobserved_ms: u64,
    /// Other processes that shared the device during the run (`None` = unknown).
    pub shared_with: Option<usize>,
    pub not_recorded_ms: u64,
    pub not_recorded_note: String,
    /// THIS process's GPU util (per-process attribution only).
    pub util: Vec<Pt>,
    /// The WHOLE device's util over the run — context, labeled as the device's.
    pub device_util: Vec<Pt>,
    pub vram: Vec<Pt>,
    pub throttle: Vec<(u64, u64)>,
    pub holes: Vec<(u64, u64)>,
    pub events: Vec<Event>,
    /// Where "Rewind to …" goes: the first throttle onset in the run, else first seen.
    pub rewind_ms: u64,
    pub rewind_label: String,
    /// The run is known only from this session (no recording covers it).
    pub session_only: bool,
    /// GPU buffers in SYSTEM RAM at the last observation (integrated GPUs) — never VRAM.
    pub sysmem: Option<u64>,
    /// Live: each "—" column of the last observation with its reason
    /// (`gpuviewer_core::absence::proc_absent_reasons`) — the tiles' "—" hover text.
    pub why: Vec<(&'static str, &'static str)>,
}

impl RecordData {
    /// The observed reason column `col` was "—", if the live record has one.
    pub fn why_of(&self, col: &str) -> Option<&'static str> {
        self.why.iter().find(|(c, _)| *c == col).map(|(_, w)| *w)
    }
}

/// Build a record. `live` is the ledger's record (with its gone time when exited) and
/// the device's live state; `db` is the recording, when there is one.
pub fn build(
    key: &ProcKey,
    live: Option<(&ProcRecord, Option<u64>)>,
    device: Option<&Device>,
    dev_label: String,
    db: Option<&Db>,
    extra_events: &[Event],
) -> RecordData {
    let mut r = RecordData {
        key: Some(key.clone()),
        pid: key.pid,
        dev_id: Some(key.dev.clone()),
        dev_label,
        first_ms: key.first_seen_ms,
        last_ms: key.first_seen_ms,
        mem_total: device.and_then(|d| d.mem_total),
        ..Default::default()
    };
    if let Some((rec, gone)) = live {
        r.name = rec.sample.name.clone();
        r.cmdline = rec.sample.cmdline.clone();
        r.user = rec.sample.user.clone();
        r.container = rec.sample.container.clone();
        r.kind = rec.sample.kind;
        r.running = gone.is_none();
        r.gone_ms = gone;
        r.first_ms = rec.first_seen_ms;
        r.last_ms = rec.last_seen_ms;
        r.before_session = rec.before_session;
        r.peak_mem = rec.peak_mem.zip(rec.peak_mem_ms);
        r.sysmem = rec.sample.gpu_sysmem_bytes;
        if let Some(d) = device {
            r.why = gpuviewer_core::absence::proc_absent_reasons(
                d.info.backend.as_deref().unwrap_or(""),
                d.info.vendor(),
                &rec.sample,
            );
        }
    }

    // The recorded run, if the recording has it.
    let buckets: Vec<ProcessRollup> = db
        .map(|db| db.process_run(&key.dev, key.pid, r.first_ms.max(key.first_seen_ms)))
        .unwrap_or_default()
        .into_iter()
        .filter(|b| r.name.is_empty() || b.name == r.name)
        .collect();
    if let (Some(first), Some(last)) = (buckets.first(), buckets.last()) {
        if r.name.is_empty() {
            r.name = first.name.clone();
            r.kind = first.kind;
            r.container = first.container.clone();
        }
        if r.cmdline.is_none() {
            r.cmdline = last.cmdline.clone();
        }
        r.first_ms = r.first_ms.min(first.bucket_ms);
        r.last_ms = r.last_ms.max(last.bucket_ms + Tier::TenSec.width_ms());
        if r.before_session && first.bucket_ms < key.first_seen_ms {
            // The recording saw it start earlier than this session did.
            r.before_session = false;
        }
        for b in &buckets {
            if let Some(m) = b.mem_max {
                if r.peak_mem.is_none_or(|(pk, _)| m > pk) {
                    r.peak_mem = Some((m, b.bucket_ms));
                }
            }
        }
    } else {
        r.session_only = true;
    }

    // Device-side series over the run.
    let (from, to) = (r.first_ms, r.last_ms.max(r.first_ms + 1));
    let rows: Vec<SampleRollup> = db
        .map(|db| db.rollups(&key.dev, from, to, Tier::TenSec))
        .unwrap_or_default();
    if !rows.is_empty() {
        let tier = Tier::TenSec;
        r.device_util = history::pts(&rows, tier, |x| x.util_avg.map(f64::from));
        r.throttle = history::throttle_spans(&rows, tier);
        r.holes = history::holes(&rows, tier, from, to);
        // Every missing 10s bucket counts — never "no gaps" over a skipped one.
        r.not_recorded_ms = history::missing_ms(&rows, tier, from, to);
        let present: std::collections::BTreeSet<u64> =
            buckets.iter().map(|b| b.bucket_ms).collect();
        let attached: Vec<&SampleRollup> = rows
            .iter()
            .filter(|x| present.is_empty() || present.contains(&x.bucket_ms))
            .collect();
        // The process's OWN util: its per-process buckets, never the device rows (a 3%
        // job on a 70%-busy GPU once read "63% · per-process").
        r.util = buckets
            .iter()
            .map(|b| Pt::new(b.bucket_ms + 5_000, b.util_avg.map(f64::from)))
            .collect();
        r.mean_util = mean(buckets.iter().filter_map(|b| b.util_avg.map(f64::from)));
        if history::throttle_observable(&rows) {
            // Fraction of each bucket's frames that were throttled × the bucket width.
            let ms: f64 = attached
                .iter()
                .filter(|x| x.n > 0)
                .map(|x| x.throttle_n as f64 / x.n as f64 * tier.width_ms() as f64)
                .sum();
            r.throttled_ms = Some(ms as u64);
            let mut reasons = Vec::new();
            if attached.iter().any(|x| x.throttle_thermal_n > 0) {
                reasons.push("thermal");
            }
            if attached.iter().any(|x| x.throttle_power_n > 0) {
                reasons.push("power cap");
            }
            if attached.iter().any(|x| x.throttle_hw_n > 0) {
                reasons.push("hw slowdown");
            }
            r.throttle_reasons = reasons;
        }
        // Device energy over the attached buckets, from 10s power averages.
        let mut mj = None::<f64>;
        let mut unobserved = 0u64;
        for x in &attached {
            match x.power_avg_mw {
                Some(p) => {
                    *mj.get_or_insert(0.0) += p as f64 * tier.width_ms() as f64 / 1000.0;
                }
                None => unobserved += tier.width_ms(),
            }
        }
        r.energy_wh = mj.map(|mj| mj / 3_600_000.0);
        r.energy_unobserved_ms = unobserved;
        r.energy_note = if unobserved > 0 {
            format!(
                "from 10s averages · power unobserved for {}",
                crate::fmt::dur(unobserved)
            )
        } else {
            "from 10s power averages".into()
        };
        r.shared_with = db.and_then(|db| db.coresident(&key.dev, key.pid, from, to));
        r.vram = if buckets.is_empty() {
            Vec::new()
        } else {
            buckets
                .iter()
                .map(|b| Pt::new(b.bucket_ms + 5_000, b.mem_max.map(|m| m as f64)))
                .collect()
        };
    } else if let Some((rec, _)) = live {
        // Session-only: the device's live series and the ledger's exact tallies.
        if let Some(d) = device {
            let samples: Vec<_> = d.since(from).filter(|s| s.ts_ms <= to).collect();
            r.device_util = samples
                .iter()
                .map(|s| Pt::new(s.ts_ms, s.util_pct.map(f64::from)))
                .collect();
            let flags: Vec<(u64, Option<bool>)> = samples
                .iter()
                .map(|s| (s.ts_ms, s.throttle.map(|t| t.any())))
                .collect();
            r.throttle = chart::throttle_spans(&flags, GAP_BRIDGE_MS);
            let times: Vec<u64> = samples.iter().map(|s| s.ts_ms).collect();
            r.holes = chart::holes(&times, from, to, GAP_BRIDGE_MS);
            if flags.iter().any(|(_, f)| f.is_some()) {
                r.throttled_ms = Some(r.throttle.iter().map(|(a, b)| b - a).sum());
            }
        }
        r.vram = rec
            .series
            .iter()
            .map(|p| Pt::new(p.ts_ms, p.mem.map(|m| m as f64)))
            .collect();
        // The process's own per-tick util from the ledger — never the device's.
        r.util = rec
            .series
            .iter()
            .map(|p| Pt::new(p.ts_ms, p.util.map(f64::from)))
            .collect();
        r.mean_util = mean(rec.series.iter().filter_map(|p| p.util.map(f64::from)));
        r.energy_wh = rec.energy.wh();
        r.energy_unobserved_ms = rec.energy.unobserved_ms;
        let mut notes = Vec::new();
        if rec.energy.from_counter {
            notes.push("partly from the device energy counter".to_string());
        }
        if rec.energy.unobserved_ms > 0 {
            notes.push(format!(
                "power unobserved for {}",
                crate::fmt::dur(rec.energy.unobserved_ms)
            ));
        }
        r.energy_note = notes.join(" · ");
        r.shared_with = (!rec.energy.others_saturated).then_some(rec.energy.others.len());
    }

    if rows.is_empty() {
        r.not_recorded_ms = r.holes.iter().map(|(a, b)| b - a).sum();
    }

    // Events during the run on this device; process events only for THIS pid.
    let mut evs: Vec<Event> = db
        .map(|db| db.events(from, to + 10_000))
        .unwrap_or_default();
    for e in extra_events {
        if e.ts_ms >= from && e.ts_ms <= to + 10_000 && !evs.iter().any(|x| same_event(x, e)) {
            evs.push(e.clone());
        }
    }
    let pid_tag = format!("pid {}", key.pid);
    evs.retain(|e| {
        (e.device == key.dev || e.kind == EventKind::HostSuspended)
            && match e.kind {
                EventKind::ProcessAttached | EventKind::ProcessExited | EventKind::CpuSpillover => {
                    e.title.contains(&pid_tag) || e.evidence.contains(&pid_tag)
                }
                _ => true,
            }
    });
    evs.sort_by_key(|e| std::cmp::Reverse(e.ts_ms));
    let suspended: Vec<&Event> = evs
        .iter()
        .filter(|e| e.kind == EventKind::HostSuspended)
        .collect();
    r.not_recorded_note = if r.not_recorded_ms == 0 {
        "no gaps in the recording".into()
    } else if let Some(s) = suspended.first() {
        format!(
            "host likely asleep — {}",
            crate::fmt::ellipsize(&s.title, 80)
        )
    } else if r.session_only {
        "not covered by a recording".into()
    } else {
        "gpuviewer was not recording".into()
    };
    let onset = evs
        .iter()
        .filter(|e| e.kind == EventKind::ThrottleStart)
        .map(|e| e.ts_ms)
        .min();
    (r.rewind_ms, r.rewind_label) = match onset {
        Some(t) => (t, format!("Rewind to {} onset", crate::fmt::hm(t))),
        None => (
            r.first_ms,
            format!("Rewind to {}", crate::fmt::hm(r.first_ms)),
        ),
    };
    r.events = evs;
    r
}

/// The mean of `vals`, `None` when there are none (never a 0 for "unattributed").
fn mean(vals: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = vals.fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
    (n > 0).then(|| sum / n as f64)
}

fn same_event(a: &Event, b: &Event) -> bool {
    a.ts_ms == b.ts_ms && a.kind == b.kind && a.title == b.title && a.device == b.device
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::tests::{scratch, seed};
    use crate::ledger::Ledger;
    use gpuviewer_core::mock::MockBackend;
    use gpuviewer_core::{DynamicSample, ProcessSample, ThrottleReasons};

    #[test]
    fn recorded_run_reads_whole_run_stats_and_holes() {
        let path = scratch("record");
        let t0 = 1_780_000_000_000u64;
        let t1 = t0 + 30 * 60_000;
        seed(&path, t0, t1, Some((t0 + 10 * 60_000, t0 + 14 * 60_000)));
        let db = Db::open(&path).unwrap();
        // The mock's training job (pid 4521) on the NVIDIA board runs throughout.
        let dev = MockBackend::new().tick_at(t0)[0].0.clone();
        let pid = MockBackend::new().tick_at(t0)[0].2[0].pid;
        let key = ProcKey {
            dev: dev.clone(),
            pid,
            first_seen_ms: t0 + 20 * 60_000,
        };
        let r = build(&key, None, None, "GPU0".into(), Some(&db), &[]);
        assert!(!r.session_only);
        assert!(
            r.first_ms <= t0 + 10_000,
            "the recording saw it from the start"
        );
        assert!(r.last_ms >= t1 - 10_000);
        assert!(r.peak_mem.is_some());
        assert!(r.mean_util.is_some());
        assert!(
            r.throttled_ms.is_some(),
            "the mock board observes throttling"
        );
        assert!(r.energy_wh.is_some_and(|wh| wh > 0.0));
        assert!(r.energy_note.contains("10s"));
        assert!(
            r.not_recorded_ms >= 3 * 60_000,
            "the 4-minute suspend is a hole"
        );
        assert!(r.util.len() > 100);
        assert!(r.rewind_label.starts_with("Rewind to"));
    }

    /// Regression (real RTX 4090 Laptop, 2026-12-11): a restart left the 10s bucket
    /// 15:13:10 unwritten between 15:13:00 and 15:13:20. The Live chart hatched it; the
    /// Xorg record said "Not recorded 0s · no gaps in the recording" and drew no hole —
    /// two midpoints exactly 20 s apart sat inside the old 2×width bridge. One missing
    /// bucket is now 10 s not recorded, drawn as a hole, and never "no gaps".
    #[test]
    fn one_missing_10s_bucket_is_a_gap_in_the_record() {
        use gpuviewer_core::Vendor;
        use gpuviewer_history::{DataSource, Recorder, SqliteStore};
        let path = scratch("record-one-bucket-gap");
        let dev = DeviceId("gpu-gap".into());
        let t0 = 1_780_000_000_000u64; // a 10 s boundary
        assert_eq!(t0 % 10_000, 0);
        let proc_s = ProcessSample {
            pid: 1623,
            name: "Xorg".into(),
            mem_bytes: Some(64 << 20),
            ..Default::default()
        };
        {
            let (store, _) = SqliteStore::open_recording(&path, DataSource::Mock).unwrap();
            let mut rec = Recorder::new(store);
            rec.store_mut()
                .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(8 << 30))
                .unwrap();
            // Buckets t0 and t0+20 s; t0+10 s gets no frame at all.
            for ts in (t0..t0 + 10_000)
                .chain(t0 + 20_000..t0 + 30_000)
                .step_by(1000)
            {
                let s = DynamicSample {
                    ts_ms: ts,
                    util_pct: Some(5.0),
                    power_mw: Some(20_000),
                    ..Default::default()
                };
                rec.observe(&dev, &s, std::slice::from_ref(&proc_s));
            }
            rec.flush();
        }
        let db = Db::open(&path).unwrap();
        let key = ProcKey {
            dev: dev.clone(),
            pid: 1623,
            first_seen_ms: t0,
        };
        let r = build(&key, None, None, "GPU0".into(), Some(&db), &[]);
        assert!(!r.session_only);
        assert_eq!(r.not_recorded_ms, 10_000, "exactly the one missing bucket");
        assert_ne!(r.not_recorded_note, "no gaps in the recording");
        assert!(
            r.holes
                .iter()
                .any(|&(a, b)| a <= t0 + 10_000 && b >= t0 + 20_000),
            "the missing bucket is drawn as a hole: {:?}",
            r.holes
        );
        // Every bucket present: 0 and "no gaps" — and no hole.
        let full = scratch("record-no-gap");
        {
            let (store, _) = SqliteStore::open_recording(&full, DataSource::Mock).unwrap();
            let mut rec = Recorder::new(store);
            rec.store_mut()
                .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(8 << 30))
                .unwrap();
            for ts in (t0..t0 + 30_000).step_by(1000) {
                let s = DynamicSample {
                    ts_ms: ts,
                    util_pct: Some(5.0),
                    ..Default::default()
                };
                rec.observe(&dev, &s, std::slice::from_ref(&proc_s));
            }
            rec.flush();
        }
        let db = Db::open(&full).unwrap();
        let r = build(&key, None, None, "GPU0".into(), Some(&db), &[]);
        assert_eq!(r.not_recorded_ms, 0);
        assert_eq!(r.not_recorded_note, "no gaps in the recording");
        assert!(r.holes.is_empty(), "{:?}", r.holes);
    }

    /// Grading (cycle 1): the record's "Mean GPU util · per-process" tile and its blue
    /// "this process" line were the DEVICE's util — blender at 3% read 63%. Both now come
    /// from the process's own attribution, recorded and session-only; the device's util
    /// is its own, labeled series.
    #[test]
    fn the_record_shows_the_process_util_not_the_device_util() {
        use gpuviewer_core::Vendor;
        use gpuviewer_history::{DataSource, Recorder, SqliteStore};
        let path = scratch("record-proc-util");
        let dev = DeviceId("gpu-util".into());
        let t0 = 1_780_000_000_000u64;
        let dev_s = |ts| DynamicSample {
            ts_ms: ts,
            util_pct: Some(70.0),
            power_mw: Some(100_000),
            ..Default::default()
        };
        let proc_s = |util| ProcessSample {
            pid: 77,
            name: "blender".into(),
            mem_bytes: Some(1 << 30),
            util_pct: util,
            ..Default::default()
        };
        {
            let (store, _) = SqliteStore::open_recording(&path, DataSource::Mock).unwrap();
            let mut rec = Recorder::new(store);
            rec.store_mut()
                .register_device(&dev, "Test GPU", Vendor::Nvidia, Some(8 << 30))
                .unwrap();
            for i in 0..120u64 {
                rec.observe(&dev, &dev_s(t0 + i * 1000), &[proc_s(Some(3.0))]);
            }
            rec.flush();
        }
        let db = Db::open(&path).unwrap();
        let key = ProcKey {
            dev: dev.clone(),
            pid: 77,
            first_seen_ms: t0,
        };
        let r = build(&key, None, None, "GPU0".into(), Some(&db), &[]);
        assert!(!r.session_only);
        let m = r.mean_util.expect("per-process util was recorded");
        assert!(
            (m - 3.0).abs() < 0.5,
            "process mean util {m}, not the device's 70"
        );
        assert!(!r.util.is_empty());
        assert!(
            r.util
                .iter()
                .filter_map(|p| p.v)
                .all(|v| (v - 3.0).abs() < 0.5),
            "{:?}",
            r.util
        );
        assert!(
            r.device_util.iter().filter_map(|p| p.v).any(|v| v > 60.0),
            "the device's util is its own series"
        );

        // Session-only: the ledger's per-process series, not the device samples.
        let mut ledger = Ledger::default();
        let mut model = crate::live::LiveModel::default();
        for i in 0..20u64 {
            let s = dev_s(i * 1000);
            let p = proc_s(Some(3.0));
            ledger.observe(&dev, &s, std::slice::from_ref(&p));
            model.fold_frame(crate::live::tests::frame(i * 1000, Some(s), Some(vec![p])));
        }
        let rec = ledger.running(&dev).next().unwrap().clone();
        let r = build(
            &rec.key(),
            Some((&rec, None)),
            model.devices.first(),
            "GPU0".into(),
            None,
            &[],
        );
        assert!(r.session_only);
        assert_eq!(r.mean_util, Some(3.0));
        assert!(r.util.iter().filter_map(|p| p.v).all(|v| v == 3.0));
        assert!(r.device_util.iter().filter_map(|p| p.v).all(|v| v == 70.0));

        // No per-process attribution: "—", never the device's number.
        let mut ledger = Ledger::default();
        for i in 0..20u64 {
            ledger.observe(&dev, &dev_s(i * 1000), &[proc_s(None)]);
        }
        let rec = ledger.running(&dev).next().unwrap().clone();
        let r = build(
            &rec.key(),
            Some((&rec, None)),
            model.devices.first(),
            "GPU0".into(),
            None,
            &[],
        );
        assert_eq!(r.mean_util, None, "unattributed util is unknown, not 70%");
        assert!(r.util.iter().all(|p| p.v.is_none()));
    }

    #[test]
    fn session_only_run_uses_ledger_and_says_unobservable() {
        let dev = DeviceId("gpu0".into());
        let mut ledger = Ledger::default();
        let mut model = crate::live::LiveModel::default();
        for i in 0..20u64 {
            let s = DynamicSample {
                ts_ms: i * 1000,
                util_pct: Some(50.0),
                power_mw: Some(100_000),
                throttle: None,
                ..Default::default()
            };
            let p = ProcessSample {
                pid: 9,
                name: "job".into(),
                mem_bytes: Some(1 << 30),
                ..Default::default()
            };
            ledger.observe(&dev, &s, std::slice::from_ref(&p));
            model.fold_frame(crate::live::tests::frame(i * 1000, Some(s), Some(vec![p])));
        }
        let rec = ledger.running(&dev).next().unwrap().clone();
        let key = rec.key();
        let r = build(
            &key,
            Some((&rec, None)),
            model.devices.first(),
            "GPU0".into(),
            None,
            &[],
        );
        assert!(r.session_only && r.running);
        assert_eq!(r.throttled_ms, None, "unobservable throttle is not 0");
        // The process carried no util of its own: the device's 50% is not its number.
        assert_eq!(r.mean_util, None);
        assert!(r.device_util.iter().filter_map(|p| p.v).all(|v| v == 50.0));
        // 19 s × 100 W = 1900 J.
        assert!((r.energy_wh.unwrap() - 1900.0 / 3600.0).abs() < 1e-9);
        assert_eq!(r.shared_with, Some(0));
        assert_eq!(r.peak_mem, Some((1 << 30, 0)));
        let _ = ThrottleReasons::default();

        // Cycle-2 grading: the record's "—" tiles said a generic sentence and an iGPU
        // process's system-RAM GPU memory was dropped. The live sample's observed cause
        // now reaches the util tile, and system RAM is its own figure (never VRAM).
        let mut rec = rec;
        rec.sample.util_pct = None;
        rec.sample.gpu_sysmem_bytes = Some(384 << 20);
        rec.sample
            .note_absent("util_pct", gpuviewer_core::absence::cause::NO_UTIL_SAMPLE);
        let mut d = model.devices[0].clone();
        d.info.backend = Some("nvidia".into());
        d.info.vendor = Some("nvidia".into());
        let r = build(&key, Some((&rec, None)), Some(&d), "GPU0".into(), None, &[]);
        assert_eq!(r.sysmem, Some(384 << 20));
        assert!(
            r.why_of("util")
                .is_some_and(|w| w.contains("no NVML utilization sample")),
            "{:?}",
            r.why
        );
        assert_eq!(r.why_of("vram"), None, "VRAM was read");
    }
}
