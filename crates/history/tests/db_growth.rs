//! History-db growth per recorded day, measured — not estimated — at 1, 4 and 16 GPUs
//! with typical process counts (the numbers `docs/guide.md` "Retention and disk use"
//! quotes). A measurement, so `#[ignore]`d; run by hand:
//!
//! `cargo test --release -p gpuviewer-history --test db_growth -- --ignored --nocapture`
//!
//! It records one synthetic day through the real `Recorder` (one frame per 10 s per
//! device — every frame closes a 10 s bucket, so the row counts are exactly a real day's;
//! only the per-bucket `n` differs, which does not change a row's size), then reads each
//! table's on-disk bytes from SQLite's `dbstat` (pages, indexes included). Steady state
//! follows from the retention constants: the 10 s and per-process tiers hold 48 h, the
//! 1 m tier and events 30 d.

use gpuviewer_core::{
    Confidence, DeviceId, DynamicSample, Event, EventKind, ProcessKind, ProcessSample, Severity,
    Vendor,
};
use gpuviewer_history::{Recorder, SqliteStore, RETAIN_10S_MS, RETAIN_1M_MS};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const T0: u64 = 1_780_000_000_000;

fn sample(ts_ms: u64, i: u64) -> DynamicSample {
    DynamicSample {
        ts_ms,
        util_pct: Some((i % 97) as f32),
        mem_used_bytes: Some((8 << 30) + (i % 13) * (1 << 20)),
        power_mw: Some(150_000 + (i % 50) as u32 * 1_000),
        temp_c: Some(60.0 + (i % 20) as f32),
        fan_pct: Some(40.0),
        sm_clock_mhz: Some(1_800 + (i % 7) as u32 * 15),
        throttle: Some(Default::default()),
        ..Default::default()
    }
}

/// Realistic labels: short names, command lines of ~60–110 chars (the redacted argv
/// `proc_meta::parse_cmdline` keeps), a container id on a third of them.
fn procs(dev: usize, n: usize) -> Vec<ProcessSample> {
    let templates = [
        (
            "python",
            "python train.py --config configs/resnet50.yaml --epochs 90 --batch-size 256",
        ),
        (
            "Xorg",
            "Xorg vt2 -displayfd 3 -auth /run/user/1000/gdm/Xauthority -nolisten tcp",
        ),
        (
            "firefox",
            "firefox -contentproc -childID 7 -isForBrowser -prefsLen 31620 -prefMapSize 244787 gpu",
        ),
        (
            "ollama",
            "ollama runner --model /models/blobs/sha256-6a0746a1ec1a --ctx-size 8192 --port 41987",
        ),
    ];
    (0..n)
        .map(|k| {
            let (name, cmd) = templates[k % templates.len()];
            ProcessSample {
                pid: (dev * 100_000 + 1_000 + k) as u32,
                name: name.into(),
                kind: ProcessKind::Compute,
                mem_bytes: Some((512 + 64 * k as u64) << 20),
                util_pct: Some((k * 7 % 100) as f32),
                cpu_pct: Some(35.0),
                container: (k % 3 == 0).then(|| "docker:1a2b3c4d5e6f".to_string()),
                cmdline: Some(cmd.into()),
                user: None,
                start_ms: None,
                ppid: None,
                host_mem_bytes: None,
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            }
        })
        .collect()
}

struct Growth {
    gpus: usize,
    procs: usize,
    /// Bytes one recorded day adds, per table (indexes included).
    samples_10s: u64,
    samples_1m: u64,
    processes_10s: u64,
    events: u64,
    file: u64,
    process_rows: u64,
}

fn table_bytes(path: &std::path::Path, table: &str) -> u64 {
    let c = rusqlite::Connection::open(path).unwrap();
    // `name` is the b-tree (table or index); `tbl_name` ties indexes to their table.
    c.query_row(
        "SELECT COALESCE(SUM(d.pgsize), 0) FROM dbstat d \
         JOIN sqlite_schema s ON s.name = d.name WHERE s.tbl_name = ?1",
        [table],
        |r| r.get::<_, i64>(0),
    )
    .unwrap() as u64
}

fn record_day(gpus: usize, nprocs: usize) -> Growth {
    let path = std::env::temp_dir().join(format!(
        "gpuviewer-growth-{}-{gpus}x{nprocs}.db",
        std::process::id()
    ));
    let cleanup = |p: &std::path::Path| {
        for ext in ["", "-wal", "-shm", ".lock", ".lock.holder"] {
            let mut s = p.as_os_str().to_os_string();
            s.push(ext);
            let _ = std::fs::remove_file(s);
        }
    };
    cleanup(&path);
    let (store, _) = SqliteStore::open(&path).unwrap();
    let mut rec = Recorder::new(store);
    let ids: Vec<DeviceId> = (0..gpus)
        .map(|d| DeviceId(format!("0000:{:02x}:00.0", d + 1)))
        .collect();
    for id in &ids {
        rec.store_mut()
            .register_device(
                id,
                "NVIDIA RTX 6000 Ada Generation",
                Vendor::Nvidia,
                Some(48 << 30),
            )
            .unwrap();
    }
    let plist: Vec<Vec<ProcessSample>> = (0..gpus).map(|d| procs(d, nprocs)).collect();
    let mut i = 0u64;
    let mut ts = T0;
    while ts < T0 + DAY_MS {
        for (d, id) in ids.iter().enumerate() {
            rec.observe(id, &sample(ts, i + d as u64), &plist[d]);
        }
        // A busy story: two events per GPU per hour (throttle on/off, attach/exit).
        if (ts - T0).is_multiple_of(30 * 60 * 1000) {
            let evs: Vec<Event> = ids
                .iter()
                .map(|id| Event {
                    ts_ms: ts,
                    device: id.clone(),
                    kind: EventKind::ThrottleStart,
                    severity: Severity::Warning,
                    confidence: Confidence::Fact,
                    title: "GPU0 began throttling (power cap) at 298 W of a 300 W limit".into(),
                    evidence: "throttle bits: [sw_power_cap]; power 298 W, limit 300 W, \
                               clock 1,710 MHz of 2,505 max"
                        .into(),
                })
                .collect();
            rec.record_events(&evs);
        }
        ts += 10_000;
        i += 1;
    }
    rec.flush();
    drop(rec);
    let g = Growth {
        gpus,
        procs: nprocs,
        samples_10s: table_bytes(&path, "samples_10s"),
        samples_1m: table_bytes(&path, "samples_1m"),
        processes_10s: table_bytes(&path, "processes_10s"),
        events: table_bytes(&path, "events"),
        file: std::fs::metadata(&path).unwrap().len(),
        process_rows: rusqlite::Connection::open(&path)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM processes_10s", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap() as u64,
    };
    cleanup(&path);
    g
}

fn mib(b: f64) -> String {
    format!("{:.1} MiB", b / (1024.0 * 1024.0))
}

#[test]
#[ignore = "measurement: records three synthetic days; run by hand in --release"]
fn db_growth_per_recorded_day() {
    let days_10s = (RETAIN_10S_MS / DAY_MS) as f64;
    let days_1m = (RETAIN_1M_MS / DAY_MS) as f64;
    eprintln!(
        "{:<14} {:>12} {:>12} {:>12} {:>12} {:>12} {:>14} {:>9}",
        "config",
        "10s/day",
        "1m/day",
        "procs/day",
        "events/day",
        "file/day",
        "steady state",
        "B/proc-row"
    );
    for (gpus, nprocs) in [(1, 6), (4, 4), (16, 4)] {
        let g = record_day(gpus, nprocs);
        // Steady state: each tier held for its retention, every day alike.
        let steady = days_10s * (g.samples_10s + g.processes_10s) as f64
            + days_1m * (g.samples_1m + g.events) as f64;
        eprintln!(
            "{:<14} {:>12} {:>12} {:>12} {:>12} {:>12} {:>14} {:>9.0}",
            format!("{}×GPU {}×proc", g.gpus, g.procs),
            mib(g.samples_10s as f64),
            mib(g.samples_1m as f64),
            mib(g.processes_10s as f64),
            mib(g.events as f64),
            mib(g.file as f64),
            mib(steady),
            g.processes_10s as f64 / g.process_rows.max(1) as f64,
        );
        assert!(g.file > 0 && g.process_rows == (8_640 * gpus * nprocs) as u64);
    }
}
