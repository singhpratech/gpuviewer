//! Performance evidence on THIS machine's real GPUs (ignored; run by hand, release build):
//!
//! ```sh
//! cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored bench_ --nocapture
//! ```
//!
//! * `bench_real_tick_percentiles` — the collector's whole tick (every real backend,
//!   events, host sample; recording off so disk does not enter it) at the default 1 s
//!   cadence, as p50/p95/p99/max wall time and CPU time per tick.
//! * `bench_real_tick_percentiles_recording` — the same with recording ON into a scratch
//!   db (the background writer active, as the tray's recorder runs).
//! * `bench_real_pcie_throughput_cost` — `--pcie-throughput`'s per-GPU cost.
//! * `bench_real_backend_breakdown` — the same work split per backend and per call
//!   (`refresh_dynamic` vs `refresh_processes`), to say WHERE a tick's cost goes.
//!
//! Both print a markdown table for docs/performance.md. `GPV_BENCH_TICKS` (default 120)
//! sets the length. Numbers depend on the machine (process count matters: the Linux
//! fdinfo backends walk /proc), so docs/performance.md quotes them with the setup.

use std::time::{Duration, Instant};

use crate::collector::{Engine, EngineConfig};

fn ticks() -> usize {
    std::env::var("GPV_BENCH_TICKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120)
}

/// This process's CPU time (user + system), all threads.
pub(crate) fn cpu_time() -> Duration {
    #[cfg(target_os = "linux")]
    {
        let hz = 100.0; // USER_HZ: fixed at 100 on every Linux ABI.
        let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let after = s.rsplit_once(") ").map_or("", |(_, r)| r);
        let f: Vec<f64> = after
            .split_whitespace()
            .map(|x| x.parse().unwrap_or(0.0))
            .collect();
        if f.len() > 12 {
            return Duration::from_secs_f64((f[11] + f[12]) / hz);
        }
    }
    Duration::ZERO
}

/// p50 / p95 / p99 / max of a set of durations, as a markdown row's cells.
pub(crate) fn percentiles(mut v: Vec<Duration>) -> String {
    if v.is_empty() {
        return "— | — | — | —".into();
    }
    v.sort();
    let at = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
    format!(
        "{:.2?} | {:.2?} | {:.2?} | {:.2?}",
        at(0.50),
        at(0.95),
        at(0.99),
        v[v.len() - 1]
    )
}

/// The whole-tick benchmark, recording off (`db` None) or on into a scratch `db`.
fn tick_percentiles(db: Option<std::path::PathBuf>) {
    let recording = db.is_some();
    let mut engine = Engine::new(EngineConfig {
        persist: recording,
        db_path: db.clone(),
        ..Default::default()
    });
    assert_eq!(
        engine.is_recording(),
        recording,
        "the recording state is what was asked"
    );
    let mut n_dev = 0;
    let mut walls = Vec::new();
    let cpu0 = cpu_time();
    for i in 0..ticks() {
        let t0 = Instant::now();
        n_dev = engine.tick().devices.len();
        let dt = t0.elapsed();
        if i > 0 {
            // Tick 1 primes every delta (fdinfo baselines, energy counters).
            walls.push(dt);
        }
        std::thread::sleep(Duration::from_secs(1).saturating_sub(dt));
    }
    let cpu = cpu_time().saturating_sub(cpu0);
    let _ = engine.finish();
    eprintln!(
        "| {n_dev} real device(s), {} ticks at 1 s, recording {} | {} | {:.2?} |",
        walls.len(),
        if recording { "on" } else { "off" },
        percentiles(walls.clone()),
        cpu / (walls.len() as u32 + 1)
    );
    eprintln!("(columns: setup | p50 | p95 | p99 | max | CPU per tick — CPU counts every thread, the writer's included)");
    if let Some(db) = db {
        if let Some(dir) = db.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[test]
#[ignore = "real-hardware benchmark: run by hand in --release (see module docs)"]
fn bench_real_tick_percentiles() {
    tick_percentiles(None);
}

/// The same tick with the background writer active: folding, the bounded queue and the
/// writer thread's SQLite work (whose CPU lands in this process's CPU time).
#[test]
#[ignore = "real-hardware benchmark: run by hand in --release (see module docs)"]
fn bench_real_tick_percentiles_recording() {
    let dir = std::env::temp_dir().join(format!("gpv-bench-rec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    tick_percentiles(Some(dir.join("bench.db")));
}

/// What `--pcie-throughput` costs per NVIDIA GPU per tick: `refresh_dynamic` with the
/// opt-in off vs on (the published `options::PCIE_THROUGHPUT_COST_PER_GPU`).
#[test]
#[ignore = "real-hardware benchmark: run by hand in --release (see module docs)"]
fn bench_real_pcie_throughput_cost() {
    let mut backends = gpuviewer_core::all_backends(false);
    for b in backends.iter_mut().filter(|b| b.name() == "nvidia") {
        let devs = b.devices();
        for d in &devs {
            let _ = b.static_info(d);
        }
        for on in [false, true] {
            gpuviewer_core::set_pcie_throughput(on);
            let mut walls = Vec::new();
            for _ in 0..ticks().min(60) {
                let t0 = Instant::now();
                for d in &devs {
                    let _ = b.refresh_dynamic(d);
                }
                walls.push(t0.elapsed() / devs.len().max(1) as u32);
                std::thread::sleep(Duration::from_millis(200));
            }
            eprintln!(
                "| nvidia refresh_dynamic per GPU, pcie_throughput {} | {} |",
                if on { "on" } else { "off" },
                percentiles(walls)
            );
        }
        gpuviewer_core::set_pcie_throughput(false);
    }
    eprintln!("(columns: setup | p50 | p95 | p99 | max)");
}

#[test]
#[ignore = "real-hardware benchmark: run by hand in --release (see module docs)"]
fn bench_real_backend_breakdown() {
    let mut backends = gpuviewer_core::all_backends(false);
    let mut rows: Vec<(String, Vec<Duration>, Vec<Duration>)> = Vec::new();
    let devs: Vec<Vec<gpuviewer_core::DeviceId>> =
        backends.iter_mut().map(|b| b.devices()).collect();
    for (b, ds) in backends.iter_mut().zip(&devs) {
        for d in ds {
            let _ = b.static_info(d);
        }
    }
    for b in &backends {
        rows.push((b.name().to_string(), Vec::new(), Vec::new()));
    }
    for i in 0..ticks() {
        let t_start = Instant::now();
        for ((b, ds), row) in backends.iter_mut().zip(&devs).zip(rows.iter_mut()) {
            let t0 = Instant::now();
            for d in ds {
                let _ = b.refresh_dynamic(d);
            }
            let t1 = Instant::now();
            for d in ds {
                let _ = b.refresh_processes(d);
            }
            if i > 0 {
                row.1.push(t1 - t0);
                row.2.push(t1.elapsed());
            }
        }
        std::thread::sleep(Duration::from_secs(1).saturating_sub(t_start.elapsed()));
    }
    eprintln!("| backend (devices) | call | p50 | p95 | p99 | max |\n|---|---|---|---|---|---|");
    for ((name, dynamic, procs), ds) in rows.into_iter().zip(&devs) {
        eprintln!(
            "| {name} ({}) | refresh_dynamic | {} |",
            ds.len(),
            percentiles(dynamic)
        );
        eprintln!(
            "| {name} ({}) | refresh_processes | {} |",
            ds.len(),
            percentiles(procs)
        );
    }
}
