use super::*;
use gpuviewer_core::{BackendError, ProcessKind, ThrottleReasons, Vendor};

pub const DEVICES: usize = 16;
pub const PROCS: u32 = 5_000;
/// Processes replaced per device per tick.
pub const CHURN: u32 = 50;
const T0: u64 = 1_780_000_000_000;

pub struct ScaleBackend {
    pub tick: u64,
    /// Per device: the base pid of its current population window.
    base: Vec<u32>,
}

impl ScaleBackend {
    pub fn new() -> Self {
        Self {
            tick: 0,
            base: vec![0; DEVICES],
        }
    }
    fn idx(dev: &DeviceId) -> usize {
        dev.0.trim_start_matches("scale:").parse().unwrap_or(0)
    }
}

impl GpuBackend for ScaleBackend {
    fn name(&self) -> &'static str {
        "scale"
    }
    fn devices(&mut self) -> Vec<DeviceId> {
        (0..DEVICES)
            .map(|i| DeviceId(format!("scale:{i}")))
            .collect()
    }
    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Unknown,
            name: format!("Scale GPU {}", Self::idx(dev)),
            backend: "scale".into(),
            mem_total_bytes: Some(80 << 30),
            power_limit_mw: Some(700_000),
            max_sm_clock_mhz: Some(2_000),
            temp_slowdown_c: Some(90.0),
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: Some(5),
            pcie_max_width: Some(16),
            limits: Default::default(),
        })
    }
    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let i = Self::idx(dev);
        if i == 0 {
            self.tick += 1;
        }
        Ok(DynamicSample {
            ts_ms: T0 + self.tick * 1_000,
            util_pct: Some(60.0 + (self.tick % 30) as f32),
            mem_used_bytes: Some(40 << 30),
            power_mw: Some(400_000 + (self.tick % 7) as u32 * 1_000),
            energy_mj: Some(self.tick * 400_000),
            temp_c: Some(70.0),
            sm_clock_mhz: Some(1_800),
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: Some(700_000),
            pcie_gen: Some(5),
            pcie_width: Some(16),
            ..Default::default()
        })
    }
    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        let i = Self::idx(dev);
        self.base[i] += CHURN;
        let base = self.base[i];
        let ts = T0 + self.tick * 1_000;
        Ok((base..base + PROCS)
            .map(|n| ProcessSample {
                pid: (i as u32) * 10_000_000 + n,
                name: format!("worker-{n}"),
                kind: ProcessKind::Compute,
                mem_bytes: Some(8 << 20),
                util_pct: Some((n % 100) as f32),
                cpu_pct: Some(12.5),
                container: Some("docker:1a2b3c4d5e6f".into()),
                cmdline: Some(format!(
                    "python -m torch.distributed.run --nproc 8 train.py --rank {n} \
                         --config configs/large.yaml"
                )),
                user: Some("alice".into()),
                start_ms: Some(ts - 5_000),
                ppid: None,
                host_mem_bytes: None,
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            })
            .collect())
    }
}

/// Resident set size of this process, bytes (Linux; `None` elsewhere).
pub fn rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// The measured run. `GPV_SCALE_TICKS` (default 900 = 15 synthetic minutes, past
/// every 10-minute window), `GPV_SCALE_DB` (record to this path; default: a scratch
/// file) and `GPV_SCALE_NO_PERSIST` (live-only) tune it. Prints per-phase timings and
/// RSS; asserts the bounds.
///
/// Status (2026-12-09, release build): store writes run on the background writer, so
/// the 10 s boundary tick only folds and queues its 80,000 process rows (moved, not
/// cloned) — before, every boundary tick wrote them synchronously (0.6–4.4 s) and this
/// harness failed on purpose. The ledger's first tick no longer inserts 256
/// co-residents per process one by one (1.1 s → 0.19 s), and RSS is flat at ~530 MiB
/// (was ~630). Measured on a 20-core dev box other jobs held at load average 13–29:
/// the full 900-tick run PASSES the strict bound with recording on (worst engine tick
/// 0.38 s + worst ledger fold 0.18 s; the writer kept pace, nothing shed). At the top
/// of that load one run saw a 0.82 s scheduling spike and failed — the bound is
/// wall-clock, so judge it on an idle machine (CI's runner) and never relax it to pass
/// a busy one.
///
/// Ignored in DEBUG builds only (an unoptimized tick is ~10× slower and says nothing
/// about the product). CI's Linux leg runs it in release:
/// `cargo test --release -p gpuviewer-tui --bin gpuviewer scale_ -- --nocapture`
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "wall-clock scale bound: run in --release (CI's Linux leg does)"
)]
fn scale_16_gpus_x_5000_processes() {
    let ticks: u64 = std::env::var("GPV_SCALE_TICKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(900);
    let db = std::env::var("GPV_SCALE_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::temp_dir().join(format!("gpuviewer-scale-{}.db", std::process::id()))
        });
    let persist = std::env::var_os("GPV_SCALE_NO_PERSIST").is_none();
    let mut engine = Engine::with_backends(
        vec![Box::new(ScaleBackend::new())],
        EngineConfig {
            persist,
            db_path: Some(db.clone()),
            ..Default::default()
        },
    );
    assert_eq!(engine.recorder.is_some(), persist);
    let mut worst_at = 0;
    let mut ledger = crate::proc_ledger::ProcLedger::new(DEVICES);
    let rss0 = rss_bytes().unwrap_or(0);
    let (mut worst_tick, mut worst_fold) = (Duration::ZERO, Duration::ZERO);
    let mut rss_at_window = 0;
    let started = Instant::now();
    let cpu0 = crate::bench::cpu_time();
    let mut tick_walls = Vec::with_capacity(ticks as usize);
    for t in 1..=ticks {
        let t0 = Instant::now();
        let frame = engine.tick();
        let tick_dur = t0.elapsed();
        tick_walls.push(tick_dur);
        let t1 = Instant::now();
        for (i, fd) in frame.devices.iter().enumerate() {
            if let (Some(s), Some(p)) = (&fd.sample, &fd.processes) {
                ledger.observe(i, s, p);
            }
        }
        let fold_dur = t1.elapsed();
        if tick_dur > worst_tick {
            worst_at = t;
        }
        worst_tick = worst_tick.max(tick_dur);
        if tick_dur > Duration::from_secs(1) {
            eprintln!("tick {t:>5}: SLOW engine {tick_dur:.1?}");
        }
        worst_fold = worst_fold.max(fold_dur);
        if t % 60 == 0 || t == 1 {
            eprintln!(
                "tick {t:>5}: engine {:>8.1?}  ledger {:>8.1?}  rss {:>6} MiB",
                tick_dur,
                fold_dur,
                rss_bytes().unwrap_or(0) >> 20
            );
        }
        if t == 660 {
            rss_at_window = rss_bytes().unwrap_or(0);
        }
    }
    if let Some(rec) = &engine.recorder {
        eprintln!("history writer at the end of the run: {:?}", rec.stats());
    }
    // The docs/performance.md row: engine tick p50 | p95 | p99 | max, process CPU per
    // tick (all threads, the writer included), RSS at the end.
    eprintln!(
            "| {DEVICES} GPUs × {PROCS} processes, {ticks} ticks, recording {} | {} | {:.1?} | {} MiB |",
            if persist { "on" } else { "off" },
            crate::bench::percentiles(tick_walls),
            crate::bench::cpu_time().saturating_sub(cpu0) / ticks as u32,
            rss_bytes().unwrap_or(0) >> 20
        );
    drop(engine);
    let rss1 = rss_bytes().unwrap_or(0);
    eprintln!(
            "{ticks} ticks in {:.1?}; worst engine tick {worst_tick:.1?} (#{worst_at}), worst ledger fold \
             {worst_fold:.1?}; rss {} → {} MiB (at 11 min: {} MiB); exited kept {}",
            started.elapsed(),
            rss0 >> 20,
            rss1 >> 20,
            rss_at_window >> 20,
            ledger.exited().count(),
        );
    for ext in ["", "-wal", "-shm", ".lock"] {
        let mut p = db.as_os_str().to_os_string();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
    // The interval is 1 s: one tick's whole work (collection + ledger) must fit in it.
    assert!(
        worst_tick + worst_fold < Duration::from_secs(1),
        "a tick overran the 1 s interval: engine {worst_tick:?} + ledger {worst_fold:?}"
    );
    if ticks >= 900 && rss_at_window > 0 {
        // Past every window the footprint must be flat: growth over the last four
        // synthetic minutes stays within 10%.
        assert!(
            rss1 < rss_at_window + rss_at_window / 10,
            "RSS kept growing past the windows: {} → {} MiB",
            rss_at_window >> 20,
            rss1 >> 20
        );
    }
}
