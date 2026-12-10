use crate::model::Vendor;

/// Everything the backend needs about one DXGI adapter — pure data, any OS.
#[derive(Clone, Debug, PartialEq)]
pub struct AdapterInfo {
    /// DXGI enumeration ordinal (only used in the synthetic-id fallback).
    pub ordinal: u32,
    /// `DXGI_ADAPTER_DESC1.Description`.
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// Adapter LUID — the in-session join key for PDH instances and D3DKMT.
    /// Session-scoped (changes on reboot/driver update): NEVER persisted as identity.
    pub luid_high: i32,
    pub luid_low: u32,
    /// `DedicatedVideoMemory` — real VRAM on discrete boards; on iGPU/UMA a small
    /// carve-out (~0 is normal) that must not be summed with the shared budget.
    pub dedicated_video_bytes: u64,
    /// `SharedSystemMemory` — the UMA/shared budget, carried separately so the UI can
    /// label it as such (never folded into "VRAM total", §3.4).
    pub shared_system_bytes: u64,
    /// Normalized PCI BDF (`"0000:bb:dd.f"`) from D3DKMT `ADAPTERADDRESS`, when the
    /// thunk worked. `None` → the synthetic-id fallback (which refuses to dedupe).
    pub pci_bdf: Option<String>,
}

/// PCI vendor-id → vendor. Pure, tested on any OS. Unknown ids (including 0x1414
/// Microsoft, whose software adapters are skipped before this is ever consulted) map
/// to `Unknown` — which renders as the honest generic "GPU".
pub fn vendor_of(vendor_id: u32) -> Vendor {
    match vendor_id {
        0x10DE => Vendor::Nvidia,
        0x1002 => Vendor::Amd,
        0x8086 => Vendor::Intel,
        _ => Vendor::Unknown,
    }
}

/// Format a D3DKMT `ADAPTERADDRESS` as the normalized BDF the whole tool keys on:
/// `"0000:bb:dd.f"`, lowercase hex. The struct has no PCI-domain field — client
/// Windows is effectively always domain 0 (§2.5), hence the literal `0000`. This is
/// byte-compatible with what `normalize_pci_id` produces from NVML's
/// 8-hex-digit-domain form, which is exactly what makes first-wins dedupe work.
///
/// Out-of-range parts (bus > 0xff, device > 0x1f, function > 7 — not expressible in a
/// PCI BDF) mean the thunk returned something we do not understand: `None`, so the
/// caller falls back to the synthetic id instead of fabricating a plausible-looking
/// address that might wrongly dedupe against a real device.
pub fn bdf_string(bus: u32, device: u32, function: u32) -> Option<String> {
    if bus > 0xFF || device > 0x1F || function > 0x7 {
        return None;
    }
    Some(format!("0000:{bus:02x}:{device:02x}.{function:x}"))
}

/// Fallback `DeviceId` when the D3DKMT address query fails (§3.1):
/// `wddm:<vendor>:<device>:<ordinal>`. The `wddm:` prefix is not hex, so
/// `normalize_pci_id` correctly refuses to dedupe it — listing a device twice beats
/// wrongly merging two. Stable within a session only; good enough for a degraded
/// "device-level only with synthetic id" state.
pub fn synthetic_device_id(vendor_id: u32, device_id: u32, ordinal: u32) -> String {
    format!("wddm:{vendor_id:04x}:{device_id:04x}:{ordinal}")
}

/// The raw fields of one `D3DKMT_ADAPTER_PERFDATA` answer (d3dkmthk.h, WDDM 2.4+)
/// gpuviewer reads, plus `MaxFanRPM` from `D3DKMT_ADAPTER_PERFDATACAPS` when that
/// query answered. Units are the header's: `Temperature` deci-°C, `MemoryFrequency`
/// Hz. `Power` (tenths of a percent of an UNSTATED maximum — not watts) is
/// deliberately not carried: converting it would need a TDP no API gives us.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfData {
    pub temperature_deci_c: u32,
    pub fan_rpm: u32,
    pub memory_frequency_hz: u64,
    pub max_fan_rpm: Option<u32>,
}

/// What one ADAPTERPERFDATA answer means for the sample, plus the observed absence
/// causes (absence.rs) for what it could not say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PerfReading {
    pub temp_c: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub mem_clock_mhz: Option<u32>,
    pub causes: Vec<(&'static str, &'static str)>,
}

/// Decode an ADAPTERPERFDATA answer (`None` = the driver did not answer the query).
///
/// Drivers that implement the query only partly leave fields at 0, and a 0 there is
/// "unreported", not a measurement: 0.0 °C is not a GPU temperature and 0 Hz is not
/// a memory clock. The one real zero is a fan stopped at idle (zero-RPM boards) —
/// trusted only when the caps query reports a fan (`MaxFanRPM` > 0). Out-of-range
/// values (a sign-flipped or garbage word) are refused, never clamped.
pub fn decode_perf(p: Option<&PerfData>) -> PerfReading {
    use crate::absence::cause;
    let mut r = PerfReading::default();
    let Some(p) = p else {
        for f in ["temp_c", "fan_rpm", "mem_clock_mhz"] {
            r.causes.push((f, cause::PERFDATA_UNAVAILABLE));
        }
        return r;
    };
    if p.temperature_deci_c == 0 {
        r.causes.push(("temp_c", cause::PERFDATA_ZERO));
    } else {
        let c = p.temperature_deci_c as f32 / 10.0;
        r.temp_c = (c > 0.0 && c < 150.0).then_some(c);
    }
    let has_fan = p.max_fan_rpm.is_some_and(|m| m > 0);
    if p.fan_rpm == 0 && !has_fan {
        r.causes.push(("fan_rpm", cause::PERFDATA_ZERO));
    } else {
        r.fan_rpm = (p.fan_rpm < 30_000).then_some(p.fan_rpm);
    }
    if p.memory_frequency_hz == 0 {
        r.causes.push(("mem_clock_mhz", cause::PERFDATA_ZERO));
    } else {
        // Saturating: a garbage u64::MAX must be refused below, not overflow here.
        let mhz = p.memory_frequency_hz.saturating_add(500_000) / 1_000_000;
        r.mem_clock_mhz = u32::try_from(mhz)
            .ok()
            .filter(|&m| (1..=100_000).contains(&m));
    }
    r
}

#[cfg(target_os = "windows")]
pub use windows_impl::{enumerate, perf_data};

#[cfg(target_os = "windows")]
mod windows_impl {
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };

    use super::{bdf_string, AdapterInfo};

    /// Enumerate hardware adapters: `CreateDXGIFactory1` → `EnumAdapters1` until
    /// `DXGI_ERROR_NOT_FOUND` → `GetDesc1` (§3.1). Software adapters (WARP /
    /// Microsoft Basic Render) are skipped — they are not GPUs and monitoring them
    /// would be noise. Empty on any failure: a machine where DXGI cannot enumerate
    /// is a machine where this backend honestly has nothing to show.
    pub fn enumerate() -> Vec<AdapterInfo> {
        // SAFETY: no arguments; the returned COM pointer is owned by the wrapper.
        let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for ordinal in 0.. {
            // Any enumeration error ends the loop: DXGI_ERROR_NOT_FOUND is the
            // documented terminator, and anything else means no further adapters
            // are reachable either.
            // SAFETY: `factory` is a live COM object; any ordinal is valid input
            // (out-of-range returns DXGI_ERROR_NOT_FOUND).
            let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(ordinal) } {
                Ok(a) => a,
                Err(_) => break,
            };
            // SAFETY: `adapter` is a live COM object; the descriptor is returned by value.
            let desc = match unsafe { adapter.GetDesc1() } {
                Ok(d) => d,
                Err(_) => continue,
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = {
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                String::from_utf16_lossy(&desc.Description[..len])
            };
            out.push(AdapterInfo {
                ordinal,
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                luid_high: desc.AdapterLuid.HighPart,
                luid_low: desc.AdapterLuid.LowPart,
                dedicated_video_bytes: desc.DedicatedVideoMemory as u64,
                shared_system_bytes: desc.SharedSystemMemory as u64,
                pci_bdf: pci_bdf_of(desc.AdapterLuid),
            });
        }
        out
    }

    /// LUID → PCI BDF via the WDK-documented gdi32 thunks (Windows 8+, §3.3):
    /// `D3DKMTOpenAdapterFromLuid` → `D3DKMTQueryAdapterInfo(ADAPTERADDRESS)` →
    /// `D3DKMTCloseAdapter`. This is the least-contractual API in the chain, so it is
    /// isolated here and every failure degrades to `None` (synthetic id), never a
    /// crash. `D3DKMTQueryStatistics` is "Reserved for system use" — never used.
    fn pci_bdf_of(luid: LUID) -> Option<String> {
        use windows::Wdk::Graphics::Direct3D::{
            D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
            D3DKMT_ADAPTERADDRESS, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID,
            D3DKMT_QUERYADAPTERINFO, KMTQAITYPE_ADAPTERADDRESS,
        };

        let mut open = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: luid,
            hAdapter: 0,
        };
        // SAFETY: `open` is a fully initialized struct the call reads and writes.
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
            return None;
        }
        let mut addr = D3DKMT_ADAPTERADDRESS::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: open.hAdapter,
            Type: KMTQAITYPE_ADAPTERADDRESS,
            pPrivateDriverData: &mut addr as *mut _ as *mut core::ffi::c_void,
            PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTERADDRESS>() as u32,
        };
        // SAFETY: `pPrivateDriverData` points at `addr`, alive for the call, and
        // `PrivateDriverDataSize` is exactly its size.
        let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        };
        // Best-effort close: a leak of one kernel adapter handle is survivable; a
        // panic here is not.
        // SAFETY: closes the handle opened above, exactly once.
        let _ = unsafe { D3DKMTCloseAdapter(&close) };
        if status.is_err() {
            return None;
        }
        bdf_string(addr.BusNumber, addr.DeviceNumber, addr.FunctionNumber)
    }

    /// `D3DKMTQueryAdapterInfo(ADAPTERPERFDATA)` (+ `_CAPS` for the fan maximum) for
    /// the adapter `luid`, physical adapter 0. Documented in the WDK's d3dkmthk.h
    /// (WDDM 2.4+, Windows 10 1803+), readable WITHOUT admin — the same source Task
    /// Manager's GPU temperature uses. Drivers are free not to implement it: any
    /// failure is `None` (the caller says so), never a crash. The handle is opened and
    /// closed per call: adapter handles go stale across a driver restart, and two
    /// kernel round-trips per tick are cheap next to a PDH collection.
    pub fn perf_data(luid_high: i32, luid_low: u32) -> Option<super::PerfData> {
        use windows::Wdk::Graphics::Direct3D::{
            D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
            D3DKMT_ADAPTER_PERFDATA, D3DKMT_ADAPTER_PERFDATACAPS, D3DKMT_CLOSEADAPTER,
            D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO, KMTQAITYPE_ADAPTERPERFDATA,
            KMTQAITYPE_ADAPTERPERFDATA_CAPS,
        };

        let mut open = D3DKMT_OPENADAPTERFROMLUID {
            AdapterLuid: LUID {
                LowPart: luid_low,
                HighPart: luid_high,
            },
            hAdapter: 0,
        };
        // SAFETY: `open` is a fully initialized struct the call reads and writes.
        if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
            return None;
        }
        // PhysicalAdapterIndex 0 (in): the first physical adapter of a linked chain.
        let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: open.hAdapter,
            Type: KMTQAITYPE_ADAPTERPERFDATA,
            pPrivateDriverData: &mut perf as *mut _ as *mut core::ffi::c_void,
            PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
        };
        // SAFETY: `pPrivateDriverData` points at `perf`, alive for the call, and
        // `PrivateDriverDataSize` is exactly its size (the windows crate's repr(C)
        // mirror of the d3dkmthk.h struct).
        let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
        let mut caps = D3DKMT_ADAPTER_PERFDATACAPS::default();
        let mut caps_query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: open.hAdapter,
            Type: KMTQAITYPE_ADAPTERPERFDATA_CAPS,
            pPrivateDriverData: &mut caps as *mut _ as *mut core::ffi::c_void,
            PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATACAPS>() as u32,
        };
        // SAFETY: as above — `caps` is alive for the call and the size is exact.
        let caps_status = unsafe { D3DKMTQueryAdapterInfo(&mut caps_query) };
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: open.hAdapter,
        };
        // Best-effort close — see pci_bdf_of.
        // SAFETY: closes the handle opened above, exactly once.
        let _ = unsafe { D3DKMTCloseAdapter(&close) };
        if status.is_err() {
            return None;
        }
        Some(super::PerfData {
            temperature_deci_c: perf.Temperature,
            fan_rpm: perf.FanRPM,
            memory_frequency_hz: perf.MemoryFrequency,
            max_fan_rpm: caps_status.is_ok().then_some(caps.MaxFanRPM),
        })
    }
}
