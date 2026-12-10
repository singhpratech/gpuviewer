use std::time::{Duration, Instant};

use super::{device_id_for, iokit, ioreport, metal, parse, source_caveat, PROCESS_HINT};
use crate::backend::{BackendError, GpuBackend};
use crate::model::{now_ms, DeviceId, DynamicSample, ProcessSample, StaticInfo, Vendor};

/// How long a lost IOAccelerator entry (driver restart / GPU recovery) waits before
/// the next re-match attempt — a missing service must not cost an IOKit registry
/// walk on every tick.
const REMATCH_EVERY: Duration = Duration::from_secs(30);

/// Device-level Apple Silicon backend. One device — Apple Silicon machines have
/// exactly one GPU; there is no enumeration loop to get wrong.
pub struct AppleBackend {
    id: DeviceId,
    name: String,
    mem_total_bytes: Option<u64>,
    has_unified_memory: Option<bool>,
    /// Tier B: the accelerator entry, re-matched (rate-limited) if it disappears.
    accel: Option<iokit::Entry>,
    last_match: Instant,
    /// Whether Tier B answered at init — drives the static caveat wording.
    tier_b_live: bool,
    /// Tier C: `None` when IOReport or every GPU channel is unavailable here.
    ioreport: Option<ioreport::Sampler>,
}

impl AppleBackend {
    /// Failing init is a normal outcome (headless box without Metal, future lockdown):
    /// the registry logs and skips, and the mock fallback keeps the TUI rendering.
    /// Tier B/C failing is NOT an init failure — those tiers just read `None`.
    pub fn init() -> Result<Self, BackendError> {
        let m = metal::probe().ok_or_else(|| {
            BackendError::NoDevices(
                "no default Metal device (Metal is this backend's floor)".into(),
            )
        })?;
        // A Metal device with an unreadable name still renders — under a generic
        // name, with a per-boot-stable id derived from that same generic name.
        let name = m.name.unwrap_or_else(|| "Apple GPU".to_string());
        let accel = iokit::find_accelerator();
        let tier_b_live = accel.is_some();
        let ioreport = ioreport::Sampler::open(iokit::gpu_dvfs_mhz());
        Ok(Self {
            id: device_id_for(&name),
            name,
            mem_total_bytes: m.working_set_bytes,
            has_unified_memory: m.has_unified_memory,
            accel,
            last_match: Instant::now(),
            tier_b_live,
            ioreport,
        })
    }

    /// Metal's `hasUnifiedMemory` for this device, when readable. Exposed for the
    /// integrator's §5.4 caveat wiring: [`super::MEM_TOTAL_CAVEAT`]'s unified-memory
    /// wording is only honest when this is not `Some(false)` (Intel-era discrete
    /// parts; some paravirt guests) — the wording must follow the hardware's answer,
    /// not our assumption about it.
    pub fn unified_memory(&self) -> Option<bool> {
        self.has_unified_memory
    }

    /// Which private tiers answered at init: `(tier_b, tier_c)`.
    pub fn private_tiers_live(&self) -> (bool, bool) {
        (self.tier_b_live, self.ioreport.is_some())
    }

    /// The raw `PerformanceStatistics` number pairs this tick, for ground-truth
    /// logging (the macOS CI test prints them in the `stat|` fixture form).
    pub(crate) fn raw_perf_stats(&mut self) -> Option<Vec<(String, f64)>> {
        self.accel_entry()?.perf_stat_pairs()
    }

    fn accel_entry(&mut self) -> Option<&iokit::Entry> {
        if self.accel.is_none() && self.last_match.elapsed() >= REMATCH_EVERY {
            self.last_match = Instant::now();
            self.accel = iokit::find_accelerator();
        }
        self.accel.as_ref()
    }

    /// This tick's Tier B statistics. A read failure drops the entry (it is
    /// re-matched later) and reads `None` — never a stale or zero value.
    fn tier_b(&mut self) -> Option<parse::PerfStats> {
        match self.raw_perf_stats() {
            Some(pairs) => Some(parse::perf_stats_from_pairs(&pairs)),
            None => {
                if self.accel.take().is_some() {
                    self.last_match = Instant::now();
                }
                None
            }
        }
    }

    fn check(&self, dev: &DeviceId) -> Result<(), BackendError> {
        if *dev == self.id {
            Ok(())
        } else {
            Err(BackendError::DeviceNotFound(dev.clone()))
        }
    }
}

impl GpuBackend for AppleBackend {
    fn name(&self) -> &'static str {
        "apple"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        vec![self.id.clone()]
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        self.check(dev)?;
        let (tier_b, tier_c) = self.private_tiers_live();
        Ok(StaticInfo {
            id: self.id.clone(),
            vendor: Vendor::Apple,
            name: self.name.clone(),
            backend: "apple".into(),
            // Working-set budget, NOT total VRAM — labeled by source_caveat below,
            // which the TUI/report render next to this number (§5.4).
            mem_total_bytes: self.mem_total_bytes,
            power_limit_mw: None,
            // Tier C's DVFS table max — only when Tier C (which pairs with it) is live.
            max_sm_clock_mhz: self.ioreport.as_ref().and_then(|s| s.max_clock_mhz()),
            // Apple exposes no public slowdown threshold (and no temperature).
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: Some(PROCESS_HINT.to_string()),
            // The §4.1 mandatory mem-total label, worded per the hardware's own
            // unified-memory answer, plus — whenever Tier B or C answered here —
            // SOURCE_CAVEAT, the memory-used label, and the unverified note (§4.3).
            source_caveat: Some(source_caveat(self.has_unified_memory, tier_b, tier_c)),
            // Apple Silicon GPUs are on-die: there is no PCIe link to describe.
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        })
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        self.check(dev)?;
        let b = self.tier_b();
        let c = self.ioreport.as_mut().and_then(|s| s.sample());
        let t = parse::combine(b.as_ref(), c.as_ref());
        let causes = parse::absence_causes(b.as_ref(), self.ioreport.is_some(), c.as_ref(), &t);
        let mut sample = DynamicSample {
            ts_ms: now_ms(),
            // Tier B `Device Utilization %`, else Tier C GPUPH residency (§4.2).
            util_pct: t.util_pct,
            util_engine: None, // device-wide util — no headline engine
            // GPU in-use unified memory (Tier B), NOT VRAM — labeled in source_caveat.
            mem_used_bytes: t.mem_used_bytes,
            // Energy-model approximation from Tier C energy deltas.
            power_mw: t.power_mw,
            temp_c: None,  // no public source; SMC keys private + per-chip churn (§4.4)
            fan_pct: None, // often fanless; same SMC story (§4.4)
            sm_clock_mhz: t.sm_clock_mhz,
            mem_clock_mhz: None, // unified memory: no separately clocked VRAM to report
            encoder_pct: None,
            decoder_pct: None,
            // Throttle is UNOBSERVABLE here — `None` is the §5.4 spelling of that.
            // An all-false struct would read as a fact-grade "not throttling": a
            // fabricated negative this source has no basis to assert.
            throttle: None,
            power_limit_mw: None,
            pcie_gen: None, // on-die GPU: no PCIe link
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            // Deliberately None: the IOReport energy delta is turned into power above,
            // and a fabricated cumulative counter would invite per-process claims.
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            // Tier B Renderer / Tiler split, each only when its own key read.
            engines: t.engines,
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
            rc6_pct: None,
            mig: None,
            nvlink: None,
            encoder_sessions: None,
            encoder_fps: None,
            encoder_latency_us: None,
            clocks_event: None,
            throttle_detail: None,
            mem_reserved_bytes: None,
            temp_margin_c: None,
            pcie_replay_count: None,
            fbc_sessions: None,
            fbc_fps: None,
            fbc_latency_us: None,
            requested_clock_mhz: None,
            absence: None,
        };
        // Name the tier that did not answer — never "the tier is off" while it is live.
        for (field, code) in causes {
            sample.note_absent(field, code);
        }
        Ok(sample)
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        self.check(dev)?;
        // Empty BY OS PROHIBITION, not by failure — PROCESS_HINT (in static_info)
        // is the explanation the UI must show instead of an empty pane (§4.2).
        Ok(Vec::new())
    }
}
