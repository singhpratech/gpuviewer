//! Mock backend: deterministic-ish simulation used for CI and demos (no GPU required).
//!
//! Device 0 simulates a training run: high util with periodic idle gaps (dataloader /
//! checkpoint pattern), VRAM climbing toward OOM, temperature chasing util until a thermal
//! throttle cycle kicks in. Device 1 simulates a desktop/inference box: bursty util and an
//! `ollama` process that periodically attaches with a large allocation, then exits.
//! Device 2 simulates an Intel Arc media box: a long `ffmpeg` transcode on the video
//! engines that comes and goes, and a `blender` render that bursts the render/compute
//! engines — the per-engine split a real Intel device exposes (privileged fdinfo).
//!
//! The 0.3 fields (energy counter, P-state, junction/memory temps, voltage, fan RPM,
//! memory-controller busy, per-process user/start time) are DERIVED from each sim's
//! existing state without extra random draws, so the seeded story of devices 0 and 1 is
//! the one earlier versions told.

use crate::backend::{BackendError, GpuBackend};
use crate::model::{
    now_ms, DeviceId, DynamicSample, EngineUtil, ProcessKind, ProcessSample, StaticInfo,
    ThrottleReasons, Vendor,
};

const GIB: u64 = 1024 * 1024 * 1024;

/// Tiny xorshift PRNG — keeps the core crate dependency-free.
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

    /// Uniform float in [0, 1).
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform float in [lo, hi).
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + self.f() * (hi - lo)
    }
}

/// Cumulative device-energy counter in millijoules, integrated from the sim's own power
/// draw over the ACTUAL time between steps (so `Δenergy / Δt` is always the power the
/// samples reported). Starts at a nonzero "since the driver loaded" value, like NVML's.
struct EnergyMeter {
    mj: u64,
    last: Option<(u64, u32)>,
}

impl EnergyMeter {
    fn new(start_mj: u64) -> Self {
        Self {
            mj: start_mj,
            last: None,
        }
    }

    /// Account the interval since the previous step at the PREVIOUS step's power (the
    /// power that was actually drawing during it), then remember this step's.
    fn step(&mut self, ts_ms: u64, power_mw: u32) -> u64 {
        if let Some((prev_ts, prev_mw)) = self.last {
            // A clock that stepped backwards accrues nothing — never a negative energy.
            let dt_ms = ts_ms.saturating_sub(prev_ts);
            self.mj += u64::from(prev_mw) * dt_ms / 1000;
        }
        self.last = Some((ts_ms, power_mw));
        self.mj
    }
}

/// How long before the sim's first step a long-running process "started" — processes
/// that predate the session must carry a start time older than it.
const PREEXISTING_MS: u64 = 2 * 3600 * 1000 + 17 * 60 * 1000;

struct TrainSim {
    rng: Rng,
    tick: u64,
    temp_c: f64,
    vram_python: f64,
    throttling: bool,
    fan_pct: f64,
    /// tick at which the current idle gap ends (0 = not idle).
    idle_until: u64,
    energy: EnergyMeter,
    /// Timestamp of the first step — anchors the pre-existing processes' start times.
    first_ts: Option<u64>,
}

struct DesktopSim {
    rng: Rng,
    tick: u64,
    ollama_present: bool,
    ollama_toggle_at: u64,
    util_level: f64,
    first_ts: Option<u64>,
    /// When the current `ollama` instance attached (its OS start time); 0 = the first
    /// instance has not attached yet.
    ollama_started_ms: u64,
}

/// Device 2: an Intel Arc on i915, seen with full (privileged) fdinfo visibility.
struct IntelSim {
    rng: Rng,
    tick: u64,
    first_ts: Option<u64>,
    /// The current `ffmpeg` job: (pid, OS start ms) while one runs.
    ffmpeg: Option<(u32, u64)>,
    /// Tick at which the transcode starts or stops next.
    ffmpeg_toggle_at: u64,
    next_pid: u32,
    /// Ticks left in the current blender render burst (0 = viewport idle).
    render_left: u64,
    temp_c: f64,
    /// Smoothed busy % per engine, in [`INTEL_ENGINES`] order.
    engines: [f64; 5],
}

/// Display order of [`IntelSim::engines`], matching the Intel backend's classes.
const INTEL_ENGINES: [&str; 5] = ["render", "copy", "video", "video-enhance", "compute"];

pub struct MockBackend {
    ids: [DeviceId; 3],
    train: TrainSim,
    desktop: DesktopSim,
    intel: IntelSim,
    /// The "idle desktop" scenario ([`MockBackend::idle`]): every device parked.
    idle: bool,
}

/// Environment switch for the idle scenario under `--mock`: `GPV_MOCK_SCENARIO=idle`.
/// A test and measurement hook — the adaptive-backoff contract test and
/// `tools/bench-idle.sh` need an all-idle machine, which the story-telling default sim
/// (busy by design) never is. Any other value, or unset, is the default sim.
pub const MOCK_SCENARIO_ENV: &str = "GPV_MOCK_SCENARIO";

impl MockBackend {
    pub fn new() -> Self {
        Self {
            ids: [
                DeviceId("mock:0000:01:00.0".into()),
                DeviceId("mock:0000:03:00.0".into()),
                DeviceId("mock:0000:05:00.0".into()),
            ],
            train: TrainSim {
                rng: Rng(0x9E37_79B9_7F4A_7C15),
                tick: 0,
                temp_c: 52.0,
                vram_python: 19.2 * GIB as f64,
                throttling: false,
                fan_pct: 35.0,
                idle_until: 0,
                energy: EnergyMeter::new(1_843_000_000),
                first_ts: None,
            },
            desktop: DesktopSim {
                rng: Rng(0xD1B5_4A32_D192_ED03),
                tick: 0,
                ollama_present: false,
                ollama_toggle_at: 45,
                util_level: 12.0,
                first_ts: None,
                ollama_started_ms: 0,
            },
            intel: IntelSim {
                rng: Rng(0xA076_1D64_78BD_642F),
                tick: 0,
                first_ts: None,
                ffmpeg: None,
                ffmpeg_toggle_at: 20,
                next_pid: 6120,
                render_left: 0,
                temp_c: 41.0,
                engines: [0.0; 5],
            },
            idle: false,
        }
    }

    /// Every device parked: <2% util, steady VRAM and clocks, no compute holders — an idle
    /// desktop. What the adaptive backoff exists for.
    pub fn idle() -> Self {
        Self {
            idle: true,
            ..Self::new()
        }
    }

    /// [`MockBackend::new`], or [`MockBackend::idle`] when [`MOCK_SCENARIO_ENV`] says so.
    pub fn from_env() -> Self {
        match std::env::var(MOCK_SCENARIO_ENV).as_deref() {
            Ok("idle") => Self::idle(),
            _ => Self::new(),
        }
    }

    fn parked(&self, ts_ms: u64, i: usize) -> DynamicSample {
        DynamicSample {
            ts_ms,
            util_pct: Some(1.0),
            mem_used_bytes: Some([600, 450, 300][i] << 20),
            power_mw: Some([22_000, 14_000, 9_000][i]),
            temp_c: Some([38.0, 41.0, 36.0][i]),
            fan_pct: Some(0.0),
            sm_clock_mhz: Some([210, 25, 300][i]),
            mem_clock_mhz: Some([405, 96, 400][i]),
            encoder_pct: Some(0.0),
            decoder_pct: Some(0.0),
            throttle: Some(ThrottleReasons::default()),
            ..Default::default()
        }
    }
}

impl MockBackend {
    /// One simulation step for ALL devices at a synthetic timestamp, in `devices()` order —
    /// the seeding entry point for `gpuviewer demo`, which replays hours of history through
    /// the sims in seconds. The live path (`refresh_dynamic` at `now_ms()`) and this one
    /// share the same `step()`, so seeded history and live mock data are the same
    /// simulation, just on different clocks.
    pub fn tick_at(&mut self, ts_ms: u64) -> Vec<(DeviceId, DynamicSample, Vec<ProcessSample>)> {
        vec![
            (
                self.ids[0].clone(),
                self.train.step(ts_ms),
                self.train.processes(),
            ),
            (
                self.ids[1].clone(),
                self.desktop.step(ts_ms),
                self.desktop.processes(),
            ),
            (
                self.ids[2].clone(),
                self.intel.step(ts_ms),
                self.intel.processes(),
            ),
        ]
    }
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        self.ids.to_vec()
    }

    /// The simulated AMD board has no `gpu_metrics` node behind it; `doctor --mock` says
    /// so in the same line a real AMD device fills with its table revision.
    fn interface_notes(&mut self, dev: &DeviceId) -> Vec<(&'static str, String)> {
        if *dev == self.ids[1] {
            vec![(
                "gpu_metrics",
                "simulated — no gpu_metrics table behind a mock device".into(),
            )]
        } else {
            Vec::new()
        }
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        if *dev == self.ids[0] {
            Ok(StaticInfo {
                id: dev.clone(),
                vendor: Vendor::Nvidia,
                name: "GeForce RTX 4090 (mock)".into(),
                backend: "mock".into(),
                mem_total_bytes: Some(24 * GIB),
                power_limit_mw: Some(450_000),
                max_sm_clock_mhz: Some(2_520),
                temp_slowdown_c: Some(84.0),
                driver_version: Some("mock 999.99".into()),
                process_hint: None,
                source_caveat: None,
                pcie_max_gen: Some(4),
                pcie_max_width: Some(16),
                limits: crate::model::DeviceLimits {
                    power_limit_default_mw: Some(450_000),
                    power_limit_min_mw: Some(150_000),
                    power_limit_max_mw: Some(600_000),
                    temp_target_c: Some(83.0),
                    temp_max_op_c: Some(90.0),
                    temp_shutdown_c: Some(92.0),
                    max_mem_clock_mhz: Some(10_501),
                    max_video_clock_mhz: Some(2_415),
                    persistence_mode: Some(false),
                    compute_mode: Some("default".into()),
                    ..Default::default()
                },
            })
        } else if *dev == self.ids[1] {
            Ok(StaticInfo {
                id: dev.clone(),
                vendor: Vendor::Amd,
                name: "Radeon RX 7900 XTX (mock)".into(),
                backend: "mock".into(),
                mem_total_bytes: Some(24 * GIB),
                power_limit_mw: Some(355_000),
                max_sm_clock_mhz: Some(2_500),
                temp_slowdown_c: Some(110.0),
                driver_version: Some("mock amdgpu".into()),
                process_hint: None,
                source_caveat: None,
                pcie_max_gen: None,
                pcie_max_width: None,
                limits: crate::model::DeviceLimits {
                    power_limit_default_mw: Some(355_000),
                    power_limit_min_mw: Some(0),
                    power_limit_max_mw: Some(402_000),
                    temp_crit_c: Some(100.0),
                    temp_shutdown_c: Some(105.0),
                    temp_junction_crit_c: Some(110.0),
                    temp_junction_shutdown_c: Some(115.0),
                    max_mem_clock_mhz: Some(1_249),
                    ..Default::default()
                },
            })
        } else if *dev == self.ids[2] {
            Ok(StaticInfo {
                id: dev.clone(),
                vendor: Vendor::Intel,
                name: "Intel Arc A770 (mock)".into(),
                backend: "mock".into(),
                mem_total_bytes: Some(16 * GIB),
                power_limit_mw: Some(190_000),
                max_sm_clock_mhz: Some(2_400),
                // Like the real i915 backend: no sysfs source for the slowdown knee.
                temp_slowdown_c: None,
                driver_version: None,
                process_hint: None,
                source_caveat: None,
                pcie_max_gen: None,
                pcie_max_width: None,
                limits: crate::model::DeviceLimits {
                    clock_floor_mhz: Some(300),
                    clock_efficient_mhz: Some(600),
                    clock_min_cap_mhz: Some(300),
                    clock_max_cap_mhz: Some(2_400),
                    clock_boost_mhz: Some(2_400),
                    ..Default::default()
                },
            })
        } else {
            Err(BackendError::DeviceNotFound(dev.clone()))
        }
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let ts = now_ms();
        if self.idle {
            return match self.ids.iter().position(|i| i == dev) {
                Some(i) => Ok(self.parked(ts, i)),
                None => Err(BackendError::DeviceNotFound(dev.clone())),
            };
        }
        if *dev == self.ids[0] {
            Ok(self.train.step(ts))
        } else if *dev == self.ids[1] {
            Ok(self.desktop.step(ts))
        } else if *dev == self.ids[2] {
            Ok(self.intel.step(ts))
        } else {
            Err(BackendError::DeviceNotFound(dev.clone()))
        }
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        if self.idle {
            return if self.ids.contains(dev) {
                Ok(Vec::new())
            } else {
                Err(BackendError::DeviceNotFound(dev.clone()))
            };
        }
        if *dev == self.ids[0] {
            Ok(self.train.processes())
        } else if *dev == self.ids[1] {
            Ok(self.desktop.processes())
        } else if *dev == self.ids[2] {
            Ok(self.intel.processes())
        } else {
            Err(BackendError::DeviceNotFound(dev.clone()))
        }
    }
}

impl TrainSim {
    fn step(&mut self, ts_ms: u64) -> DynamicSample {
        self.tick += 1;
        self.first_ts.get_or_insert(ts_ms);

        // Idle gaps: every ~90 ticks, go idle for 8-20 ticks (checkpoint/validation pattern).
        if self.idle_until == 0 && self.tick.is_multiple_of(90) {
            self.idle_until = self.tick + 8 + (self.rng.next() % 13);
        }
        let idle = self.idle_until > self.tick;
        if !idle {
            self.idle_until = 0;
        }

        let util = if idle {
            self.rng.range(0.0, 4.0)
        } else {
            self.rng.range(91.0, 99.5)
        };

        // VRAM: python allocation climbs ~4.5 MiB/tick (~270 MiB/min at 1s ticks) so the
        // pressure event fires within a few minutes of watching; resets when OOM-adjacent
        // to keep the demo looping.
        self.vram_python += self.rng.range(3.0, 6.0) * 1024.0 * 1024.0;
        if self.vram_python > 22.8 * GIB as f64 {
            self.vram_python = 16.5 * GIB as f64;
        }

        // Temperature chases util; fan chases temperature; throttle with hysteresis at the
        // slowdown threshold.
        let target = if idle { 48.0 } else { 87.0 };
        let cooling = (self.fan_pct - 30.0) * 0.06;
        self.temp_c += (target - self.temp_c) * 0.06 - cooling * 0.02 + self.rng.range(-0.3, 0.3);
        self.fan_pct += ((self.temp_c - 55.0).max(0.0) * 2.6 - self.fan_pct) * 0.08;
        self.fan_pct = self.fan_pct.clamp(28.0, 100.0);

        if !self.throttling && self.temp_c >= 84.0 {
            self.throttling = true;
        } else if self.throttling && self.temp_c <= 79.0 {
            self.throttling = false;
        }

        let max_clock = 2520.0;
        let clock = if self.throttling {
            self.rng.range(1750.0, 1860.0)
        } else if idle {
            self.rng.range(210.0, 420.0)
        } else {
            self.rng.range(max_clock - 90.0, max_clock)
        };

        let power = if idle {
            self.rng.range(28_000.0, 45_000.0)
        } else if self.throttling {
            self.rng.range(300_000.0, 330_000.0)
        } else {
            self.rng.range(390_000.0, 448_000.0)
        };
        let pcie = crate::options::pcie_throughput_enabled();

        DynamicSample {
            ts_ms,
            util_pct: Some(util as f32),
            util_engine: None,
            mem_used_bytes: Some(self.vram_python as u64 + 700 * 1024 * 1024),
            power_mw: Some(power as u32),
            temp_c: Some(self.temp_c as f32),
            fan_pct: Some(self.fan_pct as f32),
            sm_clock_mhz: Some(clock as u32),
            mem_clock_mhz: Some(10_500),
            encoder_pct: Some(0.0),
            decoder_pct: Some(0.0),
            // The mock OBSERVES throttling by design (it scripts it) — always `Some`,
            // never the unobservable `None` (design §5.4: mock stays Some).
            throttle: Some(ThrottleReasons {
                thermal: self.throttling,
                ..Default::default()
            }),
            power_limit_mw: Some(450_000),
            // Like a real NVIDIA board: the link drops to Gen1 at idle (power management)
            // and runs at full Gen4 x16 under load — so the mock never trips the
            // degraded-link inference, which only judges a busy GPU.
            pcie_gen: Some(if idle { 1 } else { 4 }),
            pcie_width: Some(16),
            // GeForce has no ECC: absent, never zero.
            ecc_uncorrected: None,
            // Training is compute-bound: the memory controller runs at about half duty.
            mem_bw_util_pct: Some((util * 0.52) as f32),
            energy_mj: Some(self.energy.step(ts_ms, power as u32)),
            // P0 under load, P8 parked at idle.
            pstate: Some(if idle { 8 } else { 0 }),
            fan_rpm: Some((self.fan_pct * 30.0) as u32),
            // Hotspot runs ~8 °C over edge at idle and ~14 °C under load; the memory a
            // few degrees over edge.
            temp_junction_c: Some((self.temp_c + 8.0 + util * 0.06) as f32),
            temp_mem_c: Some((self.temp_c + 4.0 + util * 0.04) as f32),
            // Core voltage follows the V/F curve: ~1.05 V at boost, ~0.7 V parked.
            voltage_mv: Some((650.0 + clock * 0.16) as u32),
            // NVML's per-engine readings beyond enc/dec: the JPEG and optical-flow engines,
            // which a training run leaves idle.
            engines: Some(vec![
                EngineUtil {
                    name: "JPEG".into(),
                    pct: 0.0,
                },
                EngineUtil {
                    name: "OFA".into(),
                    pct: 0.0,
                },
            ]),
            ecc_corrected: None,
            retired_pages: None,
            retired_pages_pending: None,
            remapped_rows: None,
            // Resizable BAR off: the classic 256 MiB window, a sliver of it mapped.
            bar1_used_bytes: Some(if idle { 9 } else { 41 } * 1024 * 1024),
            bar1_total_bytes: Some(256 * 1024 * 1024),
            gtt_used_bytes: None,
            gtt_total_bytes: None,
            graphics_clock_mhz: Some(clock as u32),
            video_clock_mhz: Some(if idle { 555 } else { 1_950 }),
            // Off unless opted in (`--pcie-throughput`) — the mock says so the way the
            // real backend does; opted in, a training step's host↔device traffic.
            pcie_tx_kb_s: pcie.then_some((800.0 + util * 120.0) as u32),
            pcie_rx_kb_s: pcie.then_some((1_500.0 + util * 260.0) as u32),
            media_pct: None,
            rc6_pct: None,
            mig: None,
            nvlink: None,
            // A training run encodes nothing: zero sessions observed, so no fps/latency
            // average exists to show.
            encoder_sessions: Some(0),
            encoder_fps: None,
            encoder_latency_us: None,
            // The scripted throttle is thermal: the SW thermal slowdown counter holds the
            // clocks for the whole interval while it runs.
            clocks_event: Some(crate::model::ClocksEventTime {
                sw_power_cap_pct: Some(0.0),
                sync_boost_pct: Some(0.0),
                sw_thermal_pct: Some(if self.throttling { 100.0 } else { 0.0 }),
                hw_thermal_pct: Some(0.0),
                hw_power_brake_pct: Some(0.0),
            }),
            throttle_detail: Some(if self.throttling {
                vec!["SW thermal slowdown".into()]
            } else {
                Vec::new()
            }),
            // The driver's own carve-out on a 24 GiB board (the dev RTX 4090 Laptop
            // reserves 433 MiB of 16 GiB).
            mem_reserved_bytes: Some(433 * 1024 * 1024),
            // Distance to the 84 °C slowdown knee — negative while past it.
            temp_margin_c: Some((84.0 - self.temp_c) as f32),
            // A healthy link: no replays.
            pcie_replay_count: Some(0),
            // No desktop capture on a training box: zero sessions, nothing to average.
            fbc_sessions: Some(0),
            fbc_fps: None,
            fbc_latency_us: None,
            requested_clock_mhz: None,
            absence: (!pcie).then(|| {
                [
                    ("pcie_tx_kb_s", crate::absence::cause::OPT_IN),
                    ("pcie_rx_kb_s", crate::absence::cause::OPT_IN),
                ]
                .into_iter()
                .map(|(f, c)| (f.to_string(), c.to_string()))
                .collect()
            }),
        }
    }

    fn processes(&mut self) -> Vec<ProcessSample> {
        let idle = self.idle_until > self.tick;
        let first = self.first_ts.unwrap_or(0);
        vec![
            ProcessSample {
                pid: 4521,
                name: "python".into(),
                kind: ProcessKind::Compute,
                mem_bytes: Some(self.vram_python as u64),
                util_pct: Some(if idle { 1.0 } else { 96.0 }),
                // A dataloader pegging a few cores while the GPU works (more during an idle
                // gap, the CPU-bound stall fingerprint) — gives the CPU% column live coverage.
                cpu_pct: Some(if idle { 320.0 } else { 180.0 }),
                container: None,
                cmdline: Some("python train.py --config configs/llama-7b.yaml".into()),
                user: Some("alice".into()),
                // Launched before the session began — its start predates the first tick.
                start_ms: Some(first.saturating_sub(PREEXISTING_MS)),
                ppid: Some(4400),
                host_mem_bytes: Some(14 * GIB + 200 * 1024 * 1024),
                enc_pct: Some(0.0),
                dec_pct: Some(0.0),
                mem_bw_util_pct: Some(if idle { 0.0 } else { 47.0 }),
                gpu_sysmem_bytes: None,
                absence: None,
            },
            ProcessSample {
                pid: 1203,
                name: "Xorg".into(),
                kind: ProcessKind::Graphics,
                mem_bytes: Some(420 * 1024 * 1024),
                util_pct: Some(2.0),
                cpu_pct: Some(6.0),
                container: None,
                cmdline: None,
                user: Some("root".into()),
                start_ms: Some(first.saturating_sub(3 * PREEXISTING_MS)),
                ppid: Some(1150),
                host_mem_bytes: Some(180 * 1024 * 1024),
                enc_pct: Some(0.0),
                dec_pct: Some(0.0),
                mem_bw_util_pct: Some(1.0),
                gpu_sysmem_bytes: None,
                absence: None,
            },
        ]
    }
}

impl DesktopSim {
    fn step(&mut self, ts_ms: u64) -> DynamicSample {
        self.tick += 1;
        self.first_ts.get_or_insert(ts_ms);

        // ollama attaches/leaves on a cycle to exercise process lifecycle events.
        if self.tick >= self.ollama_toggle_at {
            self.ollama_present = !self.ollama_present;
            if self.ollama_present {
                self.ollama_started_ms = ts_ms;
            }
            let hold = if self.ollama_present { 70 } else { 50 };
            self.ollama_toggle_at = self.tick + hold + (self.rng.next() % 30);
        }

        let target = if self.ollama_present {
            self.rng.range(55.0, 92.0)
        } else {
            self.rng.range(3.0, 28.0)
        };
        self.util_level += (target - self.util_level) * 0.3;

        let used = if self.ollama_present {
            (12.4 * GIB as f64) + self.rng.range(-0.2, 0.2) * GIB as f64
        } else {
            1.1 * GIB as f64
        };

        DynamicSample {
            ts_ms,
            util_pct: Some(self.util_level as f32),
            util_engine: None,
            mem_used_bytes: Some(used as u64),
            power_mw: Some(if self.ollama_present { 248_000 } else { 41_000 }),
            temp_c: Some(if self.ollama_present { 71.0 } else { 44.0 }),
            fan_pct: Some(if self.ollama_present { 58.0 } else { 0.0 }),
            sm_clock_mhz: Some(if self.ollama_present { 2_390 } else { 350 }),
            mem_clock_mhz: None, // exercise the Option path: not every metric exists
            encoder_pct: None,
            decoder_pct: None,
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            // amdgpu mem_busy_percent: inference streams weights, so memory runs busy.
            mem_bw_util_pct: Some((self.util_level * 0.35) as f32),
            // No gpu_metrics behind the mock (the real backend's only energy source,
            // left unconverted there) and no NVML-style P-states.
            energy_mj: None,
            pstate: None,
            // Zero-RPM idle: the fans genuinely stop — a measured 0, not a missing value.
            fan_rpm: Some(if self.ollama_present { 1_650 } else { 0 }),
            temp_junction_c: Some(if self.ollama_present { 84.0 } else { 50.0 }),
            temp_mem_c: Some(if self.ollama_present { 78.0 } else { 48.0 }),
            voltage_mv: Some(if self.ollama_present { 1_050 } else { 750 }),
            engines: None,
            ecc_corrected: None,
            retired_pages: None,
            retired_pages_pending: None,
            remapped_rows: None,
            bar1_used_bytes: None,
            bar1_total_bytes: None,
            // Inference keeps a little in GTT (staging buffers) beside the VRAM.
            gtt_used_bytes: Some(if self.ollama_present { 412 } else { 96 } * 1024 * 1024),
            gtt_total_bytes: Some(16 * GIB),
            graphics_clock_mhz: None,
            video_clock_mhz: None,
            pcie_tx_kb_s: None,
            pcie_rx_kb_s: None,
            // VCN idle: nothing encodes or decodes in an LLM server.
            media_pct: Some(0.0),
            rc6_pct: None,
            mig: None,
            nvlink: None,
            encoder_sessions: None,
            encoder_fps: None,
            encoder_latency_us: None,
            clocks_event: None,
            // amdgpu names no finer limiter than the decoded buckets (as the real backend).
            throttle_detail: None,
            mem_reserved_bytes: None,
            temp_margin_c: None,
            pcie_replay_count: None,
            fbc_sessions: None,
            fbc_fps: None,
            fbc_latency_us: None,
            requested_clock_mhz: None,
            // Like the real backend: VCN is one combined figure, never split.
            absence: Some(
                [
                    ("encoder_pct", crate::absence::cause::COMBINED_IN_MEDIA),
                    ("decoder_pct", crate::absence::cause::COMBINED_IN_MEDIA),
                ]
                .into_iter()
                .map(|(f, c)| (f.to_string(), c.to_string()))
                .collect(),
            ),
        }
    }

    fn processes(&mut self) -> Vec<ProcessSample> {
        let mut v = vec![ProcessSample {
            pid: 980,
            name: "gnome-shell".into(),
            kind: ProcessKind::Graphics,
            mem_bytes: Some(610 * 1024 * 1024),
            util_pct: Some(3.0),
            cpu_pct: Some(12.0),
            container: None,
            cmdline: None,
            user: Some("alice".into()),
            start_ms: Some(self.first_ts.unwrap_or(0).saturating_sub(PREEXISTING_MS)),
            ppid: Some(950),
            host_mem_bytes: Some(420 * 1024 * 1024),
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        }];
        if self.ollama_present {
            v.push(ProcessSample {
                pid: 7777,
                name: "ollama".into(),
                kind: ProcessKind::Compute,
                mem_bytes: Some(11 * GIB + 350 * 1024 * 1024),
                util_pct: Some(74.0),
                // Runs in a container (the cluster-operator's "which pod" column) and burns a
                // core or so serving the model — gives both new columns mock coverage.
                cpu_pct: Some(140.0),
                container: Some("docker:3f2a9c1b4d5e".into()),
                cmdline: Some("ollama serve".into()),
                user: Some("ollama".into()),
                start_ms: Some(self.ollama_started_ms),
                ppid: Some(1),
                host_mem_bytes: Some(2 * GIB + 100 * 1024 * 1024),
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            });
        }
        v
    }
}

impl IntelSim {
    fn step(&mut self, ts_ms: u64) -> DynamicSample {
        self.tick += 1;
        self.first_ts.get_or_insert(ts_ms);

        // A transcode job runs ~25 min, then the box sits ~8 min before the next one —
        // long enough that the 8h demo narrates a handful of jobs, not a flood.
        if self.tick >= self.ffmpeg_toggle_at {
            if self.ffmpeg.is_some() {
                self.ffmpeg = None;
                self.ffmpeg_toggle_at = self.tick + 420 + self.rng.next() % 240;
            } else {
                self.ffmpeg = Some((self.next_pid, ts_ms));
                self.next_pid += 7;
                self.ffmpeg_toggle_at = self.tick + 1_300 + self.rng.next() % 400;
            }
        }
        // Blender renders a frame every so often: a burst on render + compute.
        if self.render_left == 0 && self.rng.next().is_multiple_of(200) {
            self.render_left = 40 + self.rng.next() % 80;
        }
        let rendering = self.render_left > 0;
        self.render_left = self.render_left.saturating_sub(1);
        let transcoding = self.ffmpeg.is_some();

        let mut busy = |on: bool, lo: f64, hi: f64, idle_hi: f64| {
            if on {
                self.rng.range(lo, hi)
            } else {
                self.rng.range(0.0, idle_hi)
            }
        };
        let target = [
            busy(rendering, 72.0, 96.0, 5.0), // render (the desktop composites on it)
            busy(transcoding, 3.0, 8.0, 1.0), // copy
            busy(transcoding, 55.0, 80.0, 0.0), // video
            busy(transcoding, 18.0, 34.0, 0.0), // video-enhance
            busy(rendering, 8.0, 24.0, 0.0),  // compute
        ];
        for (e, t) in self.engines.iter_mut().zip(target) {
            *e += (t - *e) * 0.5;
        }
        let (busiest, peak) =
            self.engines
                .iter()
                .enumerate()
                .fold(
                    (0, 0.0f64),
                    |(bi, bv), (i, &v)| {
                        if v > bv {
                            (i, v)
                        } else {
                            (bi, bv)
                        }
                    },
                );
        self.temp_c += (40.0 + peak * 0.32 - self.temp_c) * 0.05;

        DynamicSample {
            ts_ms,
            // The busiest engine is the headline, named — the real backend's convention
            // when it can see every fdinfo client.
            util_pct: Some(peak as f32),
            util_engine: Some(INTEL_ENGINES[busiest].into()),
            // i915 has no device-wide VRAM-used counter.
            mem_used_bytes: None,
            power_mw: Some((34_000.0 + peak * 1_300.0) as u32),
            temp_c: Some(self.temp_c as f32),
            // RPM only: i915 hwmon has no fan1_max to make a percentage from.
            fan_pct: None,
            sm_clock_mhz: Some(if peak > 10.0 { 2_250 } else { 300 }),
            mem_clock_mhz: None,
            encoder_pct: None,
            decoder_pct: None,
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: Some(190_000),
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: Some((900.0 + peak * 14.0) as u32),
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: Some(
                INTEL_ENGINES
                    .iter()
                    .zip(self.engines)
                    .map(|(name, pct)| EngineUtil {
                        name: (*name).into(),
                        pct: pct as f32,
                    })
                    .collect(),
            ),
            ecc_corrected: None,
            retired_pages: None,
            retired_pages_pending: None,
            remapped_rows: None,
            bar1_used_bytes: None,
            bar1_total_bytes: None,
            gtt_used_bytes: None,
            gtt_total_bytes: None,
            graphics_clock_mhz: None,
            video_clock_mhz: None,
            pcie_tx_kb_s: None,
            pcie_rx_kb_s: None,
            media_pct: None,
            // The GT sleeps whenever no engine has work.
            rc6_pct: Some((100.0 - peak).clamp(0.0, 100.0) as f32),
            mig: None,
            nvlink: None,
            encoder_sessions: None,
            encoder_fps: None,
            encoder_latency_us: None,
            clocks_event: None,
            throttle_detail: Some(Vec::new()),
            mem_reserved_bytes: None,
            temp_margin_c: None,
            pcie_replay_count: None,
            fbc_sessions: None,
            fbc_fps: None,
            fbc_latency_us: None,
            // The driver requests what the GT then runs at while it has work.
            requested_clock_mhz: Some(if peak > 10.0 { 2_250 } else { 300 }),
            absence: None,
        }
    }

    fn processes(&mut self) -> Vec<ProcessSample> {
        let first = self.first_ts.unwrap_or(0);
        let mut v = vec![ProcessSample {
            pid: 5310,
            name: "blender".into(),
            // Render-only activity: the Intel backend honestly cannot call it 3D or GPGPU.
            kind: ProcessKind::Unknown,
            mem_bytes: Some(3 * GIB + 200 * 1024 * 1024),
            // Per-process Intel util is the render engine only (as on real i915).
            util_pct: Some(self.engines[0] as f32),
            cpu_pct: Some(if self.render_left > 0 { 95.0 } else { 4.0 }),
            container: None,
            cmdline: Some("blender scenes/shot_040.blend".into()),
            user: Some("alice".into()),
            start_ms: Some(first.saturating_sub(PREEXISTING_MS / 2)),
            ppid: Some(5200),
            host_mem_bytes: Some(GIB + 800 * 1024 * 1024),
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        }];
        if let Some((pid, started)) = self.ffmpeg {
            v.push(ProcessSample {
                pid,
                name: "ffmpeg".into(),
                kind: ProcessKind::Graphics,
                mem_bytes: Some(420 * 1024 * 1024),
                util_pct: Some(1.5),
                cpu_pct: Some(38.0),
                container: None,
                cmdline: Some(
                    "ffmpeg -hwaccel qsv -i in/raw_0412.mov -c:v hevc_qsv out/0412.mp4".into(),
                ),
                user: Some("media".into()),
                start_ms: Some(started),
                ppid: Some(6000),
                host_mem_bytes: Some(240 * 1024 * 1024),
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            });
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two fresh backends stepped with the same timestamp sequence must produce identical
    /// frames — `gpuviewer demo` relies on this: the seeded story is reproducible, and any
    /// hidden wall-clock dependence in the sims (which would make the demo unrepeatable)
    /// fails here.
    #[test]
    fn tick_at_is_deterministic_across_instances() {
        let mut a = MockBackend::new();
        let mut b = MockBackend::new();
        for i in 0..500u64 {
            let ts = 1_700_000_000_000 + i * 1_000;
            let fa = a.tick_at(ts);
            let fb = b.tick_at(ts);
            assert_eq!(fa, fb, "frames diverged at tick {i}");
            assert_eq!(fa.len(), 3, "tick_at must cover EVERY mock device");
            for (_, sample, procs) in &fa {
                assert_eq!(sample.ts_ms, ts, "samples carry the synthetic timestamp");
                assert!(!procs.is_empty(), "mock devices always have processes");
            }
        }
    }

    /// `tick_at` and the live `refresh_dynamic` route through the same simulation step, so
    /// driving one backend via `tick_at` and another via the trait methods yields the same
    /// per-tick *state evolution* (only the timestamps differ — the live path stamps
    /// `now_ms()`). Throttling within 500 ticks proves the seeded story actually contains
    /// the throttle onset the demo scrolls back to.
    #[test]
    fn tick_at_drives_the_same_simulation_as_refresh_dynamic() {
        use crate::backend::GpuBackend;
        let mut seeded = MockBackend::new();
        let mut live = MockBackend::new();
        let train = live.devices()[0].clone();
        let mut seeded_throttled = false;
        for i in 0..500u64 {
            let frame = seeded.tick_at(i * 1_000);
            let (_, s, _) = &frame[0];
            let mut l = live.refresh_dynamic(&train).unwrap();
            // Same evolution apart from the clock: align it and compare everything else.
            // The energy counter integrates power over the ACTUAL clock, so it is
            // clock-dependent by design and aligned too (its own test pins its math).
            l.ts_ms = s.ts_ms;
            l.energy_mj = s.energy_mj;
            assert_eq!(*s, l, "sim state diverged at tick {i}");
            let _ = live.refresh_processes(&train).unwrap();
            seeded_throttled |= s.throttle.is_some_and(|t| t.any());
        }
        assert!(
            seeded_throttled,
            "500 ticks of the training sim must include a throttle episode"
        );
    }

    /// The simulated NVIDIA board's energy counter is what a real one is: monotonic, and
    /// its deltas are exactly the reported power integrated over the real time between
    /// samples (so "device energy while it ran" built on it is self-consistent).
    #[test]
    fn nvidia_energy_counter_integrates_the_reported_power() {
        let mut m = MockBackend::new();
        let mut prev: Option<DynamicSample> = None;
        let mut ts = 1_700_000_000_000u64;
        for i in 0..400u64 {
            // Uneven steps, like a backed-off collector: mostly 1s, every third 5s.
            ts += if i % 3 == 0 { 5_000 } else { 1_000 };
            let s = m.tick_at(ts).remove(0).1;
            let e = s.energy_mj.expect("the mock NVIDIA board reports energy");
            if let Some(p) = &prev {
                let pe = p.energy_mj.unwrap();
                assert!(e >= pe, "energy never runs backwards");
                let expect = u64::from(p.power_mw.unwrap()) * (s.ts_ms - p.ts_ms) / 1000;
                assert_eq!(e - pe, expect, "Δenergy = previous power × Δt at tick {i}");
            }
            prev = Some(s);
        }
    }

    #[test]
    fn nvidia_sim_fills_every_new_field_plausibly() {
        let mut m = MockBackend::new();
        let (mut saw_p0, mut saw_p8) = (false, false);
        for i in 0..400u64 {
            let s = m.tick_at(i * 1_000).remove(0).1;
            let util = s.util_pct.unwrap();
            match s.pstate {
                Some(0) => {
                    saw_p0 = true;
                    assert!(util > 50.0, "P0 only under load");
                }
                Some(8) => {
                    saw_p8 = true;
                    assert!(util < 10.0, "P8 only at idle");
                }
                other => panic!("unexpected pstate {other:?}"),
            }
            let edge = s.temp_c.unwrap();
            assert!(
                s.temp_junction_c.unwrap() > edge,
                "junction runs above edge"
            );
            assert!(s.temp_mem_c.unwrap() > edge);
            assert!((0.0..=100.0).contains(&s.mem_bw_util_pct.unwrap()));
            assert!((600..1_200).contains(&s.voltage_mv.unwrap()));
            assert!(s.fan_rpm.unwrap() > 0);
            let names: Vec<String> = s.engines.unwrap().into_iter().map(|e| e.name).collect();
            assert_eq!(names, ["JPEG", "OFA"], "NVML's per-engine readings");
        }
        assert!(saw_p0 && saw_p8, "both load and idle P-states occur");
    }

    /// Device 2 is the per-engine source: every tick carries all five named classes, the
    /// headline IS the busiest of them, and the transcode/render workloads both occur.
    #[test]
    fn intel_sim_reports_a_named_engine_split() {
        let mut m = MockBackend::new();
        let intel = m.devices()[2].clone();
        let info = m.static_info(&intel).unwrap();
        assert_eq!(info.vendor, Vendor::Intel);
        let (mut video_busy, mut render_busy, mut ffmpeg_pids) =
            (false, false, std::collections::BTreeSet::new());
        for i in 0..3_000u64 {
            let (_, s, procs) = m.tick_at(1_000_000 + i * 1_000).remove(2);
            let engines = s.engines.expect("intel sim exposes engines");
            let names: Vec<&str> = engines.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, INTEL_ENGINES);
            let max = engines.iter().map(|e| e.pct).fold(0.0f32, f32::max);
            assert_eq!(s.util_pct, Some(max), "headline is the busiest engine");
            let named = engines
                .iter()
                .find(|e| Some(e.name.as_str()) == s.util_engine.as_deref())
                .expect("util_engine names one of the engines");
            assert_eq!(named.pct, max);
            assert!(engines.iter().all(|e| (0.0..=100.0).contains(&e.pct)));
            video_busy |= engines[2].pct > 40.0;
            render_busy |= engines[0].pct > 60.0;
            assert_eq!(
                s.mem_used_bytes, None,
                "i915 has no device VRAM-used counter"
            );
            for p in &procs {
                assert!(p.user.is_some() && p.start_ms.is_some());
                if p.name == "ffmpeg" {
                    ffmpeg_pids.insert(p.pid);
                    assert!(p.start_ms.unwrap() >= 1_000_000, "a job starts in-session");
                }
            }
        }
        assert!(video_busy && render_busy);
        assert!(ffmpeg_pids.len() >= 2, "transcode jobs come and go");
    }

    /// Processes that predate the session carry an OS start time older than the first
    /// tick — never "started when gpuviewer did".
    #[test]
    fn preexisting_processes_start_before_the_session() {
        let mut m = MockBackend::new();
        let first_ts = 1_700_000_000_000;
        let frame = m.tick_at(first_ts);
        for (_, _, procs) in &frame {
            for p in procs {
                assert!(p.user.is_some(), "{} has an owner", p.name);
                assert!(
                    p.start_ms.unwrap() < first_ts,
                    "{} predates the session",
                    p.name
                );
            }
        }
    }
}
