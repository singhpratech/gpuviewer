use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// A unique, non-existent scratch db path (same convention as the store tests in
/// lib.rs: pid + counter under the temp dir); removed — with WAL/SHM/lock/corrupt
/// siblings — by Drop so a failing test still tidies up.
/// Security: a recording and everything around it is owner-only on Unix — the data
/// dir 0700, the db, `-wal`, `-shm`, lock and holder sidecars, and an export 0600 —
/// and a pre-existing world-readable db is tightened on the next write open.
#[cfg(unix)]
#[test]
fn recording_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let root = std::env::temp_dir().join(format!(
        "gpv-perm-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let dir = root.join("data");
    let db = dir.join("history.db");
    {
        let (store, _) = SqliteStore::open(&db).unwrap();
        store
            .register_device(&DeviceId("d".into()), "GPU", Vendor::Nvidia, None)
            .unwrap();
        assert_eq!(mode(&dir), 0o700, "data dir");
        for ext in ["", "-wal", "-shm", ".lock"] {
            let mut p = db.as_os_str().to_os_string();
            p.push(ext);
            let p = PathBuf::from(p);
            if p.exists() {
                assert_eq!(mode(&p), 0o600, "{}", p.display());
            } else {
                assert!(ext == "-wal" || ext == "-shm", "{} missing", p.display());
            }
        }
        assert_eq!(mode(&holder_path_for(&db)), 0o600, "holder note");
        let out = root.join("x.gpvr");
        store.export_to(&out, 0, u64::MAX, false).unwrap();
        assert_eq!(mode(&out), 0o600, "export");
    }
    // An older build's 0644 db is tightened on the next write open.
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(mode(&db), 0o600, "existing db tightened");
    let _ = std::fs::remove_dir_all(&root);
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("gpuviewer-store-test-{}-{}.db", std::process::id(), n);
        Scratch {
            path: std::env::temp_dir().join(name),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        for ext in ["-wal", "-shm", ".lock"] {
            let mut p = self.path.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
        if let (Some(dir), Some(stem)) = (
            self.path.parent(),
            self.path.file_name().and_then(|s| s.to_str()),
        ) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    if let Some(n) = e.file_name().to_str() {
                        if n.starts_with(&format!("{stem}.corrupt-")) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
            }
        }
    }
}

/// Stamp the database with a `user_version` exactly as a newer gpuviewer would leave
/// it, via a raw connection (no store code paths). Closing the connection checkpoints
/// the WAL, so the stamp lands in the main file before any snapshot is taken.
fn bump_user_version(path: &Path, v: u32) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "user_version", v).unwrap();
}

/// Read `user_version` without store code, read-only.
fn raw_user_version(path: &Path) -> i64 {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// Forward-schema honesty (audit G9/P1-14): a database whose `user_version` is
/// A v2 database (no `throttle_observed_n`) must migrate in place on open, keep every
/// existing row, and read those rows back as observability-UNKNOWN — not as an
/// observed all-clear, which is exactly the claim the column exists to stop a reader
/// making.
///
/// The v2 file is produced by building a real database and DROPPING the column, so
/// everything else about it is genuinely this build's schema and the test isolates
/// the migration instead of also testing a hand-copied CREATE TABLE.
#[test]
fn v2_database_migrates_and_old_rows_read_as_unknown() {
    let scratch = Scratch::new();
    let dev = DeviceId("gpu0".into());

    {
        let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .insert_sample_rollups(
                Tier::TenSec,
                &[SampleRollup {
                    device_id: dev.clone(),
                    bucket_ms: 10_000,
                    n: 5,
                    util_min: Some(42.0),
                    util_avg: Some(42.0),
                    util_max: Some(42.0),
                    mem_avg: None,
                    mem_max: None,
                    power_avg_mw: None,
                    power_max_mw: None,
                    temp_avg_c: None,
                    temp_max_c: None,
                    fan_max_pct: None,
                    sm_clock_min: None,
                    sm_clock_avg: None,
                    sm_clock_max: None,
                    throttle_n: 0,
                    // Written as OBSERVED; the DROP below is what makes it a v2 row,
                    // so the assertion proves the migration's default, not this value.
                    throttle_observed_n: 5,
                    extra: Default::default(),
                    throttle_thermal_n: 0,
                    throttle_power_n: 0,
                    throttle_hw_n: 0,
                }],
            )
            .unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&scratch.path).unwrap();
        for table in ["samples_10s", "samples_1m"] {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} DROP COLUMN throttle_observed_n"
            ))
            .unwrap();
        }
        conn.pragma_update(None, "user_version", 2u32).unwrap();
    }

    let (store, was_reset) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    assert!(
        !was_reset,
        "a v2 file is old, not corrupt — it must not be quarantined"
    );
    let rows = store
        .samples_between(&dev, 0, 1_000_000, Tier::TenSec)
        .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the pre-existing row must survive the migration"
    );
    assert_eq!(
        rows[0].throttle_observed_n, 0,
        "a v2 row never recorded observability, so it reads as unknown — NOT as an \
             observed all-clear"
    );

    // Idempotent: reopening neither re-runs the ALTER nor loses anything.
    drop(store);
    let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    assert_eq!(
        store
            .samples_between(&dev, 0, 1_000_000, Tier::TenSec)
            .unwrap()
            .len(),
        1
    );
}

/// One bucket carrying every v5 maximum (and util, so the row is plainly real).
fn v5_row(dev: &DeviceId, bucket_ms: u64, scale: u64) -> SampleRollup {
    SampleRollup {
        device_id: dev.clone(),
        bucket_ms,
        n: 2,
        util_min: Some(10.0),
        util_avg: Some(10.0),
        util_max: Some(10.0),
        mem_avg: None,
        mem_max: None,
        power_avg_mw: None,
        power_max_mw: None,
        temp_avg_c: None,
        temp_max_c: None,
        fan_max_pct: None,
        sm_clock_min: None,
        sm_clock_avg: None,
        sm_clock_max: None,
        throttle_n: 0,
        throttle_thermal_n: 0,
        throttle_power_n: 0,
        throttle_hw_n: 0,
        throttle_observed_n: 2,
        extra: SampleExtras {
            ecc_uncorr_max: Some(scale),
            ecc_corr_max: Some(2 * scale),
            retired_pages_max: Some(3 * scale),
            remapped_rows_max: Some(4 * scale),
            bar1_used_max: Some((5 * scale) << 20),
            gtt_used_max: Some((6 * scale) << 20),
        },
    }
}

/// Schema v5: the vendor maxima round-trip, and a second write of the same bucket
/// (a restart inside it) MERGES them by max — a cumulative ECC counter must never
/// read lower after a merge than either session saw.
#[test]
fn v5_vendor_maxima_round_trip_and_merge_by_max() {
    let scratch = Scratch::new();
    let dev = DeviceId("gpu0".into());
    let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    store
        .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 3)])
        .unwrap();
    let mut lower = v5_row(&dev, 10_000, 1);
    lower.extra.bar1_used_max = None;
    store.insert_sample_rollups(Tier::TenSec, &[lower]).unwrap();
    let rows = store
        .samples_between(&dev, 0, 100_000, Tier::TenSec)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].n, 4, "the two writes merged");
    assert_eq!(
        rows[0].extra,
        v5_row(&dev, 0, 3).extra,
        "max wins, NULL never erases"
    );
}

/// A v4 database (no v5 columns) migrates in place on a write open: rows survive and
/// read the new maxima as "not recorded" (None) — never as zero errors. Read-only, the
/// same file replays and EXPORTS without migrating (the columns stay absent in it),
/// and the export reads back with the maxima unknown.
#[test]
fn v4_database_migrates_and_replays_read_only_without_v5_columns() {
    let scratch = Scratch::new();
    let dev = DeviceId("gpu0".into());
    {
        let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 7)])
            .unwrap();
        store
            .insert_sample_rollups(Tier::OneMin, &[v5_row(&dev, 0, 7)])
            .unwrap();
    }
    let drop_v5 = || {
        let conn = rusqlite::Connection::open(&scratch.path).unwrap();
        for table in ["samples_10s", "samples_1m"] {
            for c in V5_SAMPLE_COLS {
                conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {c}"))
                    .unwrap();
            }
        }
        conn.pragma_update(None, "user_version", 4u32).unwrap();
    };
    drop_v5();
    // Read-only first: no migration may run, and the query must not fail.
    {
        let ro = SqliteStore::open_readonly(&scratch.path).unwrap();
        let rows = ro.samples_between(&dev, 0, 100_000, Tier::TenSec).unwrap();
        assert_eq!(rows.len(), 1, "a v4 recording still replays");
        assert_eq!(rows[0].util_avg, Some(10.0));
        assert_eq!(
            rows[0].extra,
            SampleExtras::default(),
            "not recorded = None"
        );
        let out = scratch.path.with_extension("v4.gpvr");
        let _ = std::fs::remove_file(&out);
        let counts = ro.export_to(&out, 0, 100_000, false).unwrap();
        assert_eq!((counts.samples_10s, counts.samples_1m), (1, 1));
        let gpvr = SqliteStore::open_readonly(&out).unwrap();
        let rows = gpvr
            .samples_between(&dev, 0, 100_000, Tier::TenSec)
            .unwrap();
        assert_eq!(rows[0].extra, SampleExtras::default());
        drop(gpvr);
        let _ = std::fs::remove_file(&out);
    }
    assert!(
        !has_column(
            &rusqlite::Connection::open(&scratch.path).unwrap(),
            "main",
            "samples_10s",
            V5_SAMPLE_COLS[0]
        ),
        "a read-only open never migrates"
    );
    // A write open migrates: the old row survives with unknown maxima, new rows
    // carry them, and the file is stamped v5.
    let (mut store, was_reset) =
        SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    assert!(!was_reset, "a v4 file is old, not corrupt");
    store
        .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 20_000, 1)])
        .unwrap();
    let rows = store
        .samples_between(&dev, 0, 100_000, Tier::TenSec)
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].extra, SampleExtras::default());
    assert_eq!(rows[1].extra, v5_row(&dev, 0, 1).extra);
    let v: u32 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 5);
}

/// A hostile v5 cell (negative, past the bound, wrong type) reads as unknown, never
/// as a wrapped count — the decode rules for every other metric apply here too.
#[test]
fn hostile_v5_cells_read_as_unknown() {
    let scratch = Scratch::new();
    let dev = DeviceId("gpu0".into());
    let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    store
        .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 1)])
        .unwrap();
    store
        .conn
        .execute_batch(
            "UPDATE samples_10s SET ecc_uncorr_max = -1, ecc_corr_max = 9.2e18, \
                 retired_pages_max = 'many', bar1_used_max = 1e300",
        )
        .unwrap();
    let rows = store
        .samples_between(&dev, 0, 100_000, Tier::TenSec)
        .unwrap();
    let x = rows[0].extra;
    assert_eq!(
        (
            x.ecc_uncorr_max,
            x.ecc_corr_max,
            x.retired_pages_max,
            x.bar1_used_max
        ),
        (None, None, None, None)
    );
    assert_eq!(x.remapped_rows_max, Some(4), "the sound cells still read");
}

/// GREATER than this build's `SCHEMA_VERSION` — written by a newer gpuviewer — is
/// refused on every write open with the upgrade message, and the refusal is a
/// provable no-op on the file: byte-identical afterwards (marker row and the bumped
/// version included), no migration, no downgrade re-stamp, no quarantine sibling.
#[test]
fn future_schema_db_is_refused_with_file_untouched() {
    let scratch = Scratch::new();
    let future_version = SCHEMA_VERSION + 7;

    // A real recording with a marker row, closed cleanly, then stamped as a newer
    // gpuviewer would leave it.
    {
        let (store, was_reset) =
            SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        assert!(!was_reset);
        store
            .register_device(
                &DeviceId("gpu-marker".into()),
                "Marker GPU",
                Vendor::Nvidia,
                Some(8 << 30),
            )
            .unwrap();
    }
    bump_user_version(&scratch.path, future_version);
    let before = std::fs::read(&scratch.path).unwrap();

    // Both write opens refuse with SchemaTooNew, naming the file and both versions
    // and telling the user the database came from a newer gpuviewer.
    let err = SqliteStore::open(&scratch.path).unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::SchemaTooNew { db_version, supported, .. }
                if db_version == future_version && supported == SCHEMA_VERSION
        ),
        "a future-schema db must refuse with SchemaTooNew, got: {err}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("newer gpuviewer"),
        "the refusal must say the db came from a newer version: {msg}"
    );
    assert!(
        msg.contains(scratch.path.to_str().unwrap()),
        "the refusal must name the file: {msg}"
    );
    assert!(
        msg.contains(&format!("v{future_version}")) && msg.contains(&format!("v{SCHEMA_VERSION}")),
        "the refusal must name both versions: {msg}"
    );
    let err = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap_err();
    assert!(
        matches!(err, StoreError::SchemaTooNew { .. }),
        "the recording open must be refused identically, got: {err}"
    );

    // The refusals were no-ops on the file: byte-identical, still stamped with the
    // future version, marker still present.
    let after = std::fs::read(&scratch.path).unwrap();
    assert!(
        before == after,
        "a refused open must leave the database byte-identical"
    );
    assert_eq!(raw_user_version(&scratch.path), future_version as i64);

    // And no *.corrupt-* sibling: a merely-newer database must never reach the
    // corruption machinery and be quarantined.
    let dir = scratch.path.parent().unwrap();
    let stem = scratch.path.file_name().unwrap().to_str().unwrap();
    let quarantined = std::fs::read_dir(dir).unwrap().flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&format!("{stem}.corrupt-")))
    });
    assert!(
        !quarantined,
        "a future-schema database must never be quarantined as corrupt"
    );
}

/// Refuse-to-WRITE is the contract: the same future-schema file still opens
/// read-only, so `report`/`view`/replay of newer history keep working — a reader
/// never migrates, prunes, or stamps, so it cannot corrupt anything.
#[test]
fn future_schema_db_still_opens_readonly() {
    let scratch = Scratch::new();
    {
        let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .register_device(&DeviceId("gpu0".into()), "Kept GPU", Vendor::Amd, None)
            .unwrap();
    }
    bump_user_version(&scratch.path, SCHEMA_VERSION + 1);

    let reader = SqliteStore::open_readonly(&scratch.path).unwrap();
    let devs = reader.devices().unwrap();
    assert_eq!(devs.len(), 1, "newer history must still be viewable");
    assert_eq!(devs[0].name, "Kept GPU");
    assert_eq!(reader.data_source().unwrap(), Some(DataSource::Real));
}

/// The guard refuses strictly NEWER versions only: a file at exactly
/// `SCHEMA_VERSION` reopens for writing without friction — the boundary must not
/// be off by one, or every healthy reopen would brick.
#[test]
fn current_schema_version_reopens_for_writing() {
    let scratch = Scratch::new();
    {
        let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .register_device(
                &DeviceId("gpu0".into()),
                "Same-Version GPU",
                Vendor::Intel,
                None,
            )
            .unwrap();
    }
    assert_eq!(raw_user_version(&scratch.path), SCHEMA_VERSION as i64);

    let (store, was_reset) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    assert!(
        !was_reset,
        "a same-version reopen must not look like a reset"
    );
    assert_eq!(store.devices().unwrap().len(), 1);
}

/// The replay process-detail queries: one pid's buckets in order (other pids and
/// other devices excluded), and the count of DISTINCT other pids that shared a bucket
/// with it — a pid on the device only outside its buckets does not count.
#[test]
fn process_buckets_and_coresident_pids() {
    let scratch = Scratch::new();
    let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    let dev = DeviceId("gpu0".into());
    let other_dev = DeviceId("gpu1".into());
    let row = |device: &DeviceId, bucket_ms: u64, pid: u32| ProcessRollup {
        device_id: device.clone(),
        bucket_ms,
        pid,
        name: format!("p{pid}"),
        kind: ProcessKind::Compute,
        mem_max: Some(pid as u64),
        util_avg: None,
        cpu_avg: None,
        container: None,
        cmdline: Some("python train.py".into()),
    };
    store
        .insert_process_rollups(&[
            row(&dev, 10_000, 7),
            row(&dev, 20_000, 7),
            row(&dev, 30_000, 7),
            row(&dev, 20_000, 8),
            row(&dev, 30_000, 9),
            row(&dev, 30_000, 8),
            // Outside pid 7's buckets: must not count as a co-resident.
            row(&dev, 90_000, 10),
            // Another device's pid 7 must not leak in.
            row(&other_dev, 20_000, 7),
        ])
        .unwrap();
    let b = store.process_buckets(&dev, 7, 0, 100_000).unwrap();
    assert_eq!(
        b.iter().map(|r| r.bucket_ms).collect::<Vec<_>>(),
        vec![10_000, 20_000, 30_000]
    );
    assert_eq!(b[0].cmdline.as_deref(), Some("python train.py"));
    assert_eq!(store.coresident_pids(&dev, 7, 0, 100_000).unwrap(), 2);
    assert_eq!(store.coresident_pids(&dev, 7, 0, 15_000).unwrap(), 0);
    assert!(store
        .process_buckets(&dev, 7, 40_000, 100_000)
        .unwrap()
        .is_empty());
}

/// Grading cycle 5 (row 14): an older recording can hold a process NAME that is a
/// home-directory path (NVML cut argv[0] at 127 bytes just after a '/', and the whole
/// `/home/<user>/…/` was kept) and narrations quoting it, plus a `history_reset` naming
/// the db path. `export` must leave no user name in the shared file: names basenamed /
/// home-redacted, event titles and evidence too.
#[test]
fn export_leaves_no_home_directory_in_names_or_events() {
    let scratch = Scratch::new();
    let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    let dev = DeviceId("gpu0".into());
    let user = "Quxzy7user";
    let leaky = format!(
        "/home/{user}/Documents/gpuviewer/target/debug/build/gpuviewer-gui/cdbc841b1ffbaedc/"
    );
    let setproc = format!("train --cfg /home/{user}/c.yml --api-key=LEAK1");
    let row = |pid: u32, name: &str| ProcessRollup {
        device_id: dev.clone(),
        bucket_ms: 10_000,
        pid,
        name: name.into(),
        kind: ProcessKind::Compute,
        mem_max: Some(1),
        util_avg: None,
        cpu_avg: None,
        container: None,
        cmdline: None,
    };
    store
        .insert_process_rollups(&[row(1, &leaky), row(2, &setproc), row(3, "python3")])
        .unwrap();
    let event = |ts_ms: u64, kind: EventKind, title: String, evidence: String| Event {
        ts_ms,
        device: dev.clone(),
        kind,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title,
        evidence,
    };
    store
        .insert_events(&[
            event(
                10_000,
                EventKind::ProcessAttached,
                format!("{leaky} (pid 1) attached to GPU0, using 49 MiB"),
                "new compute client in process list".into(),
            ),
            event(
                10_000,
                EventKind::ProcessAttached,
                format!("{setproc} (pid 2) attached to GPU0"),
                "new compute client in process list".into(),
            ),
            event(
                20_000,
                EventKind::HistoryReset,
                "history was reset".into(),
                format!("quarantined /home/{user}/.local/share/gpuviewer/history.db"),
            ),
        ])
        .unwrap();
    for keep in [false, true] {
        let out = scratch.path.with_extension(format!("home-{keep}.gpvr"));
        let _ = std::fs::remove_file(&out);
        store.export_to(&out, 0, 100_000, keep).unwrap();
        let gpvr = SqliteStore::open_readonly(&out).unwrap();
        let name = |pid| {
            gpvr.process_buckets(&dev, pid, 0, 100_000).unwrap()[0]
                .name
                .clone()
        };
        assert_eq!(name(1), "cdbc841b1ffbaedc");
        assert_eq!(name(2), "train --cfg /home/***/c.yml --api-key=***");
        assert_eq!(name(3), "python3");
        let events = gpvr.events_between(0, 100_000).unwrap();
        assert_eq!(events.len(), 3);
        let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
        assert!(
            titles.contains(&"cdbc841b1ffbaedc (pid 1) attached to GPU0, using 49 MiB"),
            "{titles:?}"
        );
        assert!(
            titles.contains(&"train --cfg /home/***/c.yml --api-key=*** (pid 2) attached to GPU0"),
            "{titles:?}"
        );
        for e in &events {
            for text in [&e.title, &e.evidence] {
                assert!(!text.contains(user) && !text.contains("LEAK"), "{text:?}");
            }
        }
        drop(gpvr);
        let _ = std::fs::remove_file(&out);
    }
    // The recording itself is never rewritten by an export.
    let src = store.events_between(0, 100_000).unwrap();
    assert!(src.iter().any(|e| e.title.contains(user)));
}

/// Cycle-2 grading: a recording made before capture redacted process names can hold a
/// setproctitle name that is a whole command line; `export` (with or without
/// `--keep-cmdline`) re-redacts every copied name so the shared file stays clean.
#[test]
fn export_redacts_legacy_process_names() {
    let scratch = Scratch::new();
    let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
    let dev = DeviceId("gpu0".into());
    let row = |pid: u32, name: &str| ProcessRollup {
        device_id: dev.clone(),
        bucket_ms: 10_000,
        pid,
        name: name.into(),
        kind: ProcessKind::Compute,
        mem_max: Some(1),
        util_avg: None,
        cpu_avg: None,
        container: None,
        cmdline: None,
    };
    store
        .insert_process_rollups(&[
            row(
                1,
                "train --api-key=LEAK1 hf_LEAK2abcdefghijklmnopqrstuvwxyz",
            ),
            row(2, "Web Content"),
        ])
        .unwrap();
    for keep in [false, true] {
        let out = scratch.path.with_extension(format!("names-{keep}.gpvr"));
        let _ = std::fs::remove_file(&out);
        store.export_to(&out, 0, 100_000, keep).unwrap();
        let gpvr = SqliteStore::open_readonly(&out).unwrap();
        let mut names: Vec<String> = [1, 2]
            .iter()
            .map(|&pid| {
                gpvr.process_buckets(&dev, pid, 0, 100_000).unwrap()[0]
                    .name
                    .clone()
            })
            .collect();
        names.sort();
        assert_eq!(names, ["Web Content", "train --api-key=*** hf_***"]);
        drop(gpvr);
        let _ = std::fs::remove_file(&out);
    }
}
