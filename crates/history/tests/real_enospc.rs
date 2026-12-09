//! A REAL full disk, not a simulated error: the recorder writes into a tiny tmpfs until
//! the kernel returns ENOSPC, must narrate it (`Degraded`) without panicking or killing
//! collection, must narrate recovery (`Recovered`) once space returns, and must leave a
//! database that still opens and passes `quick_check`.
//!
//! Needs a dedicated small filesystem, so it is `#[ignore]`d and keyed on an env var:
//!
//! ```sh
//! sudo mount -t tmpfs -o size=4m tmpfs /mnt/gpv-full && sudo chown "$USER" /mnt/gpv-full
//! GPV_ENOSPC_DIR=/mnt/gpv-full cargo test -p gpuviewer-history --test real_enospc -- --ignored
//! ```
//!
//! (CI's Linux leg does exactly this. Without root: `unshare -rm sh -c 'mount -t tmpfs -o
//! size=4m tmpfs "$D" && GPV_ENOSPC_DIR="$D" cargo test …'`.)

use gpuviewer_core::{DeviceId, DynamicSample, ProcessKind, ProcessSample, Vendor};
use gpuviewer_history::{Recorder, SqliteStore, Tier, WriteTransition};
use std::io::Write as _;

const T0: u64 = 1_780_000_000_000;

fn procs(n: usize) -> Vec<ProcessSample> {
    (0..n)
        .map(|k| ProcessSample {
            pid: 1_000 + k as u32,
            name: "python".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(1 << 30),
            util_pct: Some(50.0),
            cmdline: Some(format!("python train.py --run {k} {}", "x".repeat(180))),
            ..Default::default()
        })
        .collect()
}

#[test]
#[ignore = "needs GPV_ENOSPC_DIR on a small dedicated filesystem"]
fn a_real_full_disk_degrades_then_recovers_without_losing_the_file() {
    let Ok(dir) = std::env::var("GPV_ENOSPC_DIR") else {
        panic!("set GPV_ENOSPC_DIR to a directory on a small tmpfs (see the module doc)");
    };
    let dir = std::path::PathBuf::from(dir);
    let db = dir.join("history.db");
    let (store, _) = SqliteStore::open(&db).expect("open on the empty tmpfs");
    let mut rec = Recorder::new(store);
    let id = DeviceId("0000:01:00.0".into());
    rec.store_mut()
        .register_device(&id, "Test GPU", Vendor::Nvidia, Some(24 << 30))
        .unwrap();

    // Fill the filesystem to the last byte with a filler file.
    let filler = dir.join("filler");
    {
        let mut f = std::fs::File::create(&filler).unwrap();
        let chunk = vec![0xA5u8; 16 * 1024];
        while f.write_all(&chunk).is_ok() {}
        let one = [0u8; 1];
        while f.write_all(&one).is_ok() {}
        let _ = f.sync_all();
    }

    let plist = procs(40);
    let mut ts = T0;
    let step = |rec: &mut Recorder, ts: &mut u64| {
        let s = DynamicSample {
            ts_ms: *ts,
            util_pct: Some(90.0),
            mem_used_bytes: Some(20 << 30),
            ..Default::default()
        };
        rec.observe(&id, &s, &plist);
        *ts += 10_000;
    };

    let mut degraded = None;
    for _ in 0..2_000 {
        step(&mut rec, &mut ts);
        if let Some(WriteTransition::Degraded { error }) = rec.take_write_transition() {
            degraded = Some(error);
            break;
        }
    }
    let error = degraded.expect("a full disk must surface as a Degraded transition");
    assert!(
        error.to_lowercase().contains("full") || error.contains("disk"),
        "the error names the cause: {error}"
    );
    assert!(rec.is_degraded());
    // Collection carries on while the disk stays full: more frames, no panic.
    for _ in 0..50 {
        step(&mut rec, &mut ts);
    }

    // Space returns: the next successful write is narrated as a recovery.
    std::fs::remove_file(&filler).unwrap();
    let mut recovered = None;
    for _ in 0..200 {
        step(&mut rec, &mut ts);
        while let Some(t) = rec.take_write_transition() {
            if let WriteTransition::Recovered { lost } = t {
                recovered = Some(lost);
            }
        }
        if recovered.is_some() {
            break;
        }
    }
    let lost = recovered.expect("recovery is narrated once writes succeed again");
    assert!(
        lost > 0,
        "the outage's dropped writes are counted, not hidden"
    );
    rec.flush();
    drop(rec);

    // The file survived the outage intact and holds rows from both sides of it.
    let c = rusqlite::Connection::open(&db).unwrap();
    let qc: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
    assert_eq!(qc, "ok");
    drop(c);
    let ro = SqliteStore::open_readonly(&db).unwrap();
    let rows = ro.samples_between(&id, T0, ts, Tier::TenSec).unwrap();
    assert!(
        !rows.is_empty(),
        "rows written before and after the outage replay"
    );
    assert!(
        rows.last().unwrap().bucket_ms > T0 + 50 * 10_000,
        "post-recovery rows landed"
    );
}
