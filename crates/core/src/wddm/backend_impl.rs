use super::adapters::{self, AdapterInfo};
use super::{os_process_name, pdh};
use crate::backend::{BackendError, GpuBackend};
use crate::model::{now_ms, DeviceId, DynamicSample, ProcessKind, ProcessSample, StaticInfo};

pub struct WddmBackend {
    /// (adapter, persistent id) established at init. The LUID inside `AdapterInfo`
    /// is the session-scoped PDH/D3DKMT join key; the `DeviceId` is the persistent
    /// identity (PCI BDF, or the non-deduping `wddm:` synthetic fallback).
    devs: Vec<(AdapterInfo, DeviceId)>,
}

impl WddmBackend {
    pub fn init() -> Result<Self, BackendError> {
        let infos = adapters::enumerate();
        if infos.is_empty() {
            // Normal on GPU-less machines (CI runners, some VMs): only software
            // adapters (or none) exist. Backend skipped, mock fallback covers the UI.
            return Err(BackendError::NoDevices(
                "no hardware DXGI adapters (software/WARP only)".into(),
            ));
        }
        // Touch the shared PDH query once at init so the first Engine tick is the
        // *second* collection and rate counters can already produce values.
        let _ = pdh::shared().snapshot(now_ms());
        let devs = infos
            .into_iter()
            .map(|a| {
                let id = DeviceId(a.pci_bdf.clone().unwrap_or_else(|| {
                    adapters::synthetic_device_id(a.vendor_id, a.device_id, a.ordinal)
                }));
                (a, id)
            })
            .collect();
        Ok(Self { devs })
    }

    fn adapter_of(&self, dev: &DeviceId) -> Result<&AdapterInfo, BackendError> {
        self.devs
            .iter()
            .find(|(_, id)| id == dev)
            .map(|(a, _)| a)
            .ok_or_else(|| BackendError::DeviceNotFound(dev.clone()))
    }
}

impl GpuBackend for WddmBackend {
    fn name(&self) -> &'static str {
        "wddm"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        self.devs.iter().map(|(_, id)| id.clone()).collect()
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        let a = self.adapter_of(dev)?;
        // §2.7-analog hint for this backend: with no GPU Engine PDH object there is
        // no per-process attribution at all — say why the table is empty up front.
        let process_hint = if pdh::shared().engine_object_present() {
            None
        } else {
            Some(
                "per-process GPU stats unavailable: no WDDM 2.0 GPU/driver \
                     (Windows exposes them via GPU performance counters)"
                    .into(),
            )
        };
        Ok(StaticInfo {
            id: dev.clone(),
            vendor: adapters::vendor_of(a.vendor_id),
            name: if a.name.is_empty() {
                "WDDM adapter".into()
            } else {
                a.name.clone()
            },
            backend: "wddm".into(),
            // DXGI DedicatedVideoMemory. On iGPU/UMA adapters a dedicated segment of
            // 0 is normal — but reporting Some(0) as "total VRAM" would turn every
            // usage percentage into a division-by-zero lie, so 0 maps to None until
            // the model can carry the shared budget (AdapterInfo.shared_system_bytes)
            // as the separately-labeled number it must be (§3.4: never sum them).
            mem_total_bytes: (a.dedicated_video_bytes > 0).then_some(a.dedicated_video_bytes),
            // No public API without vendor SDKs (§3.4) — same story as the dynamic
            // power/temp/clock fields below.
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            // DXCore DriverVersion is a follow-up (§3.4); DXGI has no driver version.
            driver_version: None,
            process_hint,
            // §3.4/§5.4: the mandatory honesty label for this source's headline —
            // utilization is the busiest single engine's scheduler duty-cycle (the
            // per-tick engine name rides in DynamicSample::util_engine). Temperature,
            // fan RPM and memory clock come from D3DKMT ADAPTERPERFDATA where the
            // driver implements it (2026-12-09 addendum to §3.6); power and the core
            // clock have no public watt/MHz source on Windows.
            source_caveat: Some(
                "utilization is the busiest engine's WDDM scheduler (VidSch) \
                     duty-cycle, not whole-GPU capacity; temperature/fan/memory clock \
                     come from the driver's D3DKMT performance data when it reports \
                     them, and Windows has no public power or core-clock source"
                    .into(),
            ),
            // No public PCIe link API through the OS GPU surfaces (§3.4).
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        })
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let a = self.adapter_of(dev)?;
        // PDH unavailable / first sample / GPU-less: every PDH-sourced field is None.
        // Absence is a normal outcome, never an Err (the device did not fall off the
        // bus — we just cannot observe it this tick).
        let snap = pdh::shared().snapshot(now_ms()).unwrap_or_default();
        let (high, low) = (a.luid_high, a.luid_low);

        // Busiest-single-engine headline — scheduler (VidSch) duty-cycle, labeled by
        // the static source_caveat and deliberately Task-Manager-comparable. The
        // busiest engine's *name* travels with the number (util_engine) so the UI
        // can say WHICH engine made the claim: "Copy 97%" ≠ "3D 97%".
        let headline = pdh::device_util(&snap.engine_util, high, low);
        // D3DKMT ADAPTERPERFDATA (2026-12-09 §3.6 addendum): temperature, fan RPM and
        // memory clock without admin, where the driver implements the query.
        let perf = adapters::decode_perf(adapters::perf_data(high, low).as_ref());

        let mut sample = DynamicSample {
            ts_ms: now_ms(),
            util_pct: headline.as_ref().map(|h| h.pct as f32),
            util_engine: headline.map(|h| h.engtype),
            // Adapter-level Dedicated Usage: the VidMm number (KB4490156). NEVER
            // QueryVideoMemoryInfo — that is the calling process's own view (§3.4).
            mem_used_bytes: pdh::adapter_bytes(&snap.adapter_dedicated, high, low),
            // ADAPTERPERFDATA reports power only as tenths of a percent of an
            // unstated maximum — not watts, so not converted (no TDP source).
            power_mw: None,
            temp_c: perf.temp_c,
            // RPM only; a percent would need the commanded duty, which it lacks.
            fan_pct: None,
            // No public core-clock source (ADAPTERPERFDATA carries memory only).
            sm_clock_mhz: None,
            mem_clock_mhz: perf.mem_clock_mhz,
            // Per-engtype busy% — engtype names are an open set matched by name; a
            // GPU without that engine type yields None, not 0 (§3.4).
            encoder_pct: pdh::engtype_util(&snap.engine_util, high, low, "VideoEncode")
                .map(|v| v as f32),
            decoder_pct: pdh::engtype_util(&snap.engine_util, high, low, "VideoDecode")
                .map(|v| v as f32),
            // This source cannot observe throttling — `None` is the §5.4 spelling of
            // "unobserved". An all-false struct here would be a fabricated negative
            // ("not throttling" asserted as fact), which this model change exists to
            // make unrepresentable.
            throttle: None,
            // Same §3.6 story: no public power-limit / PCIe-link / ECC source here.
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: perf.fan_rpm,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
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
        for (field, code) in perf.causes {
            sample.note_absent(field, code);
        }
        Ok(sample)
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        let a = self.adapter_of(dev)?;
        let snap = pdh::shared().snapshot(now_ms()).unwrap_or_default();
        let (high, low) = (a.luid_high, a.luid_low);

        // Join GPU Engine (util) and GPU Process Memory (dedicated bytes) by pid on
        // this LUID. Shared Usage is in the snapshot for the UI's dedicated-vs-shared
        // split, but is NEVER added into mem_bytes (§2.4).
        let util = pdh::per_pid_util(&snap.engine_util, high, low);
        let mem = pdh::per_pid_bytes(&snap.proc_dedicated, high, low);

        let mut pids: Vec<u32> = util.keys().chain(mem.keys()).copied().collect();
        pids.sort_unstable();
        pids.dedup();

        Ok(pids
            .into_iter()
            .map(|pid| {
                let u = util.get(&pid);
                ProcessSample {
                    pid,
                    name: os_process_name(pid),
                    // PDH does not distinguish compute from graphics clients; a
                    // Compute/Cuda engtype upgrades to Compute as a heuristic only
                    // (§3.5). Everything else is honestly Unknown.
                    kind: if u.is_some_and(|u| u.compute_hint) {
                        ProcessKind::Compute
                    } else {
                        ProcessKind::Unknown
                    },
                    mem_bytes: mem.get(&pid).copied(),
                    // Max-across-engines, scheduler duty-cycle (module docs). A pid
                    // seen only by the memory counters has no engine instance yet:
                    // util unknown, not 0.
                    util_pct: u.map(|u| u.pct as f32),
                    // No /proc on Windows: both honestly None (§3.5).
                    cpu_pct: None,
                    container: None,
                    cmdline: None,
                    user: None,
                    // From the process handle — the unit proc_signal's recycled-pid
                    // guard compares against.
                    start_ms: crate::proc_signal::start_ms(pid),
                    ppid: None,
                    host_mem_bytes: None,
                    enc_pct: None,
                    dec_pct: None,
                    mem_bw_util_pct: None,
                    gpu_sysmem_bytes: None,
                    absence: None,
                }
            })
            .collect())
    }
}
