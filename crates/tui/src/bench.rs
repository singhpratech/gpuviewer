//! Performance evidence on THIS machine's real GPUs (ignored; run by hand, release build):
//!
//! ```sh
//! cargo test --release -p gpuviewer-tui --bin gpuviewer -- --ignored bench_ --nocapture
//! ```
//!
//! * `bench_real_tick_percentiles` — the collector's whole tick (every real backend,
//!   events, host sample; recording off so disk does not enter it) at the default 1 s
//!   cadence, as p50/p95/p99/max wall time and CPU time per tick.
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

#[test]
#[ignore = "real-hardware benchmark: run by hand in --release (see module docs)"]
fn bench_real_tick_percentiles() {
    let mut engine = Engine::new(EngineConfig {
        persist: false,
        ..Default::default()
    });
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
    eprintln!(
        "| {n_dev} real device(s), {} ticks at 1 s | {} | {:.2?} |",
        walls.len(),
        percentiles(walls.clone()),
        cpu / (walls.len() as u32 + 1)
    );
    eprintln!("(columns: setup | p50 | p95 | p99 | max | CPU per tick)");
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
