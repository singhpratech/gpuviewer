//! Read-only access to the recording (the tray's `history.db`, `history-mock.db` under
//! `--mock`, or `--db`). The GUI never writes it and never takes its instance lock —
//! `SqliteStore::open_readonly` is the same path `report`/`view`/replay use beside a
//! live recorder.

use std::path::{Path, PathBuf};

use gpuviewer_core::{DeviceId, Event};
use gpuviewer_history::store::default_data_dir;
use gpuviewer_history::{
    DataSource, DeviceRow, ProcessRollup, SampleRollup, SqliteStore, Tier, RETAIN_10S_MS,
};

use crate::chart::{merge_spans, Pt, GAP_BRIDGE_MS};

/// The default history file for this data source (the same resolver every gpuviewer
/// binary uses, so the GUI reads exactly what the tray records).
pub fn default_path(mock: bool) -> Option<PathBuf> {
    default_data_dir().ok().map(|d| {
        d.join(if mock {
            "history-mock.db"
        } else {
            "history.db"
        })
    })
}

pub struct Db {
    store: SqliteStore,
    pub path: PathBuf,
    pub source: Option<DataSource>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("path", &self.path).finish()
    }
}

/// How long a UI-thread query waits on a lock held by another program (see [`Db::open`]).
const UI_BUSY_TIMEOUT_MS: u32 = 250;

impl Db {
    /// Open an existing recording read-only. A missing file is an error ("nothing
    /// recorded yet"), never created.
    pub fn open(path: &Path) -> Result<Db, String> {
        if !path.exists() {
            return Err(format!("no recording at {} yet", path.display()));
        }
        // Every query runs on the UI thread: a lock another program holds must cost a
        // short stall and a clear error, never the store's default 5 s wait per query.
        let store = SqliteStore::open_readonly_waiting(path, UI_BUSY_TIMEOUT_MS)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        store.devices().map_err(|e| {
            if e.to_string().contains("locked") || e.to_string().contains("busy") {
                format!(
                    "{} is locked by another program — retrying shortly",
                    path.display()
                )
            } else {
                format!("{} is not a gpuviewer recording ({e})", path.display())
            }
        })?;
        let source = store.data_source().ok().flatten();
        Ok(Db {
            store,
            path: path.to_path_buf(),
            source,
        })
    }

    // Every string loaded from a recording is cleaned here, at the boundary: a `.gpvr`
    // is made to be passed around, and a `\n` or a bidi override in a name or title
    // would forge or reorder text inside a row ([`gpuviewer_core::printable`]). Ids stay
    // as stored — they are the keys the next query uses.

    pub fn devices(&self) -> Vec<DeviceRow> {
        let mut rows = self.store.devices().unwrap_or_default();
        for d in &mut rows {
            gpuviewer_core::make_printable(&mut d.name);
        }
        rows
    }

    /// `[first recorded bucket, end of latest bucket]`. The start is the store's
    /// finest-resolution coverage start (`earliest_recorded_ms`: the oldest 10s bucket,
    /// or the 1m one where the 10s rows were pruned) — NOT the MIN across tiers, which is
    /// always a minute floor and once made "Recorded since" and the replay edge claim up
    /// to 59 s before the first frame (the TUI already used the first recorded bucket).
    pub fn span(&self) -> Option<(u64, u64)> {
        let a = self.store.earliest_recorded_ms().ok().flatten()?;
        let b = self.store.latest_bucket_ms().ok().flatten()?;
        Some((a, b + Tier::TenSec.width_ms()))
    }

    pub fn rollups(&self, dev: &DeviceId, from: u64, to: u64, tier: Tier) -> Vec<SampleRollup> {
        self.store
            .samples_between(dev, from.saturating_sub(tier.width_ms()), to, tier)
            .unwrap_or_default()
    }

    /// Rollups for a window at the tier that fits it, falling back to the other tier
    /// when the preferred one holds nothing there (10s rows age out after 48h).
    pub fn rollups_auto(
        &self,
        dev: &DeviceId,
        from: u64,
        to: u64,
        now: u64,
    ) -> (Tier, Vec<SampleRollup>) {
        let tier = pick_tier(from, to, now);
        let rows = self.rollups(dev, from, to, tier);
        if !rows.is_empty() {
            return (tier, rows);
        }
        let other = if tier == Tier::TenSec {
            Tier::OneMin
        } else {
            Tier::TenSec
        };
        (other, self.rollups(dev, from, to, other))
    }

    pub fn events(&self, from: u64, to: u64) -> Vec<Event> {
        let mut events = self.store.events_between(from, to).unwrap_or_default();
        events.iter_mut().for_each(Event::make_printable);
        events
    }

    pub fn processes_at(&self, dev: &DeviceId, at: u64) -> Vec<ProcessRollup> {
        let mut rows = self.store.processes_at(dev, at).unwrap_or_default();
        rows.iter_mut().for_each(clean_process);
        rows
    }

    /// The recorded run of `pid` on `dev` that contains (or is nearest to) `around_ms`:
    /// its 10s buckets, split from other runs of a recycled pid by a name change or a
    /// gap longer than [`RUN_SPLIT_MS`].
    pub fn process_run(&self, dev: &DeviceId, pid: u32, around_ms: u64) -> Vec<ProcessRollup> {
        let rows = self
            .store
            .process_buckets(
                dev,
                pid,
                around_ms.saturating_sub(RETAIN_10S_MS),
                around_ms.saturating_add(RETAIN_10S_MS),
            )
            .unwrap_or_default();
        let mut rows = rows;
        rows.iter_mut().for_each(clean_process);
        split_runs(rows)
            .into_iter()
            .min_by_key(|run| {
                let (a, b) = (
                    run[0].bucket_ms,
                    run[run.len() - 1].bucket_ms.saturating_add(10_000),
                );
                if around_ms >= a && around_ms <= b {
                    0
                } else {
                    around_ms.abs_diff(a).min(around_ms.abs_diff(b))
                }
            })
            .unwrap_or_default()
    }

    pub fn coresident(&self, dev: &DeviceId, pid: u32, from: u64, to: u64) -> Option<usize> {
        self.store.coresident_pids(dev, pid, from, to).ok()
    }
}

/// A recorded process row's display strings made printable (see [`Db::devices`]).
fn clean_process(r: &mut ProcessRollup) {
    gpuviewer_core::make_printable(&mut r.name);
    gpuviewer_core::make_printable_opt(&mut r.container);
    gpuviewer_core::make_printable_opt(&mut r.cmdline);
}

/// A recycled pid is a new run: split where the name changes or the pid was absent for
/// longer than this.
pub const RUN_SPLIT_MS: u64 = 30 * 60_000;

pub fn split_runs(rows: Vec<ProcessRollup>) -> Vec<Vec<ProcessRollup>> {
    let mut out: Vec<Vec<ProcessRollup>> = Vec::new();
    for r in rows {
        let new_run = out.last().and_then(|run| run.last()).is_none_or(|last| {
            last.name != r.name || r.bucket_ms.saturating_sub(last.bucket_ms) > RUN_SPLIT_MS
        });
        if new_run {
            out.push(vec![r]);
        } else if let Some(run) = out.last_mut() {
            run.push(r);
        }
    }
    out
}

/// 10s detail while it exists and the window is short enough to want it (≤ 3h — the
/// TUI timeline uses 10s only at its 1h rung; the GUI's wider canvas affords more), else
/// the 1m tier.
pub fn pick_tier(from: u64, to: u64, now: u64) -> Tier {
    if to.saturating_sub(from) <= 3 * 3_600_000 && from + RETAIN_10S_MS >= now {
        Tier::TenSec
    } else {
        Tier::OneMin
    }
}

/// Bucket midpoint — where a bucket's aggregate is plotted.
pub fn mid(r: &SampleRollup, tier: Tier) -> u64 {
    r.bucket_ms + tier.width_ms() / 2
}

/// The gap beyond which two buckets are NOT adjacent (a hole between them): more than
/// one bucket width plus jitter. Adjacent buckets' midpoints are exactly one width
/// apart; ONE missing 10s bucket puts them two widths apart and must read as a hole —
/// at 2× width it bridged it, and a process record said "no gaps in the recording"
/// beside a Live chart that hatched the same 10 s (and the TUI, whose 15 s bridge
/// already breaks there).
pub fn bucket_gap(tier: Tier) -> u64 {
    (tier.width_ms() * 3 / 2).max(GAP_BRIDGE_MS)
}

/// How much of `[from, to)` has no bucket in `rows`: every `tier`-aligned bucket start
/// between the first and last recorded bucket that is absent, times the width — the
/// unrecorded time exactly, unlike the midpoint-to-midpoint [`holes`] a chart draws
/// (which also cover half of each neighbor). The edges before the first and after the
/// last bucket count only past [`bucket_gap`], as [`holes`] treats them: the bucket in
/// progress (a run still going) is not written yet, and is not a gap.
pub fn missing_ms(rows: &[SampleRollup], tier: Tier, from: u64, to: u64) -> u64 {
    let w = tier.width_ms();
    let present: std::collections::BTreeSet<u64> = rows.iter().map(|r| r.bucket_ms).collect();
    let (Some(&first), Some(&last)) = (present.first(), present.last()) else {
        return to.saturating_sub(from);
    };
    let interior = (first..=last)
        .step_by(w as usize)
        .filter(|b| !present.contains(b))
        .count() as u64
        * w;
    let edge = |d: u64| if d > bucket_gap(tier) { d } else { 0 };
    interior + edge(first.saturating_sub(from)) + edge(to.saturating_sub(last + w))
}

pub fn pts(rows: &[SampleRollup], tier: Tier, f: impl Fn(&SampleRollup) -> Option<f64>) -> Vec<Pt> {
    rows.iter().map(|r| Pt::new(mid(r, tier), f(r))).collect()
}

/// Observed throttling from rollups: a bucket in which any frame saw a throttle bit is a
/// FACT and shades its whole width. `throttle_n == 0` shades nothing — whether that is
/// "observed quiet" or "never observable" (`throttle_observed_n == 0`) is irrelevant to
/// shading, and is reported by [`throttle_observable`].
pub fn throttle_spans(rows: &[SampleRollup], tier: Tier) -> Vec<(u64, u64)> {
    merge_spans(
        rows.iter()
            .filter(|r| r.throttle_n > 0)
            .map(|r| (r.bucket_ms, r.bucket_ms + tier.width_ms()))
            .collect(),
    )
}

/// Whether any bucket in view could observe throttling at all (pre-v3 rows that
/// recorded a throttle count are observable by construction).
pub fn throttle_observable(rows: &[SampleRollup]) -> bool {
    rows.iter()
        .any(|r| r.throttle_observed_n > 0 || r.throttle_n > 0)
}

/// Unrecorded spans in `[t0, t1]` from bucket presence.
pub fn holes(rows: &[SampleRollup], tier: Tier, t0: u64, t1: u64) -> Vec<(u64, u64)> {
    let times: Vec<u64> = rows.iter().map(|r| mid(r, tier)).collect();
    crate::chart::holes(&times, t0, t1, bucket_gap(tier))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpuviewer_core::mock::MockBackend;
    use gpuviewer_core::{EventEngine, EventKind, GpuBackend};
    use gpuviewer_history::Recorder;

    /// One missing bucket is a hole (midpoints two widths apart), adjacent buckets are
    /// not, and `missing_ms` counts exactly the absent buckets — with the bucket still
    /// in progress at the end forgiven, as `holes` forgives it.
    #[test]
    fn a_single_missing_bucket_is_a_hole_and_counts_its_width() {
        let dev = DeviceId("gap".into());
        let row = |b: u64| crate::grade3_tests::null_row(&dev, b);
        let t = 1_780_000_000_000u64;
        let rows = [row(t), row(t + 10_000), row(t + 30_000)];
        let h = holes(&rows, Tier::TenSec, t, t + 40_000);
        assert_eq!(h, vec![(t + 15_000, t + 35_000)], "{h:?}");
        assert_eq!(missing_ms(&rows, Tier::TenSec, t, t + 40_000), 10_000);
        // The run still going 8 s into the next, unwritten bucket: not a gap.
        assert_eq!(missing_ms(&rows, Tier::TenSec, t, t + 48_000), 10_000);
        // A minute with no bucket at all after the last one is.
        assert_eq!(missing_ms(&rows, Tier::TenSec, t, t + 100_000), 70_000);
        let one_min = [row(0), row(120_000)];
        assert_eq!(holes(&one_min, Tier::OneMin, 0, 180_000).len(), 1);
        assert_eq!(missing_ms(&one_min, Tier::OneMin, 0, 180_000), 60_000);
    }

    /// Seed a recording the way `gpuviewer demo` does: the real mock sims through the
    /// real event engine and recorder, at 1s steps over `[from, to]`, skipping
    /// `skip` (a simulated suspend — the hole every honest chart must show).
    pub fn seed(path: &Path, from: u64, to: u64, skip: Option<(u64, u64)>) -> Vec<Event> {
        let (store, _) = SqliteStore::open_recording(path, DataSource::Mock).unwrap();
        let mut rec = Recorder::new(store);
        let mut mock = MockBackend::new();
        let mut engine = EventEngine::new();
        let mut infos = Vec::new();
        for (i, id) in mock.devices().into_iter().enumerate() {
            let info = mock.static_info(&id).unwrap();
            rec.store_mut()
                .register_device(&id, &info.name, info.vendor, info.mem_total_bytes)
                .unwrap();
            engine.register_device(id, format!("GPU{i}"));
            infos.push(info);
        }
        let mut all = Vec::new();
        for ts in (from..=to).step_by(1000) {
            if skip.is_some_and(|(a, b)| ts >= a && ts < b) {
                continue;
            }
            let mut evs = Vec::new();
            for (id, s, procs) in &mock.tick_at(ts) {
                let info = infos.iter().find(|i| i.id == *id).unwrap();
                evs.extend(engine.observe(
                    id,
                    s,
                    Some(procs.as_slice()),
                    info.mem_total_bytes,
                    info.temp_slowdown_c,
                ));
                rec.observe(id, s, procs);
            }
            rec.record_events(&evs);
            all.extend(evs);
        }
        rec.flush();
        all
    }

    pub fn scratch(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("gpuviewer-gui-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("h.db")
    }

    /// Break-it regression: a recording another program holds an exclusive lock on froze
    /// the window for the 5 s busy timeout on every open attempt (retried by the 10 s
    /// status poll, so the GUI hung half the time), then called the healthy file "not a
    /// gpuviewer recording". The open gives up quickly and names the lock.
    #[test]
    fn a_locked_recording_is_named_locked_and_never_hangs_the_ui() {
        let path = scratch("db-locked");
        let t0 = 1_780_000_000_000u64;
        seed(&path, t0, t0 + 60_000, None);
        assert!(Db::open(&path).is_ok());
        let c = rusqlite::Connection::open(&path).unwrap();
        c.pragma_update(None, "locking_mode", "EXCLUSIVE").unwrap();
        c.execute_batch("BEGIN EXCLUSIVE; CREATE TABLE IF NOT EXISTS zz(x);")
            .unwrap();
        let t = std::time::Instant::now();
        let Err(err) = Db::open(&path) else {
            panic!("a locked file cannot be read")
        };
        assert!(
            t.elapsed() < std::time::Duration::from_secs(2),
            "UI-thread open must give up fast, took {:?}",
            t.elapsed()
        );
        assert!(err.contains("locked"), "{err}");
        assert!(!err.contains("not a gpuviewer recording"), "{err}");
        c.execute_batch("ROLLBACK;").unwrap();
        drop(c);
        assert!(Db::open(&path).is_ok(), "readable again once released");
    }

    /// Checklist cycle 2: a recording that starts mid-minute (at :23) said "Recorded
    /// since HH:MM:00" — the minute floor of the 1m tier. The span starts at the first
    /// recorded 10 s bucket, so the note can say at most 9 s earlier than the first frame.
    #[test]
    fn the_span_starts_at_the_first_recorded_bucket_not_the_minute() {
        let path = scratch("db-mid-minute");
        let minute = 1_780_000_020_000u64 / 60_000 * 60_000;
        let t0 = minute + 23_000;
        seed(&path, t0, t0 + 3 * 60_000, None);
        let db = Db::open(&path).unwrap();
        let (a, _) = db.span().unwrap();
        assert_eq!(a, minute + 20_000, "the first 10 s bucket, not {minute}");
        assert!(t0 - a < 10_000);
        assert_ne!(crate::fmt::clock(a), crate::fmt::clock(minute));
    }

    #[test]
    fn reads_a_seeded_recording_with_its_hole() {
        let path = scratch("db-read");
        let t0 = 1_780_000_000_000u64;
        let t1 = t0 + 20 * 60_000;
        let evs = seed(&path, t0, t1, Some((t0 + 5 * 60_000, t0 + 9 * 60_000)));
        assert!(evs.iter().any(|e| e.kind == EventKind::ProcessAttached));
        let db = Db::open(&path).unwrap();
        assert_eq!(db.source, Some(DataSource::Mock));
        let devs = db.devices();
        assert_eq!(devs.len(), 3);
        let (a, b) = db.span().unwrap();
        assert!(a <= t0 + 10_000 && b >= t1 - 10_000);
        let (tier, rows) = db.rollups_auto(&devs[0].device_id, t0, t1, t1);
        assert_eq!(tier, Tier::TenSec);
        assert!(rows.len() > 60);
        let h = holes(&rows, tier, t0, t1);
        assert!(
            h.iter()
                .any(|&(x, y)| x <= t0 + 5 * 60_000 + 10_000 && y >= t0 + 9 * 60_000 - 10_000),
            "the skipped 4 minutes must be a hole: {h:?}"
        );
        assert!(
            throttle_observable(&rows),
            "the mock NVIDIA board observes throttling"
        );
        let util = pts(&rows, tier, |r| r.util_avg.map(f64::from));
        assert!(util.iter().all(|p| p.v.is_some()));
        // A missing file is never created.
        assert!(Db::open(&path.with_file_name("nope.db")).is_err());
        assert!(!path.with_file_name("nope.db").exists());
    }

    #[test]
    fn tier_choice_and_run_splitting() {
        let now = 10 * 86_400_000;
        assert_eq!(pick_tier(now - 3_600_000, now, now), Tier::TenSec);
        assert_eq!(pick_tier(now - 86_400_000, now, now), Tier::OneMin);
        assert_eq!(
            pick_tier(now - 4 * 86_400_000, now - 4 * 86_400_000 + 600_000, now),
            Tier::OneMin
        );
        let r = |t: u64, name: &str| ProcessRollup {
            device_id: DeviceId("d".into()),
            bucket_ms: t,
            pid: 1,
            name: name.into(),
            kind: Default::default(),
            mem_max: None,
            util_avg: None,
            cpu_avg: None,
            container: None,
            cmdline: None,
        };
        let runs = split_runs(vec![
            r(0, "a"),
            r(10_000, "a"),
            r(20_000, "b"),
            r(RUN_SPLIT_MS + 30_001, "b"),
        ]);
        assert_eq!(runs.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 1, 1]);
    }
}
