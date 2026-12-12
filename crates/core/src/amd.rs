//! AMD Linux backend — hand-rolled `std::fs` readers over sysfs/hwmon/fdinfo. No library
//! linkage at all: librocm_smi64 is explicitly off the table (soname churn broke btop
//! twice — btop #774) and libdrm ioctls are unnecessary for everything v1 needs.
//!
//! Per the domain rules in CLAUDE.md:
//! - Every path derives from a root-dir parameter (`with_root`), so the whole backend runs
//!   against committed fixture trees; `init()` is just `with_root("/")`.
//! - A missing file or unparsable value is `None`, never a failure — an APU without hwmon
//!   or `pp_dpm_*` tables is a normal device, not a broken one (Intel-iGPU-style absence).
//! - Throttle bits live in the `gpu_metrics` binary struct, which is versioned (v1_0–v1_9
//!   dGPU with MI300 churn per release, v2_0–v2_4 APU, v3_0 newer APU) with per-version
//!   field offsets AND units, and therefore needs per-version decoders backed by
//!   fixtures. `decode_gpu_metrics_throttle` parses it directly off the sysfs
//!   blob (offsets derived from the in-tree kernel header — see that function). A blob that
//!   is absent, truncated, of an unknown revision, or whose self-declared `structure_size`
//!   is inconsistent decodes to `None`: that source is unobservable, and an asserted
//!   all-false would fabricate an "observed: not throttling" fact (§5.4) from bytes we
//!   never understood.
//! - Only SMU-backed sysfs is polled (`gpu_busy_percent`, hwmon) — never GRBM registers,
//!   whose polling breaks GFXOFF (the monitor must not change what it measures).
//! - Per-process attribution is DRM fdinfo (kernel 5.14+, standardized 5.19+): cumulative
//!   per-engine busy-ns → delta over wall time = util%; `drm-pdev` ties a client to a
//!   device; keys missing on older kernels degrade to `None` fields, never lost processes.
//!   Other users' fdinfo needs root/CAP_SYS_PTRACE, so unprivileged runs carry an honest
//!   "your processes only" `process_hint` instead of pretending the list is complete.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::absence::cause;
use crate::backend::{BackendError, GpuBackend};
use crate::model::{
    now_ms, DeviceId, DeviceLimits, DynamicSample, ProcessKind, ProcessSample, StaticInfo,
    ThrottleReasons, Vendor,
};

mod fdinfo;
use fdinfo::*;

mod board;
pub use board::*;

mod gpu_metrics;
pub use gpu_metrics::*;

/// Read a sysfs file and parse its trimmed contents; absent file or bad value → `None`.
fn read_parse<T: std::str::FromStr>(path: &Path) -> Option<T> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Read a sysfs file as a trimmed string; absent file → `None`.
fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Read a sysfs PCI id ("0x744c\n" → "744c", lowercased). An empty file is not an id —
/// `None`, so the name fallback says "AMD GPU" rather than "AMD GPU [1002:]".
fn read_hex_id(path: &Path) -> Option<String> {
    let s = read_trim(path)?;
    let s = s.strip_prefix("0x").unwrap_or(&s).to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

/// MHz of one `pp_dpm_*` table line ("1: 1138Mhz *"). The unit's casing varies across
/// kernels ("Mhz"/"MHz"), so only the leading digits after the colon are trusted.
fn dpm_line_mhz(line: &str) -> Option<u32> {
    let after = line.split(':').nth(1)?.trim_start();
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// The '*'-marked level of a DPM table is the currently selected one.
fn dpm_current_mhz(table: &str) -> Option<u32> {
    table
        .lines()
        .find(|l| l.contains('*'))
        .and_then(dpm_line_mhz)
}

/// Levels are listed ascending — the last line is the hardware maximum.
fn dpm_max_mhz(table: &str) -> Option<u32> {
    table
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .and_then(dpm_line_mhz)
}

/// Which hwmon temperature channel `temp_c` reports. amdgpu's channel meanings are fixed
/// and labeled (amdgpu_pm.c: temp1 = "edge", temp2 = "junction", temp3 = "mem"), but not
/// every ASIC exposes every channel: MI300 has NO edge channel at all (junction + mem
/// only), so an edge-only lookup reported `None` despite a real junction reading — the
/// honesty contract violated in the Some-reported-as-None direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TempSensor {
    /// The "edge"-labeled die-edge sensor every vendor tool headlines.
    Edge,
    /// The "junction" (hotspot) sensor — a real reading, but it runs hotter than edge, so
    /// choosing it is surfaced as a caveat rather than left to be compared with edge temps.
    Junction,
    /// `temp1_input` with no label file at all: amdgpu's edge channel by the fixed channel
    /// order, but unconfirmed by a label — surfaced as such.
    Temp1Unlabeled,
}

impl TempSensor {
    /// The `StaticInfo::source_caveat` honesty label naming the chosen sensor whenever it
    /// is not the edge-labeled one. Edge is the default reading and needs no label.
    fn caveat(self) -> Option<&'static str> {
        match self {
            TempSensor::Edge => None,
            TempSensor::Junction => Some(
                "temp is the junction (hotspot) sensor: this device has no edge sensor, and junction reads hotter than edge",
            ),
            TempSensor::Temp1Unlabeled => {
                Some("temp is unlabeled hwmon temp1 (amdgpu's edge channel by channel order)")
            }
        }
    }
}

/// hwmon temps are MILLI-degrees C → °C, from the channel [`pick_temp`] chooses.
fn temp_c(hwmon: &Path) -> Option<f32> {
    let (_, millic) = pick_temp(hwmon)?;
    Some(millic as f32 / 1000.0)
}

/// The fallback chain edge → junction → unlabeled temp1. Edge first: junction/mem run
/// hotter and would overstate. Junction next: on edge-less devices (MI300) it is the only
/// die temperature, and an honest Some beats a false None — the caveat says which sensor
/// it is. temp1 last, and ONLY when it carries no label: a labeled temp1 that is neither
/// edge nor junction (e.g. "mem") is a different physical claim than device temperature,
/// so it is never reported as one. A "mem" sensor is never chosen at any step.
fn pick_temp(hwmon: &Path) -> Option<(TempSensor, i64)> {
    if let Some(m) = labeled_temp_millic(hwmon, "edge") {
        return Some((TempSensor::Edge, m));
    }
    if let Some(m) = labeled_temp_millic(hwmon, "junction") {
        return Some((TempSensor::Junction, m));
    }
    if hwmon.join("temp1_label").exists() {
        return None;
    }
    read_parse(&hwmon.join("temp1_input")).map(|m| (TempSensor::Temp1Unlabeled, m))
}

/// The `tempN_input` of the channel whose `tempN_label` reads exactly `label`. Names are
/// sorted so the choice is deterministic (read_dir order is arbitrary).
fn labeled_temp_millic(hwmon: &Path, label: &str) -> Option<i64> {
    let mut names: Vec<String> = fs::read_dir(hwmon)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names.iter().find_map(|name| {
        let stem = name.strip_suffix("_label")?;
        if !stem.starts_with("temp") || read_trim(&hwmon.join(name)).as_deref() != Some(label) {
            return None;
        }
        read_parse(&hwmon.join(format!("{stem}_input")))
    })
}

/// A labeled channel's hwmon threshold `tempN_<suffix>` (milli-°C) in °C: `crit` or
/// `emergency`. The edge channel falls back to an unlabeled `temp1` exactly like
/// [`pick_temp`] does; a value outside a physical range (amdgpu writes 0 or a sentinel
/// for an unset limit on some ASICs) is no reading.
fn labeled_threshold_c(hwmon: &Path, label: &str, suffix: &str) -> Option<f32> {
    let mut names: Vec<String> = fs::read_dir(hwmon)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    let stem = names
        .iter()
        .find_map(|name| {
            let stem = name.strip_suffix("_label")?;
            (stem.starts_with("temp") && read_trim(&hwmon.join(name)).as_deref() == Some(label))
                .then(|| stem.to_string())
        })
        .or_else(|| {
            (label == "edge" && !hwmon.join("temp1_label").exists()).then(|| "temp1".to_string())
        })?;
    let millic: i64 = read_parse(&hwmon.join(format!("{stem}_{suffix}")))?;
    let c = millic as f32 / 1000.0;
    (c > 0.0 && c < 200.0).then_some(c)
}

/// The once-read limits ([`DeviceLimits`]): hwmon's critical (`temp*_crit`) and ASIC
/// shutdown (`temp*_emergency`) thresholds per channel (amdgpu docs, "hwmon
/// interfaces"), the `power1_cap_default/_min/_max` range (µW), and the top
/// `pp_dpm_mclk` level.
fn device_limits(dev_path: &Path, hwmon: Option<&Path>) -> DeviceLimits {
    let mut l = DeviceLimits {
        max_mem_clock_mhz: fs::read_to_string(dev_path.join("pp_dpm_mclk"))
            .ok()
            .as_deref()
            .and_then(dpm_max_mhz),
        ..Default::default()
    };
    let Some(h) = hwmon else {
        return l;
    };
    l.temp_crit_c = labeled_threshold_c(h, "edge", "crit");
    l.temp_shutdown_c = labeled_threshold_c(h, "edge", "emergency");
    l.temp_junction_crit_c = labeled_threshold_c(h, "junction", "crit");
    l.temp_junction_shutdown_c = labeled_threshold_c(h, "junction", "emergency");
    l.temp_mem_crit_c = labeled_threshold_c(h, "mem", "crit");
    l.temp_mem_shutdown_c = labeled_threshold_c(h, "mem", "emergency");
    let cap = |f: &str| read_parse::<u64>(&h.join(f)).and_then(uw_to_mw);
    l.power_limit_default_mw = cap("power1_cap_default");
    l.power_limit_min_mw = cap("power1_cap_min");
    l.power_limit_max_mw = cap("power1_cap_max");
    l
}

/// A labeled channel's temperature, °C ("junction" → `temp_junction_c`, "mem" →
/// `temp_mem_c`). By label only, never by channel number: MI300 has no edge channel, so
/// its junction is temp2 like on a Navi board but the numbering is not a contract.
fn labeled_temp_c(hwmon: &Path, label: &str) -> Option<f32> {
    labeled_temp_millic(hwmon, label).map(|m| m as f32 / 1000.0)
}

/// `in0_input` is millivolts — reported ONLY when `in0_label` reads `vddgfx` (the
/// graphics core rail). APUs also expose `in1` = `vddnb` (northbridge/SoC), a different
/// rail; and an unlabeled in0 is not confirmed to be the core rail at all, so it is
/// refused rather than presented as core voltage.
fn vddgfx_mv(hwmon: &Path) -> Option<u32> {
    if read_trim(&hwmon.join("in0_label")).as_deref() != Some("vddgfx") {
        return None;
    }
    read_parse(&hwmon.join("in0_input"))
}

/// `fan1_input` is the tachometer RPM. 0 is a real reading (zero-RPM idle mode stops the
/// fans), so it is kept; an absent file (APUs, passive boards) is `None`.
fn fan_rpm(hwmon: &Path) -> Option<u32> {
    read_parse(&hwmon.join("fan1_input"))
}

/// `mem_busy_percent` (dGPUs with SMU support): the memory controller's busy share,
/// 0..100 — a duty-cycle like `gpu_busy_percent`. Out-of-range values are refused.
fn mem_busy_pct(dev_path: &Path) -> Option<f32> {
    pct_reading(read_parse(&dev_path.join("mem_busy_percent"))?)
}

/// `gpu_busy_percent`: the SMU's GFX activity, 0..100. Read through the same range
/// guard as `mem_busy_percent` — f32's parser accepts "nan"/"inf"/"-5"/"250", and a
/// glitching node must read as unavailable, never as a negative, NaN or >100% duty cycle.
fn gpu_busy_pct(dev_path: &Path) -> Option<f32> {
    pct_reading(read_parse(&dev_path.join("gpu_busy_percent"))?)
}

/// A percentage reading or `None`: non-finite and out-of-range values are garbage.
fn pct_reading(v: f32) -> Option<f32> {
    (v.is_finite() && (0.0..=100.0).contains(&v)).then_some(v)
}

/// µW (hwmon's power unit) → mW for the model's `u32`. Overflow-checked: a garbage
/// counter past u32::MAX mW (4.3 MW) is not a reading, and `as u32` silently truncated
/// it to a plausible-looking wattage.
fn uw_to_mw(uw: u64) -> Option<u32> {
    u32::try_from(uw / 1000).ok()
}

/// hwmon power is MICROwatts; the model carries milliwatts. RDNA3 may expose only the
/// instantaneous `power1_input` (kernel 6.7+) and no `power1_average` — probe both.
fn power_mw(hwmon: &Path) -> Option<u32> {
    let uw: u64 = read_parse(&hwmon.join("power1_average"))
        .or_else(|| read_parse(&hwmon.join("power1_input")))?;
    uw_to_mw(uw)
}

/// `power1_cap` is MICROwatts too.
fn power_cap_mw(hwmon: &Path) -> Option<u32> {
    let uw: u64 = read_parse(&hwmon.join("power1_cap"))?;
    uw_to_mw(uw)
}

/// `fan1_input`/`fan1_max` are RPM; percent-of-max is what the model carries.
fn fan_pct(hwmon: &Path) -> Option<f32> {
    let rpm: f32 = read_parse(&hwmon.join("fan1_input"))?;
    let max: f32 = read_parse(&hwmon.join("fan1_max"))?;
    fan_pct_of_max(rpm, max)
}

/// f32's parser happily accepts "nan"/"inf", and a broken sensor can report a negative
/// RPM — none of those is a fan reading. Garbage in must be `None` out, never a
/// confident percentage.
fn fan_pct_of_max(rpm: f32, max: f32) -> Option<f32> {
    if !rpm.is_finite() || !max.is_finite() || rpm < 0.0 || max <= 0.0 {
        return None;
    }
    Some((rpm / max * 100.0).clamp(0.0, 100.0))
}

// ---- gpu_metrics throttle decoding ------------------------------------------------------
//
// The `gpu_metrics` sysfs node is a memcpy of the SMU firmware metrics table into a kernel
// C struct that is then exposed verbatim to userspace. The structs (kgd_pp_interface.h) are
// NOT `__attribute__((packed))`, so the on-disk layout is the firmware's NATURAL-aligned
// layout: every field sits at an offset that is a multiple of its own size (u16→2, u32→4,
// u64→8), and the kernel devs ordered members to minimise — but not always eliminate —
// inter-field padding. All offsets below are derived by walking the member list with that
// rule; the workings are shown inline so a future header bump can be re-verified by hand.
//
// Everything is little-endian (the only architectures amdgpu runs on). Every read is bounds-
// and structure_size-gated: a short, lying, or unknown-revision blob is absence, never an
// error and never a misattributed cause.

/// One `amdgpu.ids` line is `DEVICE_ID,\tREV_ID,\tname` (hex ids, no 0x); comment and
/// version lines have no commas and fall through.
fn amdgpu_ids_name(ids: &str, device: &str, revision: &str) -> Option<String> {
    for line in ids.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, ',');
        let (Some(dev), Some(rev), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if dev.trim().eq_ignore_ascii_case(device) && rev.trim().eq_ignore_ascii_case(revision) {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Marketing name from libdrm's `amdgpu.ids` (keyed by device id + revision id) when the
/// file ships on the system; otherwise a recognizable PCI-id fallback — never an error.
fn gpu_name(root: &Path, dev_path: &Path) -> String {
    let device = read_hex_id(&dev_path.join("device"));
    if let (Some(dev_id), Some(rev_id)) = (&device, read_hex_id(&dev_path.join("revision"))) {
        if let Ok(ids) = fs::read_to_string(root.join("usr/share/libdrm/amdgpu.ids")) {
            if let Some(name) = amdgpu_ids_name(&ids, dev_id, &rev_id) {
                return name;
            }
        }
    }
    match device {
        // No libdrm name: the system's pci.ids names the chip, the id kept beside it.
        Some(id) => match crate::pci_ids::device_name(root, "1002", &id) {
            Some(name) => format!("AMD {name} [1002:{id}]"),
            None => format!("AMD GPU [1002:{id}]"),
        },
        None => "AMD GPU".into(),
    }
}

/// Process name from `{root}/proc/<pid>/comm` (kernel-truncated to 15 chars); a pid
/// placeholder when even that is unreadable.
fn comm_name(root: &Path, pid: u32) -> String {
    if let Ok(comm) = fs::read_to_string(root.join(format!("proc/{pid}/comm"))) {
        // A comm set through prctl may hold spaces, a newline or a secret-shaped word.
        let comm = crate::proc_meta::redact_process_name(&comm);
        if !comm.is_empty() {
            return comm;
        }
    }
    format!("pid {pid}")
}

/// PCI address from the uevent's PCI_SLOT_NAME, lowercased — the same identity fdinfo's
/// `drm-pdev` carries and the registry dedupes on. An empty value is no identity at all
/// (`None`), so the card is skipped per `discover`'s contract rather than registered as
/// a ghost device with a blank id.
fn pci_slot_name(dev_path: &Path) -> Option<String> {
    fs::read_to_string(dev_path.join("uevent"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("PCI_SLOT_NAME="))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

/// First hwmon dir under the device. hwmon indices are not stable across boots, so it is
/// resolved through the device dir at init; absence (APUs, fixtures) is normal.
fn first_hwmon(dev_path: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dev_path.join("hwmon")).ok()?;
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort(); // read_dir order is arbitrary
    dirs.into_iter().next()
}

/// One enumerated amdgpu PCI device, resolved at init.
struct AmdDevice {
    id: DeviceId,
    /// `{root}/sys/class/drm/cardN/device` — the PCI dir all metric files hang off.
    dev_path: PathBuf,
    hwmon: Option<PathBuf>,
    /// The slot link, resolved once through the canonical (symlink-free) PCI path.
    slot: Option<SlotLink>,
}

/// Enumerate `{root}/sys/class/drm/cardN/device` dirs whose vendor id is AMD (0x1002).
/// Connector nodes ("card1-DP-1") and render nodes are skipped; a card without a
/// PCI_SLOT_NAME has no stable identity and is skipped rather than guessed.
fn discover(root: &Path) -> Vec<AmdDevice> {
    let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let idx: u32 = name.strip_prefix("card")?.parse().ok()?;
            Some((idx, e.path().join("device")))
        })
        .collect();
    cards.sort_by_key(|(idx, _)| *idx); // deterministic device order

    let mut devs = Vec::new();
    for (_, dev_path) in cards {
        if read_trim(&dev_path.join("vendor")).as_deref() != Some("0x1002") {
            continue;
        }
        let Some(pci) = pci_slot_name(&dev_path) else {
            continue;
        };
        let hwmon = first_hwmon(&dev_path);
        let slot = fs::canonicalize(&dev_path).ok().and_then(|p| slot_link(&p));
        devs.push(AmdDevice {
            id: DeviceId(pci),
            dev_path,
            hwmon,
            slot,
        });
    }
    devs
}

pub struct AmdBackend {
    root: PathBuf,
    devs: Vec<AmdDevice>,
    /// Per-(device, pid) fdinfo engine watermark: (wall ms, cumulative busy-ns per engine).
    last_engines: HashMap<(DeviceId, u32), (u64, EngineNs)>,
    /// Per-device v1_7/v1_8 residency watermark — the previous read the throttle delta
    /// is taken against. Cleared whenever the device stops yielding a residency block.
    last_residency: HashMap<DeviceId, ResidencyAcc>,
    /// Set once at init: explanation for a known-incomplete process list, if any.
    process_hint: Option<String>,
    /// Turns the kernel's cumulative per-PID CPU counter into a per-tick rate. The CPU%/
    /// container columns come from `/proc` (never the device root: a fixture tree's pids are
    /// not real processes), shared with the other Linux backends via `crate::proc_meta`.
    /// Together with the owning user + OS-recorded start time per PID, these per-PID
    /// caches are pruned per refresh PASS across all devices
    /// ([`crate::proc_meta::PidCaches`]) — never per device, which wiped a multi-GPU
    /// host's other devices' pids every tick.
    #[cfg(target_os = "linux")]
    pids: crate::proc_meta::PidCaches,
}

impl AmdBackend {
    /// Production entry point: the live sysfs/procfs under `/`.
    pub fn init() -> Result<Self, BackendError> {
        Self::with_root("/")
    }

    /// Fixture entry point: every path below derives from `root`, so tests run against
    /// committed trees (see `tests/fixtures/`).
    pub fn with_root(root: impl Into<PathBuf>) -> Result<Self, BackendError> {
        let root = root.into();
        let devs = discover(&root);
        if devs.is_empty() {
            return Err(BackendError::NoDevices(
                "no amdgpu devices under sys/class/drm".into(),
            ));
        }
        let process_hint = fdinfo_process_hint(&root);
        Ok(Self {
            root,
            devs,
            last_engines: HashMap::new(),
            last_residency: HashMap::new(),
            process_hint,
            #[cfg(target_os = "linux")]
            pids: crate::proc_meta::PidCaches::new(),
        })
    }

    fn device(&self, dev: &DeviceId) -> Result<&AmdDevice, BackendError> {
        self.devs
            .iter()
            .find(|d| &d.id == dev)
            .ok_or_else(|| BackendError::DeviceNotFound(dev.clone()))
    }

    /// Throttle observation from one `gpu_metrics` read. Status-word revisions decode
    /// per sample; v1_7/v1_8 residency revisions decode as a delta against the previous
    /// read of the same device (first read = baseline only → `None`). An absent node or a
    /// blob that is neither drops the residency baseline, so a stale watermark can never
    /// pair with a later read across a gap in observability.
    fn decode_throttle(&mut self, dev: &DeviceId, blob: Option<&[u8]>) -> Option<ThrottleReasons> {
        let Some(buf) = blob else {
            self.last_residency.remove(dev);
            return None;
        };
        if let Some(t) = decode_gpu_metrics_throttle(buf) {
            self.last_residency.remove(dev);
            return Some(t);
        }
        let Some(cur) = residency_snapshot(buf) else {
            self.last_residency.remove(dev);
            return None;
        };
        match self.last_residency.get(dev).copied() {
            // The firmware has not refreshed the table since our last read: no new
            // window, so no claim — and keep the older baseline so the next real window
            // is measured in full.
            Some(prev) if prev.accumulation_counter == cur.accumulation_counter => None,
            prev => {
                self.last_residency.insert(dev.clone(), cur);
                prev.and_then(|p| residency_delta(&p, &cur))
            }
        }
    }
}

impl GpuBackend for AmdBackend {
    fn name(&self) -> &'static str {
        "amd"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        self.devs.iter().map(|d| d.id.clone()).collect()
    }

    /// The `gpu_metrics` revision this device's node declares and what this build makes
    /// of it — the per-version decoders are what an AMD hardware report validates.
    fn interface_notes(&mut self, dev: &DeviceId) -> Vec<(&'static str, String)> {
        let Ok(d) = self.device(dev) else {
            return Vec::new();
        };
        let blob = fs::read(d.dev_path.join("gpu_metrics")).ok();
        vec![("gpu_metrics", gpu_metrics_revision(blob.as_deref()))]
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        let d = self.device(dev)?;
        let p = &d.dev_path;

        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Amd,
            name: gpu_name(&self.root, p),
            backend: "amd".into(),
            mem_total_bytes: read_parse(&p.join("mem_info_vram_total")),
            power_limit_mw: d.hwmon.as_deref().and_then(power_cap_mw),
            max_sm_clock_mhz: fs::read_to_string(p.join("pp_dpm_sclk"))
                .ok()
                .as_deref()
                .and_then(dpm_max_mhz),
            // amdgpu exposes no slowdown knee. Its hwmon thresholds are temp*_crit (the
            // critical point) and temp*_emergency (ASIC shutdown, per the amdgpu hwmon
            // docs) — neither is where the SMU starts pulling clocks, so claiming one as
            // the slowdown threshold would mis-narrate throttle events. Both are read
            // into `limits` under their own names ("critical at", "shutdown at"), and
            // "slowdown at" carries an absence reason naming them.
            temp_slowdown_c: None,
            // amdgpu is an in-tree driver: its version IS the running kernel's, and says
            // so (a hardware report needs it to place a reading against a kernel gate).
            driver_version: crate::proc_meta::in_tree_driver_version(&self.root, "amdgpu"),
            process_hint: self.process_hint.clone(),
            // sysfs numbers carry their plain meanings, with one exception: when the
            // temperature comes from a channel other than the edge-labeled one (MI300's
            // junction-only hwmon, an unlabeled temp1), the label says which sensor it is.
            source_caveat: d
                .hwmon
                .as_deref()
                .and_then(pick_temp)
                .and_then(|(sensor, _)| sensor.caveat())
                .map(String::from),
            // NOT the card's own link files (they describe its internal switch port): the
            // slot link, read from the topmost AMD bridge and its platform partner
            // (`slot_link`). `None` when that topology cannot be walked.
            pcie_max_gen: d.slot.as_ref().and_then(|l| l.max_gen),
            pcie_max_width: d.slot.as_ref().and_then(|l| l.max_width),
            limits: device_limits(p, d.hwmon.as_deref()),
        })
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let d = self.device(dev)?;
        let p = &d.dev_path;
        let hwmon = d.hwmon.as_deref();
        let metrics_blob = fs::read(p.join("gpu_metrics")).ok();
        let media_pct = metrics_blob.as_deref().and_then(decode_gpu_metrics_media);
        let energy_acc = metrics_blob.as_deref().and_then(decode_gpu_metrics_energy);
        let (ras_ue, ras_ce) = read_trim(&p.join("ras/umc_err_count"))
            .as_deref()
            .map_or((None, None), parse_ras_err_count);
        let slot_port = d.slot.as_ref().map(|l| l.port.clone());

        let mut sample = DynamicSample {
            ts_ms: now_ms(),
            // SMU activity metric — duty-cycle-flavored like every vendor's "util".
            util_pct: gpu_busy_pct(p),
            util_engine: None, // device-wide number, not an engine headline
            mem_used_bytes: read_parse(&p.join("mem_info_vram_used")),
            power_mw: hwmon.and_then(power_mw),
            temp_c: hwmon.and_then(temp_c),
            fan_pct: hwmon.and_then(fan_pct),
            sm_clock_mhz: fs::read_to_string(p.join("pp_dpm_sclk"))
                .ok()
                .as_deref()
                .and_then(dpm_current_mhz),
            mem_clock_mhz: fs::read_to_string(p.join("pp_dpm_mclk"))
                .ok()
                .as_deref()
                .and_then(dpm_current_mhz),
            // VCN reports encode and decode as ONE figure (`media_pct` below) — never
            // split into these two (that would invent a breakdown the hardware lacks).
            encoder_pct: None,
            decoder_pct: None,
            // Throttle status lives in the versioned `gpu_metrics` binary node. An
            // absent/unreadable file (APUs/older kernels without the node) means the
            // source cannot observe throttling at all → `None` (§5.4), never an asserted
            // all-false. A present blob the decoder cannot trust (truncated, lying
            // structure_size, unknown future revision) is equally unobservable — the
            // decoder returns None for those, so Some here always means "decoded".
            // Filled below: residency revisions need the per-device watermark.
            throttle: None,
            // hwmon power1_cap, re-read per tick so a changed cap is narrated
            // (power_limit_changed) — the same file static_info reads once.
            power_limit_mw: hwmon.and_then(power_cap_mw),
            // The slot link's current state (see static_info) — never the card's own
            // link files, which describe its internal switch port.
            pcie_gen: slot_port
                .as_deref()
                .and_then(|l| link_gen(l, "current_link_speed")),
            pcie_width: slot_port
                .as_deref()
                .and_then(|l| link_width(l, "current_link_width")),
            // RAS memory (UMC) uncorrectable count — RAS-capable (datacenter/workstation)
            // parts only; consumer cards have no ras/ tree → None, never 0.
            ecc_uncorrected: ras_ue,
            mem_bw_util_pct: mem_busy_pct(p),
            // amdgpu hwmon has no cumulative energy counter (only power1_average/input);
            // gpu_metrics' energy_accumulator has an undocumented, per-ASIC unit and is
            // not converted (see `EnergyAccumulator`) — the cause below says which.
            energy_mj: None,
            // amdgpu's DPM level index is not a P-state in NVML's P0..P15 sense — not
            // mapped onto that scale.
            pstate: None,
            fan_rpm: hwmon.and_then(fan_rpm),
            temp_junction_c: hwmon.and_then(|h| labeled_temp_c(h, "junction")),
            temp_mem_c: hwmon.and_then(|h| labeled_temp_c(h, "mem")),
            voltage_mv: hwmon.and_then(vddgfx_mv),
            // fdinfo engines are per-client; a device-level split would be a sum over the
            // clients we can see — not exposed until it can be complete.
            engines: None,
            ecc_corrected: ras_ce,
            retired_pages: None,
            retired_pages_pending: None,
            remapped_rows: None,
            bar1_used_bytes: None,
            bar1_total_bytes: None,
            // GTT: system memory mapped for the GPU — where an APU's game buffers live.
            // Its own fields, never added to VRAM.
            gtt_used_bytes: read_parse(&p.join("mem_info_gtt_used")),
            gtt_total_bytes: read_parse(&p.join("mem_info_gtt_total")),
            graphics_clock_mhz: None,
            video_clock_mhz: None,
            pcie_tx_kb_s: None,
            pcie_rx_kb_s: None,
            media_pct,
            rc6_pct: None,
            mig: None,
            nvlink: None,
            encoder_sessions: None,
            encoder_fps: None,
            encoder_latency_us: None,
            clocks_event: None,
            // The indep throttle word's bits are bucketed, not named, today.
            throttle_detail: None,
            // NVIDIA-only readings / an Intel one.
            mem_reserved_bytes: None,
            temp_margin_c: None,
            pcie_replay_count: None,
            fbc_sessions: None,
            fbc_fps: None,
            fbc_latency_us: None,
            requested_clock_mhz: None,
            absence: None,
        };
        match energy_acc {
            Some(EnergyAccumulator::Unconverted) => {
                sample.note_absent("energy_mj", cause::UNIT_UNDOCUMENTED);
            }
            Some(EnergyAccumulator::Unset | EnergyAccumulator::NoField) => {
                sample.note_absent("energy_mj", cause::KEY_ABSENT);
            }
            None => {}
        }
        if media_pct.is_some() {
            sample.note_absent("encoder_pct", cause::COMBINED_IN_MEDIA);
            sample.note_absent("decoder_pct", cause::COMBINED_IN_MEDIA);
        }
        sample.throttle = self.decode_throttle(dev, metrics_blob.as_deref());
        Ok(sample)
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        // A new refresh pass begins when a device repeats: prune the per-pid caches to
        // the pids the WHOLE finished pass listed (all devices), never per device.
        #[cfg(target_os = "linux")]
        self.pids.begin_device(dev);
        let pci = self.device(dev)?.id.0.clone();
        // One wall timestamp for the whole scan (one timestamp per frame, per CLAUDE.md).
        let ts = now_ms();

        // pid → max-merged fdinfo values across that pid's fds on this device.
        let mut by_pid: HashMap<u32, FdinfoDrm> = HashMap::new();
        let mut saw_pre_5_19_client = false;
        if let Ok(entries) = fs::read_dir(self.root.join("proc")) {
            for entry in entries.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    continue;
                };
                // Other users' fdinfo is unreadable without root/CAP_SYS_PTRACE — skip
                // silently; the static-info hint already explains the incompleteness.
                let Ok(fds) = fs::read_dir(entry.path().join("fdinfo")) else {
                    continue;
                };
                let fd_dir = entry.path().join("fd");
                for fd in fds.flatten() {
                    if !crate::proc_meta::fd_may_be_drm(&fd_dir.join(fd.file_name())) {
                        continue;
                    }
                    let Ok(contents) = fs::read_to_string(fd.path()) else {
                        continue;
                    };
                    let info = parse_fdinfo(&contents);
                    if info.pdev.is_none() && info.pre_5_19_pdev.as_deref() == Some(&pci) {
                        saw_pre_5_19_client = true;
                    }
                    if info.pdev.as_deref() != Some(pci.as_str()) {
                        continue;
                    }
                    by_pid.entry(pid).or_default().merge_max(info);
                }
            }
        }
        // A client of THIS device in the 5.14–5.18 fdinfo dialect ("pdev:", "vram mem:",
        // "gfx0: 37.5%") is attached, but that dialect is not parsed (the parse gate is
        // 5.19+). Returning the (empty) list would be a positive claim that nothing is
        // attached; the honest answer is that the process list is unknown.
        if saw_pre_5_19_client {
            return Err(BackendError::Unavailable(
                "amdgpu fdinfo uses the pre-5.19 dialect (kernel 5.14–5.18) — per-process data needs kernel 5.19+".into(),
            ));
        }

        let mut out: Vec<ProcessSample> = Vec::with_capacity(by_pid.len());
        for (&pid, agg) in &by_pid {
            // Engine-ns watermark: busy-ns delta over wall time = util%, busiest engine
            // wins. First sighting has no baseline → None.
            let prev = self
                .last_engines
                .insert((dev.clone(), pid), (ts, agg.engine_ns));
            let util_pct = prev
                .and_then(|(p_ts, p_ns)| busiest_engine_util_pct(&p_ns, p_ts, &agg.engine_ns, ts));
            out.push(ProcessSample {
                pid,
                name: comm_name(&self.root, pid),
                // A nonzero compute engine is decisive. (ROCm/KFD compute is known to
                // show ~0 engine-ns in fdinfo — the /sys/class/kfd cover comes later.)
                // Media engines (dec/enc/jpeg/vpe) are graphics-side work, as on Intel.
                kind: if agg.engine_ns[ENGINE_COMPUTE].unwrap_or(0) > 0 {
                    ProcessKind::Compute
                } else {
                    ProcessKind::Graphics
                },
                mem_bytes: agg.vram_bytes(),
                util_pct,
                cpu_pct: None,
                container: None,
                cmdline: None,
                user: None,
                start_ms: None,
                ppid: None,
                host_mem_bytes: None,
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            });
        }
        // Drop watermarks for pids that vanished from this device (exited processes).
        self.last_engines
            .retain(|(d, pid), _| d != dev || by_pid.contains_key(pid));

        // CPU% and container identity come from /proc, mirroring the NVIDIA backend. The
        // per-PID caches are pruned once per refresh pass across all devices (see
        // `begin_device` above); container_of is stateless.
        #[cfg(target_os = "linux")]
        {
            for p in &mut out {
                p.cpu_pct = self.pids.cpu_pct(p.pid);
                p.container = crate::proc_meta::container_of(p.pid);
                p.cmdline = crate::proc_meta::cmdline_of(p.pid);
                (p.user, p.start_ms) = self.pids.identity(p.pid);
                (p.ppid, p.host_mem_bytes) = crate::proc_meta::host_of(p.pid);
                crate::proc_meta::note_proc_absences(p);
            }
        }

        out.sort_by_key(|p| p.pid); // deterministic order for the table and tests
        Ok(out)
    }
}

#[cfg(test)]
mod tests;

/// cargo-fuzz entry points for the private parsers (`fuzz/fuzz_targets/`). Compiled only
/// under `--cfg fuzzing`, which cargo-fuzz sets — never part of a shipped build.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    use super::*;

    /// One fdinfo blob per fd of the same client, max-merged as the scan does. Every
    /// derived value must be `None` or a non-wrapped number.
    pub fn fdinfo(blobs: &[&str]) {
        let mut merged = FdinfoDrm::default();
        for b in blobs {
            merged.merge_max(parse_fdinfo(b));
        }
        if let (Some(kib), Some(bytes)) = (merged.vram_legacy_kib, merged.vram_bytes()) {
            if merged.vram_resident_bytes.is_none() {
                assert_eq!(
                    Some(bytes),
                    kib.checked_mul(1024),
                    "legacy KiB scaled wrong"
                );
            }
        }
        std::hint::black_box((&merged.pdev, &merged.pre_5_19_pdev, merged.engine_ns));
    }

    /// The sysfs value helpers: DPM tables, DRM sizes, percent/fan/power conversions.
    pub fn values(text: &str) {
        let _ = std::hint::black_box((dpm_current_mhz(text), dpm_max_mhz(text)));
        for line in text.lines() {
            let _ = std::hint::black_box((dpm_line_mhz(line), parse_drm_size_bytes(line)));
            if let Ok(v) = line.trim().parse::<f32>() {
                if let Some(p) = pct_reading(v) {
                    assert!(p.is_finite() && (0.0..=100.0).contains(&p));
                }
                if let Some(p) = fan_pct_of_max(v, v * 0.5) {
                    assert!(p.is_finite() && (0.0..=100.0).contains(&p));
                }
            }
            if let Ok(uw) = line.trim().parse::<u64>() {
                let _ = std::hint::black_box(uw_to_mw(uw));
            }
        }
    }
}

/// Break-it: fixed-seed randomized inputs over every AMD decoder. Invariants: never
/// panic (on truncated, oversized, lying or garbage blobs of EVERY revision), and every
/// utilization-like output is `None` or a finite 0..=100.
#[cfg(test)]
mod fuzz;
