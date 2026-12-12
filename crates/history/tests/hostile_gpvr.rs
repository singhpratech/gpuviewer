//! A `.gpvr` is made to be shared, so the read path has to survive a file someone else
//! wrote. This is a seeded mutation suite over that path: it records a small but complete
//! history through the real `Recorder`, then rewrites random cells of the resulting
//! SQLite file with hostile values — negative, huge, non-finite, the wrong storage class,
//! dropped tables — and drives every public read the UIs use (`report`, `view`, GUI
//! replay/timeline all sit on these). Two properties must hold for every mutant:
//!
//! 1. no read panics (the pre-fix code panicked on a negative `bucket_ms` in the replay
//!    clamp and rendered `-1` memory as 17179869184.0 GiB);
//! 2. every value a read RETURNS is plausible — an implausible cell comes back `None`
//!    (rendered "—"), never as a fabricated number.
//!
//! Deterministic: a fixed xorshift seed per case, so a failure names a reproducible case.

use std::path::{Path, PathBuf};

use gpuviewer_core::{
    Confidence, DeviceId, DynamicSample, Event, EventKind, ProcessKind, ProcessSample, Severity,
    ThrottleReasons, Vendor,
};
use gpuviewer_history::{Recorder, SqliteStore, Tier};

const T0: u64 = 1_780_000_000_000;
/// The plausibility bounds the decoders promise (mirrors `decode.rs`).
const MAX_TS_MS: u64 = 253_402_300_799_999;
const MAX_MEM: u64 = 1 << 50;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[(self.next() % xs.len() as u64) as usize]
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gpv-hostile-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("h.gpvr")
}

fn seed(path: &Path, dev: &DeviceId) {
    let (store, _) = SqliteStore::open(path).unwrap();
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(dev, "Hostile GPU", Vendor::Nvidia, Some(24 << 30))
        .unwrap();
    for i in 0..40u64 {
        let s = DynamicSample {
            ts_ms: T0 + i * 5_000,
            util_pct: Some((i * 7 % 100) as f32),
            mem_used_bytes: Some((4 << 30) + i * (1 << 20)),
            power_mw: Some(150_000),
            temp_c: Some(65.0),
            fan_pct: Some(40.0),
            sm_clock_mhz: Some(1_800),
            throttle: Some(ThrottleReasons {
                thermal: i % 5 == 0,
                ..Default::default()
            }),
            ..Default::default()
        };
        let p = ProcessSample {
            pid: 4242,
            name: "train".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(2 << 30),
            util_pct: Some(50.0),
            cpu_pct: Some(120.0),
            container: None,
            cmdline: Some("python train.py".into()),
            user: None,
            start_ms: None,
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        };
        rec.observe(dev, &s, &[p]);
    }
    // Enough events, of both tiers, that a mutation aimed at "row k" of the events table
    // usually lands (one event made the events mutations almost always miss).
    let kinds = [
        (
            EventKind::ThrottleStart,
            Severity::Warning,
            Confidence::Fact,
        ),
        (EventKind::ProcessAttached, Severity::Info, Confidence::Fact),
        (
            EventKind::VramPressure,
            Severity::Warning,
            Confidence::Likely,
        ),
        (EventKind::IdleGap, Severity::Info, Confidence::Likely),
        (EventKind::ThrottleEnd, Severity::Info, Confidence::Fact),
        (EventKind::ProcessExited, Severity::Info, Confidence::Fact),
        (
            EventKind::HangSuspected,
            Severity::Critical,
            Confidence::Likely,
        ),
        (
            EventKind::RecordingStopped,
            Severity::Info,
            Confidence::Fact,
        ),
    ];
    let events: Vec<Event> = kinds
        .iter()
        .enumerate()
        .map(|(i, &(kind, severity, confidence))| Event {
            ts_ms: T0 + 10_000 + i as u64 * 20_000,
            device: dev.clone(),
            kind,
            severity,
            confidence,
            title: format!("event {i}"),
            evidence: "raw evidence".into(),
        })
        .collect();
    rec.record_events(&events);
    rec.flush();
    drop(rec);
    // The meta keys an exported `.gpvr` carries beside the recorder's own stamps.
    let c = rusqlite::Connection::open(path).unwrap();
    c.execute_batch(&format!(
        "INSERT OR REPLACE INTO meta(key, value) VALUES \
           ('export_from_ms', '{T0}'), ('export_to_ms', '{}')",
        T0 + 200_000
    ))
    .unwrap();
}

const SAMPLE_COLS: &[&str] = &[
    "device_id",
    "bucket_ms",
    "n",
    "util_min",
    "util_avg",
    "util_max",
    "mem_avg",
    "mem_max",
    "power_avg_mw",
    "power_max_mw",
    "temp_avg_c",
    "temp_max_c",
    "fan_max_pct",
    "sm_clock_min",
    "sm_clock_avg",
    "sm_clock_max",
    "throttle_n",
    "throttle_thermal_n",
    "throttle_power_n",
    "throttle_hw_n",
    "throttle_observed_n",
];
const PROC_COLS: &[&str] = &[
    "device_id",
    "bucket_ms",
    "pid",
    "name",
    "kind",
    "mem_max",
    "util_avg",
    "cpu_avg",
    "container",
    "cmdline",
];
const EVENT_COLS: &[&str] = &[
    "ts_ms",
    "device_id",
    "kind",
    "severity",
    "confidence",
    "title",
    "evidence",
];
const DEVICE_COLS: &[&str] = &["device_id", "name", "vendor", "mem_total_bytes"];
const META_COLS: &[&str] = &["key", "value"];
/// Every key the readers look up, so a mutation can plant one that was never written.
const META_KEYS: &[&str] = &[
    "schema_version",
    "data_source",
    "created_ms",
    "export_from_ms",
    "export_to_ms",
];

/// SQL literals a hostile writer can put in any cell. `9e999` is +inf in SQLite.
const HOSTILE: &[&str] = &[
    "-1",
    "-5000",
    "-9223372036854775808",
    "9223372036854775807",
    "4294967296",
    "1e30",
    "9e999",
    "-9e999",
    "-0.5",
    "0.5",
    "'abc'",
    "''",
    "x'00ff'",
    "NULL",
    "1e15",
    "253402300800000",
    // Text-column hostiles: unknown enum strings, a neighbour's enum token, invalid
    // UTF-8 stored as TEXT, an embedded NUL, a 100 000-character string.
    "'bogus_kind'",
    "'Fact'",
    "'likely'",
    "'critical'",
    "'mock'",
    "'real'",
    "'999'",
    "CAST(x'fffe41' AS TEXT)",
    "'a' || char(0) || 'b'",
    "hex(zeroblob(50000))",
];

fn mutate(path: &Path, rng: &mut Rng, edits: usize) {
    let c = rusqlite::Connection::open(path).unwrap();
    for _ in 0..edits {
        let roll = rng.next() % 100;
        if roll < 3 {
            let t = rng.pick(&[
                "samples_10s",
                "samples_1m",
                "processes_10s",
                "events",
                "devices",
                "meta",
            ]);
            let _ = c.execute_batch(&format!("DROP TABLE IF EXISTS {t}"));
            continue;
        }
        if roll < 10 {
            // Plant (or overwrite) a meta key with a hostile value: UPDATE alone can only
            // touch the keys this file happens to carry.
            let key = rng.pick(META_KEYS);
            let val = rng.pick(HOSTILE);
            let _ = c.execute(
                &format!("INSERT OR REPLACE INTO meta(key, value) VALUES ('{key}', {val})"),
                [],
            );
            continue;
        }
        if roll < 12 {
            // The schema stamp itself (`PRAGMA user_version`): negative, newer, absurd.
            let v = rng.pick(&["-1", "0", "1", "3", "4", "5", "2147483647"]);
            let _ = c.execute_batch(&format!("PRAGMA user_version = {v}"));
            continue;
        }
        let (table, cols) = *rng.pick(&[
            ("samples_10s", SAMPLE_COLS),
            ("samples_1m", SAMPLE_COLS),
            ("processes_10s", PROC_COLS),
            ("events", EVENT_COLS),
            ("events", EVENT_COLS),
            ("devices", DEVICE_COLS),
            ("meta", META_COLS),
        ]);
        let col = rng.pick(cols);
        let val = rng.pick(HOSTILE);
        // One row (rowid order) or every row.
        let sql = if rng.next().is_multiple_of(4) {
            format!("UPDATE {table} SET {col} = {val}")
        } else {
            let k = rng.next() % 8;
            format!(
                "UPDATE {table} SET {col} = {val} WHERE rowid = \
                 (SELECT rowid FROM {table} LIMIT 1 OFFSET {k})"
            )
        };
        // Constraint failures (NOT NULL, UNIQUE) are fine — that mutant just did not land.
        let _ = c.execute(&sql, []);
    }
}

fn check_f32(v: Option<f32>, lo: f32, hi: f32, what: &str, case: u64) {
    if let Some(v) = v {
        assert!(
            v.is_finite() && (lo..=hi).contains(&v),
            "case {case}: {what} = {v} escaped the read path"
        );
    }
}

/// Drive every read the UIs use and assert the returned values are plausible.
fn read_everything(path: &Path, dev: &DeviceId, case: u64) {
    let Ok(store) = SqliteStore::open_readonly(path) else {
        return;
    };
    let early = store.earliest_bucket_ms().ok().flatten();
    let late = store.latest_bucket_ms().ok().flatten();
    if let (Some(a), Some(b)) = (early, late) {
        assert!(a <= b, "case {case}: earliest {a} after latest {b}");
        assert!(b <= MAX_TS_MS, "case {case}: latest {b} beyond any clock");
    }
    if let Some(e) = store.latest_event_ms(None).ok().flatten() {
        assert!(e <= MAX_TS_MS, "case {case}: event ts {e}");
    }
    for d in store.devices().unwrap_or_default() {
        assert!(
            d.mem_total_bytes.is_none_or(|m| m <= MAX_MEM),
            "case {case}"
        );
    }
    let mut ids = vec![dev.clone()];
    ids.extend(
        store
            .devices()
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.device_id),
    );
    for id in &ids {
        for tier in [Tier::TenSec, Tier::OneMin] {
            for r in store
                .samples_between(id, 0, u64::MAX, tier)
                .unwrap_or_default()
            {
                assert!(
                    r.bucket_ms <= MAX_TS_MS,
                    "case {case}: bucket {}",
                    r.bucket_ms
                );
                for (v, w) in [(r.util_min, "util_min"), (r.util_avg, "util_avg")] {
                    check_f32(v, 0.0, 101.0, w, case);
                }
                check_f32(r.util_max, 0.0, 101.0, "util_max", case);
                check_f32(r.temp_avg_c, -100.0, 250.0, "temp_avg", case);
                check_f32(r.temp_max_c, -100.0, 250.0, "temp_max", case);
                check_f32(r.fan_max_pct, 0.0, 255.0, "fan", case);
                assert!(r.mem_avg.is_none_or(|m| m <= MAX_MEM), "case {case}");
                assert!(r.mem_max.is_none_or(|m| m <= MAX_MEM), "case {case}");
                assert!(
                    r.power_avg_mw.is_none_or(|p| p <= 100_000_000),
                    "case {case}"
                );
                assert!(r.sm_clock_max.is_none_or(|c| c <= 100_000), "case {case}");
            }
        }
        let from = early.unwrap_or(T0);
        let to = late.unwrap_or(T0 + 300_000);
        let mut at = from;
        while at <= to {
            for p in store.processes_at(id, at).unwrap_or_default() {
                assert!(p.mem_max.is_none_or(|m| m <= MAX_MEM), "case {case}");
                check_f32(p.util_avg, 0.0, 101.0, "proc util", case);
                check_f32(p.cpu_avg, 0.0, 409_600.0, "proc cpu", case);
                let _ = store.process_buckets(id, p.pid, from, to);
                let _ = store.coresident_pids(id, p.pid, from, to);
            }
            at = at.saturating_add(10_000);
            if at - from > 600_000 {
                break;
            }
        }
    }
    // meta: a hostile cell reads as "unknown", never as an error that refuses the file
    // (and never as a guessed flavor).
    // (A file with no meta table at all may error: that is a missing table, not a cell.)
    if store_row_count(path, "meta").is_some() {
        assert!(
            store.data_source().is_ok(),
            "case {case}: a hostile meta.data_source made the read fail: {:?}",
            store.data_source()
        );
    }
    let _ = store.schema_version();
    // events: every returned row decoded whole, in time order; a row with an unknown
    // kind/severity/confidence or an unusable key is skipped, never defaulted.
    let events = store.events_between(0, u64::MAX).unwrap_or_default();
    for w in events.windows(2) {
        assert!(w[0].ts_ms <= w[1].ts_ms, "case {case}: events out of order");
    }
    for e in &events {
        assert!(e.ts_ms <= MAX_TS_MS, "case {case}: event ts {}", e.ts_ms);
    }
    if let Some(n) = store_row_count(path, "events") {
        assert!(
            events.len() <= n,
            "case {case}: more events read than stored"
        );
    }
    // Export reads through the same path and must not panic either.
    let out = path.with_extension("out.gpvr");
    let _ = store.export_to(&out, 0, u64::MAX, false);
    let _ = std::fs::remove_file(&out);
}

fn store_row_count(path: &Path, table: &str) -> Option<usize> {
    let c = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()?;
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
        r.get::<_, i64>(0)
    })
    .ok()
    .and_then(|n| usize::try_from(n).ok())
}

#[test]
fn seeded_mutations_never_panic_or_fabricate() {
    let dev = DeviceId("0000:01:00.0".into());
    let base = scratch("base");
    seed(&base, &dev);
    for case in 0..320u64 {
        let path = scratch(&format!("c{case}"));
        std::fs::copy(&base, &path).unwrap();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (case + 1).wrapping_mul(0x2545_F491_4F6C_DD1D));
        mutate(&path, &mut rng, 1 + (case as usize % 12));
        read_everything(&path, &dev, case);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
    let _ = std::fs::remove_dir_all(base.parent().unwrap());
}

/// The exact crash a grader found: one negative `bucket_ms` made the earliest bucket wrap
/// to ~1.8e19 ms, past the latest, and `u64::clamp(min > max)` aborted `gpuviewer view`.
#[test]
fn negative_bucket_is_ignored_not_wrapped() {
    let dev = DeviceId("0000:01:00.0".into());
    let path = scratch("neg");
    seed(&path, &dev);
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute(
        "UPDATE samples_10s SET bucket_ms = -5000 WHERE rowid = \
         (SELECT MIN(rowid) FROM samples_10s)",
        [],
    )
    .unwrap();
    c.execute("UPDATE samples_1m SET bucket_ms = -60000 - rowid", [])
        .unwrap();
    drop(c);
    let store = SqliteStore::open_readonly(&path).unwrap();
    let (a, b) = (
        store.earliest_bucket_ms().unwrap().unwrap(),
        store.latest_bucket_ms().unwrap().unwrap(),
    );
    assert!(a >= T0 && a <= b, "earliest {a} latest {b}");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Hostile metric cells read back as `None`, never as a wrapped or infinite number.
#[test]
fn hostile_metric_cells_read_as_unknown() {
    let dev = DeviceId("0000:01:00.0".into());
    let path = scratch("vals");
    seed(&path, &dev);
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "UPDATE samples_10s SET mem_max = -1, mem_avg = 9223372036854775807, \
           util_avg = 9e999, util_max = 'abc', temp_max_c = -9e999, power_avg_mw = -3, \
           throttle_n = -1;
         UPDATE processes_10s SET mem_max = -1, util_avg = 9e999, cpu_avg = -2;
         UPDATE devices SET mem_total_bytes = -1;",
    )
    .unwrap();
    drop(c);
    let store = SqliteStore::open_readonly(&path).unwrap();
    let rows = store
        .samples_between(&dev, 0, u64::MAX, Tier::TenSec)
        .unwrap();
    assert!(!rows.is_empty());
    for r in &rows {
        assert_eq!(r.mem_max, None);
        assert_eq!(r.mem_avg, None);
        assert_eq!(r.util_avg, None);
        assert_eq!(r.util_max, None);
        assert_eq!(r.temp_max_c, None);
        assert_eq!(r.power_avg_mw, None);
        // One unreadable tally poisons the set: reads as "throttle not observed".
        assert_eq!((r.throttle_n, r.throttle_observed_n), (0, 0));
    }
    let b = rows[0].bucket_ms;
    for p in store.processes_at(&dev, b).unwrap() {
        assert_eq!((p.mem_max, p.util_avg, p.cpu_avg), (None, None, None));
    }
    assert_eq!(store.devices().unwrap()[0].mem_total_bytes, None);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A meta cell of the wrong storage class (an INTEGER or BLOB where the stamp's TEXT
/// belongs) is an unrecognized token: `data_source` documents `None` for that, and it
/// used to be an `Err` (rusqlite's InvalidColumnType) instead.
#[test]
fn hostile_meta_value_reads_as_unknown() {
    let dev = DeviceId("0000:01:00.0".into());
    let path = scratch("meta");
    seed(&path, &dev);
    for val in [
        "42",
        "x'00ff'",
        "9e999",
        "'bogus'",
        "NULL",
        "CAST(x'fffe' AS TEXT)",
    ] {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute(
            &format!("INSERT OR REPLACE INTO meta(key, value) VALUES ('data_source', {val})"),
            [],
        )
        .unwrap();
        drop(c);
        let store = SqliteStore::open_readonly(&path).unwrap();
        assert_eq!(
            store.data_source().unwrap(),
            None,
            "meta.data_source = {val}"
        );
        // ...and the rest of the file still reads.
        assert!(!store.events_between(0, u64::MAX).unwrap().is_empty());
    }
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
