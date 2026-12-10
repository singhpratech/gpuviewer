//! Intel Linux backend — hand-rolled `std::fs` readers over sysfs/fdinfo, no library
//! linkage (no Level Zero, no IGCL: per docs/research/02 their Linux coverage is gappy
//! and root-gated; plain fdinfo+sysfs is the strong path).
//!
//! The defining caveat: **i915 and xe are two different worlds** (research 02). Same
//! vendor, two in-tree drivers, different fdinfo keys AND different sysfs freq layouts —
//! every read below is dispatched on a per-device `Dialect` detected from the uevent:
//! - i915 (Gen9 → Meteor Lake, DG2 default): fdinfo `drm-engine-*` cumulative busy-ns
//!   (kernel 5.19+), per-process memory regions named `local0`/`system0` (6.8+),
//!   card-level `gt_*_freq_mhz` files, dGPU-only `lmem_total_bytes`, hwmon package
//!   temp on `temp1_input` (6.12+).
//! - xe (Lunar Lake, Battlemage+): fdinfo `drm-cycles-*` / `drm-total-cycles-*` GT-clock
//!   counters (6.11+), memory regions named `vram0`/`system`/`gtt` (6.8+),
//!   `device/tile0/gt0/freq0/*` freq files, NO VRAM-total sysfs at all, hwmon package
//!   temp on `temp2_input` — there is NO temp1, and temp3 is the VRAM sensor (6.15+);
//!   hwmon power channels by scope, index 1 = card / index 2 = pkg (card preferred, pkg
//!   fallback — see `resolve_power_channel`).
//!
//! Per the domain rules in CLAUDE.md:
//! - Every path derives from a root-dir parameter (`with_root`), so the whole backend
//!   runs against committed fixture trees; `init()` is just `with_root("/")`.
//! - A missing file or unparsable value is `None`, never a failure — an iGPU has NO
//!   hwmon at all, so temp/power/fan absence is the NORMAL case, not a broken device.
//!   hwmon itself is effectively dGPU-only and recent-kernel-gated (i915 fan/temp
//!   6.12+; xe temps 6.15+, fans 6.16+).
//! - Device-level utilization has no unprivileged source: the i915/xe perf PMU needs
//!   root/CAP_PERFMON (intel_gpu_top's infamous "Failed to initialize PMU"; the xe PMU
//!   only exists since 6.15), and summing fdinfo across clients we may not be able to
//!   see would understate — an invented number is worse than an honest absence. So the
//!   per-engine split (`engines`, render/copy/video/video-enhance/compute in both
//!   dialects) and its busiest-engine headline (`util_pct` + `util_engine`) exist ONLY
//!   when the fdinfo scan sees every client (root/CAP_SYS_PTRACE), and only for intervals
//!   whose client set did not change — see `engine_split`. Otherwise both stay `None`.
//! - The xe per-process utilization math is NOT the i915 math: Δbusy-cycles over
//!   Δtotal-cycles, never over wall time — see `cycles_util_pct`.
//! - Other users' fdinfo needs root/CAP_SYS_PTRACE, so unprivileged runs carry an
//!   honest "your processes only" `process_hint` (same model as the AMD backend).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::absence::cause;
use crate::backend::{BackendError, GpuBackend};
use crate::model::{
    now_ms, DeviceId, DynamicSample, EngineUtil, ProcessKind, ProcessSample, StaticInfo,
    ThrottleReasons, Vendor,
};

mod fdinfo;
mod freq;
use fdinfo::*;

/// Which in-tree Intel KMS driver owns a device, from the uevent's DRIVER= field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    I915,
    Xe,
}

/// Read a sysfs file and parse its trimmed contents; absent file or bad value → `None`.
fn read_parse<T: std::str::FromStr>(path: &Path) -> Option<T> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Read a sysfs file as a trimmed string; absent file → `None`.
fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Read a sysfs PCI id ("0x56a0\n" → "56a0", lowercased). An empty file is not an id —
/// `None`, so the name fallback says "Intel GPU" rather than "Intel GPU [8086:]".
fn read_hex_id(path: &Path) -> Option<String> {
    let s = read_trim(path)?;
    let s = s.strip_prefix("0x").unwrap_or(&s).to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

/// One uevent field by key ("DRIVER=" → "i915").
fn uevent_field(dev_path: &Path, key: &str) -> Option<String> {
    fs::read_to_string(dev_path.join("uevent"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .map(|s| s.trim().to_string())
}

/// The board name shown for Intel device `id`: the `pci.ids` name when the database has
/// one ("Intel" prefixed once, never doubled), the PCI id always kept beside it, else the
/// bare PCI-id form.
pub(crate) fn board_name(id: &str, pci_name: Option<String>) -> String {
    match pci_name {
        Some(name) if name.starts_with("Intel") => format!("{name} [8086:{id}]"),
        Some(name) => format!("Intel {name} [8086:{id}]"),
        None => format!("Intel GPU [8086:{id}]"),
    }
}

/// Tiny well-known-id table for the discrete Arc parts a dGPU fixture/user is likely to
/// hit; anything else is named from the system's `pci.ids` ([`crate::pci_ids`]) with the
/// PCI id kept beside it, else falls back to the bare PCI-id form rather than a guessed
/// name (there is no shipped equivalent of libdrm's `amdgpu.ids` for Intel).
fn known_gpu_name(device: &str) -> Option<&'static str> {
    Some(match device {
        "56a0" => "Intel Arc A770",
        "56a1" => "Intel Arc A750",
        "56a2" => "Intel Arc A580",
        "56a5" => "Intel Arc A380",
        "56a6" => "Intel Arc A310",
        "e20b" => "Intel Arc B580",
        "e20c" => "Intel Arc B570",
        _ => return None,
    })
}

fn gpu_name(root: &Path, dev_path: &Path) -> String {
    match read_hex_id(&dev_path.join("device")) {
        Some(id) => known_gpu_name(&id)
            .map(str::to_string)
            .unwrap_or_else(|| board_name(&id, crate::pci_ids::device_name(root, "8086", &id))),
        None => "Intel GPU".into(),
    }
}

/// hwmon temps are MILLI-degrees C — but the package/GT sensor lives on a DIFFERENT
/// channel per dialect (research 07 §3.2): i915 exposes it as `temp1_input` (gate
/// 6.12+); xe hwmon has NO temp1 — its package temp is `temp2_input` and `temp3_input`
/// is the VRAM sensor (gate 6.15+, ABI-documented). Each dialect reads exactly its
/// documented channel and never falls back to another one: temp3 (VRAM) surfaced as
/// device temp would be a different physical claim, and a wrong-channel read on either
/// dialect presents some other sensor as GPU temp. The designated file being absent
/// (older kernels, the no-hwmon iGPU case) is the normal outcome → `None`.
fn temp_c(hwmon: &Path, dialect: Dialect) -> Option<f32> {
    let file = match dialect {
        Dialect::I915 => "temp1_input",
        Dialect::Xe => "temp2_input",
    };
    let millic: i64 = read_parse(&hwmon.join(file))?;
    Some(millic as f32 / 1000.0)
}

/// VRAM temperature, °C: xe's `temp3_input` (6.15+, ABI-documented as the VRAM sensor).
/// If the kernel labels the channel, the label must say so ("vram") — a relabeled
/// channel is some other claim. i915 exposes no VRAM sensor → `None`.
fn vram_temp_c(hwmon: &Path, dialect: Dialect) -> Option<f32> {
    if dialect != Dialect::Xe {
        return None;
    }
    if let Some(label) = read_trim(&hwmon.join("temp3_label")) {
        if label != "vram" {
            return None;
        }
    }
    let millic: i64 = read_parse(&hwmon.join("temp3_input"))?;
    Some(millic as f32 / 1000.0)
}

/// hwmon `fan1_input` tachometer RPM (i915 6.12+, xe 6.16+, discrete boards only). 0 is
/// a real reading (fan stopped at idle); an absent file is `None`.
fn fan_rpm(hwmon: &Path) -> Option<u32> {
    read_parse(&hwmon.join("fan1_input"))
}

/// Which hwmon power/energy channel index a device's power numbers come from (research
/// 07 §3.2.2). xe numbers its channels by SCOPE: index 1 = card, index 2 = pkg (the GPU
/// package). i915 only ever exposes index 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PowerChannel {
    /// `power1_max` / `energy1_input`.
    Card,
    /// `power2_max` / `energy2_input` — xe only.
    Pkg,
}

impl PowerChannel {
    fn max_file(self) -> &'static str {
        match self {
            PowerChannel::Card => "power1_max",
            PowerChannel::Pkg => "power2_max",
        }
    }

    fn energy_file(self) -> &'static str {
        match self {
            PowerChannel::Card => "energy1_input",
            PowerChannel::Pkg => "energy2_input",
        }
    }
}

/// `StaticInfo::source_caveat` for an xe device whose power comes from the pkg channel:
/// the number is GPU-package power, not the whole-card figure an NVIDIA/AMD board
/// reports, and must not be read as if it were. (The model has no per-metric scope
/// field; `source_caveat` is its existing honesty-label slot.)
const PKG_POWER_CAVEAT: &str = "power: xe pkg (GPU package) channel, not whole-card power";

/// Resolve the ONE channel both power numbers (limit and derived draw) come from.
///
/// i915: index 1 only — i915 hwmon has no pkg channel, so there is nothing to fall
/// back to (and a stray index-2 file on i915 would be some other claim).
///
/// xe (§3.2.2): prefer card, fall back to pkg, `None` only when both are absent. Card
/// energy is BMG/PMT-gated and pkg is what BMG and DG2-forced-on-xe expose, so a
/// card-only read leaves pkg-only platforms at `None` while a real Some sits in sysfs.
///
/// The channel is chosen ONCE per device and shared by `power_limit_mw` and `power_mw`,
/// never mixed per quantity: the TUI draws power as a fill of "draw / limit", and pkg
/// draw over a card limit is a ratio of two different physical scopes — a
/// confidently-wrong proportion. The energy counter (the live reading) decides the
/// channel; the limit file only decides when neither channel has energy. If the chosen
/// channel lacks a limit file the limit is honestly `None`, never borrowed from the
/// other channel. Which channels exist per tag/SKU is [HW-VERIFY] in research 07
/// §3.2.2 — the fallback order is the documented one, not a capture.
fn resolve_power_channel(hwmon: &Path, dialect: Dialect) -> Option<PowerChannel> {
    match dialect {
        Dialect::I915 => Some(PowerChannel::Card),
        Dialect::Xe => {
            let readable = |file: &str| read_parse::<u64>(&hwmon.join(file)).is_some();
            let by = |file: fn(PowerChannel) -> &'static str| {
                [PowerChannel::Card, PowerChannel::Pkg]
                    .into_iter()
                    .find(|&ch| readable(file(ch)))
            };
            by(PowerChannel::energy_file).or_else(|| by(PowerChannel::max_file))
        }
    }
}

/// `power<N>_max` (the sustained PL1 power limit — Intel hwmon has no `power1_cap`) is
/// MICROwatts; the model carries milliwatts.
fn power_cap_mw(hwmon: &Path, ch: PowerChannel) -> Option<u32> {
    let uw: u64 = read_parse(&hwmon.join(ch.max_file()))?;
    // Overflow-checked: `as u32` truncated a garbage value into a plausible wattage.
    u32::try_from(uw / 1000).ok()
}

/// i915/xe hwmon exposes no instantaneous power reading — only the cumulative
/// `energy<N>_input` MICROjoule counter. Power is the delta between two sightings:
/// ΔµJ / Δms = mW exactly. No baseline or a counter that went backwards → `None`.
fn energy_delta_mw(prev_uj: u64, prev_ts_ms: u64, cur_uj: u64, cur_ts_ms: u64) -> Option<u32> {
    let wall_ms = cur_ts_ms.checked_sub(prev_ts_ms)?;
    if wall_ms == 0 {
        return None;
    }
    let uj = cur_uj.checked_sub(prev_uj)?;
    // A counter that leapt (firmware reset to a garbage value, a wrapped read) can
    // exceed u32::MAX mW; `as u32` truncated that into a plausible wattage — refuse it.
    u32::try_from(uj / wall_ms).ok()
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

/// First hwmon dir under the device. hwmon indices are not stable across boots, so it is
/// resolved through the device dir at init; absence (every iGPU, pre-gate kernels,
/// fixtures) is normal.
fn first_hwmon(dev_path: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dev_path.join("hwmon")).ok()?;
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    // read_dir order is arbitrary, and a plain string sort puts `hwmon10` before
    // `hwmon5` — order numerically (research 07 §3.2 minor hardening).
    dirs.sort_by_cached_key(|p| hwmon_sort_key(p));
    dirs.into_iter().next()
}

/// Sort key for an hwmon dir: `hwmonN` orders by N numerically, ahead of any entry not
/// shaped `hwmon<digits>` (those fall back to name order, after every numbered dir).
fn hwmon_sort_key(path: &Path) -> (bool, u64, String) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name
        .strip_prefix("hwmon")
        .and_then(|d| d.parse::<u64>().ok())
    {
        Some(n) => (false, n, name),
        None => (true, 0, name),
    }
}

/// One enumerated i915/xe PCI device, resolved at init.
struct IntelDevice {
    id: DeviceId,
    dialect: Dialect,
    /// `{root}/sys/class/drm/cardN` — i915 keeps `gt_*_freq_mhz` and `lmem_*` HERE,
    /// at the card level, not under the PCI dir.
    card_path: PathBuf,
    /// `{root}/sys/class/drm/cardN/device` — the PCI dir; xe's freq tree hangs off it.
    dev_path: PathBuf,
    hwmon: Option<PathBuf>,
    /// The single hwmon channel both power numbers come from, resolved at init (sysfs
    /// attribute visibility is fixed at hwmon registration). Fixed for the session, so
    /// the energy watermark can never difference two different channels' counters.
    power_channel: Option<PowerChannel>,
    /// On PCI bus 0 — the CPU's own integrated GPU (Intel always places it at
    /// `0000:00:02.0`): no hwmon, VRAM or slot link of its own, so those absences are
    /// named as such instead of as a missing kernel feature.
    integrated: bool,
}

/// What the actual-frequency file said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActFreq {
    Mhz(u32),
    /// The file reads 0: the GT is power-gated (RC6) — not clocked, not "0 MHz".
    Asleep,
    /// No act file and no cur fallback (or unparsable): this kernel does not expose it.
    Absent,
}

/// `{domain}:{bus}:…` → is the bus 00 (the integrated GPU's bus on every Intel platform)?
fn on_bus_zero(pci: &str) -> bool {
    pci.split(':').nth(1) == Some("00")
}

/// Parse a kernel release ("7.0.0-42-generic", "6.11.0-rc3") to (major, minor).
fn kernel_version(osrelease: &str) -> Option<(u32, u32)> {
    let mut it = osrelease.trim().split(['.', '-', '+']);
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    Some((major, minor))
}

/// The kernel that first prints this dialect's fdinfo engine counters: i915
/// `drm-engine-*` busy-ns 5.19, xe `drm-cycles-*` 6.11.
fn engine_counter_gate(dialect: Dialect) -> (u32, u32) {
    match dialect {
        Dialect::I915 => (5, 19),
        Dialect::Xe => (6, 11),
    }
}

/// RC6/idle residency share of an interval, %: Δresidency-ms over Δwall-ms. A counter
/// that went backwards (driver reload) or no elapsed time → `None`. Skew between the two
/// clocks can push the ratio a hair over 100 — clamped, never reported as >100%.
fn residency_pct(prev_res: u64, prev_ts: u64, cur_res: u64, cur_ts: u64) -> Option<f32> {
    let wall = cur_ts.checked_sub(prev_ts)?;
    if wall == 0 {
        return None;
    }
    let res = cur_res.checked_sub(prev_res)?;
    Some((res as f64 / wall as f64 * 100.0).min(100.0) as f32)
}

impl IntelDevice {
    /// `power<N>_max` on the resolved channel.
    fn power_limit_mw(&self) -> Option<u32> {
        power_cap_mw(self.hwmon.as_deref()?, self.power_channel?)
    }

    /// Cumulative `energy<N>_input` µJ on the resolved channel.
    fn energy_uj(&self) -> Option<u64> {
        read_parse(
            &self
                .hwmon
                .as_deref()?
                .join(self.power_channel?.energy_file()),
        )
    }

    /// The pkg-scope honesty label, when (and only when) power comes from xe's pkg
    /// channel.
    fn source_caveat(&self) -> Option<String> {
        (self.power_channel == Some(PowerChannel::Pkg)).then(|| PKG_POWER_CAVEAT.to_string())
    }
}

impl IntelDevice {
    /// xe per-GT freq dir (kernel 6.8+ layout; the fixtures model 6.11). tile0/gt0 is
    /// the primary render GT — a media GT's clock is not the "SM clock".
    fn xe_freq(&self) -> PathBuf {
        self.dev_path.join("tile0/gt0/freq0")
    }

    /// Current frequency, from the actual (measured) file. It reads 0 while the GT is
    /// power-gated in RC6 — that is "not clocked right now", not a measured rate, and
    /// in `--json` a literal 0 is indistinguishable from a measurement: per-field
    /// absence is the model's idiom for it. The requested file (`cur`) only covers an
    /// absent `act` file (old kernels) — it is never consulted for a sleeping GT,
    /// because claiming the requested clock while the GT sleeps would be a lie.
    fn act_freq(&self) -> ActFreq {
        let (act, cur) = match self.dialect {
            Dialect::I915 => (
                self.card_path.join("gt_act_freq_mhz"),
                self.card_path.join("gt_cur_freq_mhz"),
            ),
            Dialect::Xe => (
                self.xe_freq().join("act_freq"),
                self.xe_freq().join("cur_freq"),
            ),
        };
        match read_parse::<u32>(&act) {
            Some(0) => ActFreq::Asleep,
            Some(mhz) => ActFreq::Mhz(mhz),
            None => read_parse(&cur).map_or(ActFreq::Absent, ActFreq::Mhz),
        }
    }

    /// Cumulative RC6 (GT power-gated) residency, ms. i915: the per-GT
    /// `gt/gt0/rc6_residency_ms` (the render GT, matching the freq/throttle reads),
    /// falling back to the legacy card-level `power/rc6_residency_ms` on kernels without
    /// the gt/ tree. xe: `tile0/gt0/gtidle/idle_residency_ms` (GT-C6). Both are readable
    /// without privileges.
    fn rc6_residency_ms(&self) -> Option<u64> {
        match self.dialect {
            Dialect::I915 => read_parse(&self.card_path.join("gt/gt0/rc6_residency_ms"))
                .or_else(|| read_parse(&self.card_path.join("power/rc6_residency_ms"))),
            Dialect::Xe => read_parse(&self.dev_path.join("tile0/gt0/gtidle/idle_residency_ms")),
        }
    }

    /// Hardware maximum (RP0). `gt_max_freq_mhz`/`max_freq` are user-settable caps,
    /// not the hardware limit, so they are deliberately not read here.
    fn max_freq_mhz(&self) -> Option<u32> {
        match self.dialect {
            Dialect::I915 => read_parse(&self.card_path.join("gt_RP0_freq_mhz")),
            Dialect::Xe => read_parse(&self.xe_freq().join("rp0_freq")),
        }
    }

    /// Decode the per-GT throttle ("performance limit") reasons that BOTH drivers publish
    /// as one-bit-per-file sysfs flags — the metric `intel_gpu_top` still does not surface
    /// on xe, so this is the displacement story for that hardware. The two dialects expose
    /// the SAME nine reasons under different paths and different filename spellings
    /// (verified against the in-tree drivers, June 2026):
    ///
    /// - i915: `{card}/gt/gt0/throttle_reason_{status,pl1,pl2,pl4,thermal,prochot,ratl,vr_thermalert,vr_tdc}`,
    ///   created per-GT in `intel_gt_sysfs_pm.c`.
    /// - xe: `{dev}/tile0/gt0/freq0/throttle/{status,reason_pl1,reason_pl2,reason_pl4,reason_thermal,reason_prochot,reason_ratl,reason_vr_thermalert,reason_vr_tdc}`,
    ///   the "throttle" attribute group on the freq0 kobject in `xe_gt_throttle.c`.
    ///
    /// Each file contains 0 or 1. tile0/gt0 is the primary render GT, matching the freq
    /// reads above; a media GT throttling is not the render device's story.
    ///
    /// `status` is the GATE, never the union of the reason files: some kernels report a
    /// stale 1 in a reason file while `status` is 0 (the limit cleared but the latched
    /// reason bit lingers). Trusting `status` means we only ever narrate a throttle that
    /// is actually happening now — a confidently-wrong throttle event would kill the
    /// product's trust thesis.
    ///
    /// Observability split (§5.4): an absent/unreadable/garbage `status` file means this
    /// kernel exposes no working throttle interface for the GT — **unobservable**,
    /// `None`, never an asserted "not throttling". An explicit `0` IS an observation
    /// (`Some(default)`: the hardware says no limit is active), REGARDLESS of what the
    /// (possibly stale-latched) reason files say.
    ///
    /// The second half is the reasons in the driver's own terms (`PL1`, `RATL`, …) — the
    /// buckets fold PL1/PL2/PL4 into `power_cap` and RATL/VR into `other`, and a user who
    /// sees "other" deserves the readable, specific cause.
    fn throttle(&self) -> Option<(ThrottleReasons, Vec<String>)> {
        // Filenames differ per dialect; the meaning of each does not.
        let (dir, status, pl1, pl2, pl4, thermal, prochot, ratl, vr_thermalert, vr_tdc) =
            match self.dialect {
                Dialect::I915 => (
                    self.card_path.join("gt/gt0"),
                    "throttle_reason_status",
                    "throttle_reason_pl1",
                    "throttle_reason_pl2",
                    "throttle_reason_pl4",
                    "throttle_reason_thermal",
                    "throttle_reason_prochot",
                    "throttle_reason_ratl",
                    "throttle_reason_vr_thermalert",
                    "throttle_reason_vr_tdc",
                ),
                Dialect::Xe => (
                    self.xe_freq().join("throttle"),
                    "status",
                    "reason_pl1",
                    "reason_pl2",
                    "reason_pl4",
                    "reason_thermal",
                    "reason_prochot",
                    "reason_ratl",
                    "reason_vr_thermalert",
                    "reason_vr_tdc",
                ),
            };

        // Missing/unreadable status file: no throttle interface → unobservable (None).
        // An explicit "0": observed not-throttling — the reason files are not even
        // consulted (some report stale latched 1s). Garbage content is a broken
        // interface, which is unobservable too — refusing beats guessing.
        let status_raw = fs::read_to_string(dir.join(status)).ok()?;
        match status_raw.trim() {
            "1" => {}
            "0" => return Some((ThrottleReasons::default(), Vec::new())),
            _ => return None,
        }

        // status==1: something IS limiting performance. Map each recognized reason file
        // into the model's vocabulary; unreadable/absent reason files read as not-set.
        let r = |name: &str| read_throttle_bit(&dir.join(name));
        let reasons = ThrottleReasons {
            thermal: r(thermal),
            power_cap: r(pl1) || r(pl2) || r(pl4),
            hw_slowdown: r(prochot),
            // RATL (run-average thermal limit) and the VR alerts have no closer model
            // bucket than "other" — `detail` below names them.
            other: r(ratl) || r(vr_thermalert) || r(vr_tdc),
            sync_boost: false, // an NVIDIA-only concept; no Intel sysfs source.
        };
        let detail: Vec<String> = [
            (pl1, "PL1 (sustained power limit)"),
            (pl2, "PL2 (burst power limit)"),
            (pl4, "PL4 (peak current limit)"),
            (thermal, "thermal"),
            (prochot, "PROCHOT"),
            (ratl, "RATL (running-average thermal limit)"),
            (vr_thermalert, "VR thermal alert"),
            (vr_tdc, "VR TDC (voltage-regulator current limit)"),
        ]
        .into_iter()
        .filter(|(f, _)| r(f))
        .map(|(_, n)| n.to_string())
        .collect();
        // status says we're throttling but no reason file we recognize is set (a reason
        // bit this build doesn't map, or files the kernel didn't expose): assert the
        // honest minimum — throttling, cause unknown — rather than swallow the signal.
        if reasons.any() {
            Some((reasons, detail))
        } else {
            Some((
                ThrottleReasons {
                    other: true,
                    ..ThrottleReasons::default()
                },
                vec!["unspecified (status set, no reason file set)".into()],
            ))
        }
    }
}

/// Read a 0/1 throttle flag file: `true` only on an explicit "1". Absent, unreadable, or
/// non-"1" (including garbage) → `false`, so a broken/old kernel never fabricates a
/// throttle. Mirrors the "absence is normal" contract used everywhere else here.
fn read_throttle_bit(path: &Path) -> bool {
    read_trim(path).as_deref() == Some("1")
}

/// Enumerate `{root}/sys/class/drm/cardN` dirs whose vendor id is Intel (0x8086).
/// Connector nodes ("card2-DP-1") and render nodes are skipped; a card without a
/// PCI_SLOT_NAME has no stable identity and is skipped rather than guessed; an Intel
/// device bound to neither i915 nor xe speaks neither fdinfo dialect and is skipped.
fn discover(root: &Path) -> Vec<IntelDevice> {
    let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let idx: u32 = name.strip_prefix("card")?.parse().ok()?;
            Some((idx, e.path()))
        })
        .collect();
    cards.sort_by_key(|(idx, _)| *idx); // deterministic device order

    let mut devs = Vec::new();
    for (_, card_path) in cards {
        let dev_path = card_path.join("device");
        if read_trim(&dev_path.join("vendor")).as_deref() != Some("0x8086") {
            continue;
        }
        let dialect = match uevent_field(&dev_path, "DRIVER=").as_deref() {
            Some("i915") => Dialect::I915,
            Some("xe") => Dialect::Xe,
            _ => continue,
        };
        // An empty PCI_SLOT_NAME is no identity at all — skip, per the contract above,
        // rather than registering a ghost device with a blank id.
        let Some(pci) = uevent_field(&dev_path, "PCI_SLOT_NAME=").filter(|s| !s.is_empty()) else {
            continue;
        };
        let hwmon = first_hwmon(&dev_path);
        let power_channel = hwmon
            .as_deref()
            .and_then(|h| resolve_power_channel(h, dialect));
        devs.push(IntelDevice {
            integrated: on_bus_zero(&pci),
            id: DeviceId(pci.to_ascii_lowercase()),
            dialect,
            card_path,
            dev_path,
            hwmon,
            power_channel,
        });
    }
    devs
}

pub struct IntelBackend {
    root: PathBuf,
    devs: Vec<IntelDevice>,
    /// i915: per-(device, pid) render-engine watermark (cumulative busy-ns, wall ms).
    last_render: HashMap<(DeviceId, u32), (u64, u64)>,
    /// xe: per-(device, pid) rcs watermark (cumulative busy-cycles, total-cycles) —
    /// both axes are GT ticks, wall time is deliberately not part of this watermark.
    last_cycles: HashMap<(DeviceId, u32), (u64, u64)>,
    /// Per-device hwmon energy watermark (cumulative µJ, wall ms) for derived power.
    last_energy: HashMap<DeviceId, (u64, u64)>,
    /// Per-device RC6 residency watermark (cumulative ms, wall ms) for `rc6_pct`.
    last_rc6: HashMap<DeviceId, (u64, u64)>,
    /// The running kernel's (major, minor) from `{root}/proc/sys/kernel/osrelease`, read
    /// once — so "kernel too old" is only ever said when it is true.
    kernel: Option<(u32, u32)>,
    /// Per-device client-counter baseline for the device engine split.
    last_split: HashMap<DeviceId, EngineWatermark>,
    /// Per-device: engine classes any client has ever exposed this session.
    seen_classes: HashMap<DeviceId, [bool; 5]>,
    /// The scan `refresh_dynamic` took this tick, handed to `refresh_processes` so one
    /// tick walks `/proc/*/fdinfo` once (see [`SCAN_REUSE_MS`]).
    pending_scan: HashMap<DeviceId, FdinfoScan>,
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

impl IntelBackend {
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
                "no i915/xe devices under sys/class/drm".into(),
            ));
        }
        let process_hint = fdinfo_process_hint(&root);
        let kernel = read_trim(&root.join("proc/sys/kernel/osrelease"))
            .as_deref()
            .and_then(kernel_version);
        Ok(Self {
            root,
            devs,
            last_render: HashMap::new(),
            last_cycles: HashMap::new(),
            last_energy: HashMap::new(),
            last_rc6: HashMap::new(),
            kernel,
            last_split: HashMap::new(),
            seen_classes: HashMap::new(),
            pending_scan: HashMap::new(),
            process_hint,
            #[cfg(target_os = "linux")]
            pids: crate::proc_meta::PidCaches::new(),
        })
    }

    fn device(&self, dev: &DeviceId) -> Result<&IntelDevice, BackendError> {
        self.devs
            .iter()
            .find(|d| &d.id == dev)
            .ok_or_else(|| BackendError::DeviceNotFound(dev.clone()))
    }

    /// Advance the device's split baseline to `scan` and return the split since the
    /// previous one. `None` on the first scan, after an anonymous client, or whenever
    /// [`engine_split`] refuses the interval; the baseline advances regardless.
    fn update_split(
        &mut self,
        dev: &DeviceId,
        dialect: Dialect,
        scan: &FdinfoScan,
    ) -> Result<Vec<EngineUtil>, Option<&'static str>> {
        let seen = self.seen_classes.entry(dev.clone()).or_default();
        for classes in scan.clients.values() {
            for (i, c) in classes.iter().enumerate() {
                seen[i] |= c.busy.is_some();
            }
        }
        let seen = *seen;
        let prev = self.last_split.insert(
            dev.clone(),
            EngineWatermark {
                ts_ms: scan.ts_ms,
                clients: scan.clients.clone(),
            },
        );
        if scan.anonymous_client {
            // Next interval starts from a scan we could not account for: no baseline.
            self.last_split.remove(dev);
            return Err(Some(cause::CLIENT_CHURN));
        }
        // Why there is no split, named from what this scan saw — never a guess.
        if scan.clients.is_empty() {
            return Err(Some(cause::NO_CLIENTS));
        }
        if !seen.iter().any(|&s| s) {
            return Err(Some(match self.kernel {
                Some(k) if k < engine_counter_gate(dialect) => cause::KERNEL_TOO_OLD,
                _ => cause::NO_ENGINE_COUNTERS,
            }));
        }
        let Some(prev) = prev else {
            return Err(Some(cause::FIRST_SAMPLE));
        };
        if prev.clients.len() != scan.clients.len()
            || scan.clients.keys().any(|k| !prev.clients.contains_key(k))
        {
            return Err(Some(cause::CLIENT_CHURN));
        }
        // A class refused for a bad counter/capacity: no single honest cause to name.
        engine_split(dialect, &prev, scan.ts_ms, &scan.clients, &seen).ok_or(None)
    }
}

impl GpuBackend for IntelBackend {
    fn name(&self) -> &'static str {
        "intel"
    }

    fn devices(&mut self) -> Vec<DeviceId> {
        self.devs.iter().map(|d| d.id.clone()).collect()
    }

    fn static_info(&mut self, dev: &DeviceId) -> Result<StaticInfo, BackendError> {
        let d = self.device(dev)?;

        Ok(StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Intel,
            name: gpu_name(&self.root, &d.dev_path),
            backend: "intel".into(),
            // Dedicated VRAM only. i915 dGPUs expose it as card-level lmem_total_bytes;
            // an iGPU has no such file and shares system RAM, which must NOT be reported
            // as VRAM. xe has no VRAM-total sysfs at all (research 02) — honest None.
            mem_total_bytes: match d.dialect {
                Dialect::I915 => read_parse(&d.card_path.join("lmem_total_bytes")),
                Dialect::Xe => None,
            },
            // On the one resolved channel (card preferred, xe pkg fallback) — the same
            // channel `power_mw` derives from, so draw/limit is one physical scope.
            power_limit_mw: d.power_limit_mw(),
            max_sm_clock_mhz: d.max_freq_mhz(),
            // No sysfs source for the thermal-slowdown knee; claiming one would
            // mis-narrate throttle events. Honest absence.
            temp_slowdown_c: None,
            // i915/xe are in-tree drivers: the version IS the running kernel's, labeled
            // with the dialect that owns this device (the two read different fdinfo keys).
            driver_version: crate::proc_meta::in_tree_driver_version(
                &self.root,
                match d.dialect {
                    Dialect::I915 => "i915",
                    Dialect::Xe => "xe",
                },
            ),
            process_hint: self.process_hint.clone(),
            // sysfs/fdinfo numbers carry their plain meanings — except xe power read from
            // the pkg channel, which is package-scope, not whole-card, and says so.
            source_caveat: d.source_caveat(),
            // The PCI link files under the card describe the dGPU's internal switch port,
            // not the slot link — comparing against them would be a lie. Honest absence.
            pcie_max_gen: None,
            pcie_max_width: None,
            // The GT's frequency table (RPn/RP1, the user caps, boost): readable without
            // privilege, each absent one with its cause.
            limits: d.freq_limits(),
        })
    }

    fn refresh_dynamic(&mut self, dev: &DeviceId) -> Result<DynamicSample, BackendError> {
        let d = self.device(dev)?;
        let (pci, dialect, integrated) = (d.id.0.clone(), d.dialect, d.integrated);
        let act_freq = d.act_freq();
        let rc6_res = d.rc6_residency_ms();
        let hwmon = d.hwmon.clone();
        // The cap on the same resolved channel as power_mw, re-read per tick so a changed
        // PL1 is narrated (power_limit_changed).
        let power_limit_mw = d.power_limit_mw();
        let temp_c = d.hwmon.as_deref().and_then(|h| temp_c(h, d.dialect));
        let energy_uj = d.energy_uj();
        // Decode throttle reasons before any &mut self borrow below releases `d`.
        let (throttle, throttle_detail) = d.throttle().unzip();
        // The requested frequency, only while the GT is awake (see `requested_freq`).
        let requested_clock_mhz = d.requested_freq(act_freq);
        // What the energy counter is, observed: which absence cause it gets below.
        let energy_file = d.energy_uj().is_some();

        // One wall timestamp for the whole frame (per CLAUDE.md).
        let ts = now_ms();
        // Derived power from the cumulative energy counter; first sighting → None.
        let mut power_first = false;
        let power_mw = energy_uj.and_then(|cur| {
            let prev = self.last_energy.insert(dev.clone(), (cur, ts));
            power_first = prev.is_none();
            prev.and_then(|(p_uj, p_ts)| energy_delta_mw(p_uj, p_ts, cur, ts))
        });
        // RC6 residency share of the interval (cumulative ms → %), same watermark idiom.
        let mut rc6_first = false;
        let rc6_pct = rc6_res.and_then(|cur| {
            let prev = self.last_rc6.insert(dev.clone(), (cur, ts));
            rc6_first = prev.is_none();
            prev.and_then(|(p, p_ts)| residency_pct(p, p_ts, cur, ts))
        });

        // Per-engine split from fdinfo — only when the scan can see EVERY client
        // (root/CAP_SYS_PTRACE: no process hint). Unprivileged, a sum over just your own
        // clients would understate the device and read as a measurement → None. The scan
        // is stashed so this tick's `refresh_processes` reuses it instead of walking
        // /proc twice.
        let (engines, engines_cause) = if self.process_hint.is_none() {
            let scan = scan_fdinfo(&self.root, &pci);
            let split = self.update_split(dev, dialect, &scan);
            self.pending_scan.insert(dev.clone(), scan);
            match split {
                Ok(e) => (Some(e), None),
                Err(why) => (None, why),
            }
        } else {
            (None, Some(cause::NEEDS_PRIVILEGE))
        };
        // The busiest engine is the headline (as on WDDM), named by `util_engine`.
        let headline = engines.as_deref().and_then(busiest_engine);
        let (util_pct, util_engine) = match headline {
            Some(e) => (Some(e.pct), Some(e.name.clone())),
            None => (None, None),
        };

        let sm_clock_mhz = match act_freq {
            ActFreq::Mhz(m) => Some(m),
            ActFreq::Asleep | ActFreq::Absent => None,
        };
        let fan_rpm = hwmon.as_deref().and_then(fan_rpm);
        let temp_mem_c = hwmon.as_deref().and_then(|h| vram_temp_c(h, dialect));

        let mut sample = DynamicSample {
            ts_ms: ts,
            // Device-level busyness has no unprivileged source: the perf PMU needs
            // root/CAP_PERFMON (xe PMU 6.15+), and summing fdinfo across clients we may
            // not be able to see would understate. So util is the busiest engine of the
            // complete (privileged) fdinfo split, and None otherwise.
            util_pct,
            util_engine,
            // No reliable per-device counter: an iGPU has no VRAM, and xe exposes no
            // device-wide VRAM-used sysfs — per-process fdinfo totals are not a device
            // total under a privilege wall.
            mem_used_bytes: None,
            power_mw,
            temp_c,
            // hwmon fan (i915 6.12+/xe 6.16+) is RPM-only with no fan1_max; the model
            // carries percent-of-max, so there is no honest value to derive — the RPM
            // itself is `fan_rpm` below.
            fan_pct: None,
            sm_clock_mhz,
            // No unprivileged sysfs for the memory clock on either driver.
            mem_clock_mhz: None,
            // Video-engine busyness exists only per-process (fdinfo); the device-level
            // numbers live behind the same PMU privilege wall as util.
            encoder_pct: None,
            decoder_pct: None,
            // Per-GT throttle ("performance limit") reasons, decoded per dialect from the
            // one-bit-per-file sysfs flags (i915 gt/gt0/throttle_reason_*, xe
            // freq0/throttle/*). `status` is the gate — absent file → None (this kernel
            // exposes no throttle interface: unobservable, §5.4); status==0 →
            // Some(default): observed honest silence. This is the metric intel_gpu_top
            // still does not surface on xe.
            throttle,
            power_limit_mw,
            // See static_info: the card's link files describe its internal switch port.
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            // No unprivileged memory-controller busy counter on either driver.
            mem_bw_util_pct: None,
            // The hwmon energy counter is µJ on ONE scope (card, or xe pkg — see
            // `resolve_power_channel`); it is exposed as power, not re-labeled as
            // whole-device energy. Its absence cause is noted below from what exists.
            energy_mj: None,
            pstate: None,
            fan_rpm,
            temp_junction_c: None,
            temp_mem_c,
            voltage_mv: None,
            engines,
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
            rc6_pct,
            mig: None,
            nvlink: None,
            encoder_sessions: None,
            encoder_fps: None,
            encoder_latency_us: None,
            clocks_event: None,
            throttle_detail,
            // NVIDIA-only readings.
            mem_reserved_bytes: None,
            temp_margin_c: None,
            pcie_replay_count: None,
            fbc_sessions: None,
            fbc_fps: None,
            fbc_latency_us: None,
            requested_clock_mhz,
            absence: None,
        };
        // Observed causes (absence.rs): what THIS tick saw, so the UI never names a
        // false one — a sleeping GT is not "not exposed", an unprivileged run is not "an
        // old kernel".
        if act_freq == ActFreq::Asleep {
            sample.note_absent("sm_clock_mhz", cause::GT_ASLEEP);
            sample.note_absent("requested_clock_mhz", cause::GT_ASLEEP);
        }
        // The energy counter's cause, from what this device has: a counter that IS
        // read (as power), or an hwmon without one. No hwmon at all is named below
        // (integrated) or left to the structural reason (a dGPU on an older kernel).
        if energy_file {
            sample.note_absent("energy_mj", cause::ENERGY_AS_POWER);
        } else if hwmon.is_some() {
            sample.note_absent("energy_mj", cause::KEY_ABSENT);
        }
        if let Some(why) = engines_cause {
            sample.note_absent("util_pct", why);
            sample.note_absent("engines", why);
        }
        if rc6_first {
            sample.note_absent("rc6_pct", cause::FIRST_SAMPLE);
        }
        if power_first {
            sample.note_absent("power_mw", cause::FIRST_SAMPLE);
        }
        if integrated {
            // The iGPU has no hwmon, VRAM or slot link of its own: say that, rather
            // than a kernel gate that does not apply to it.
            if hwmon.is_none() {
                for f in [
                    "power_mw",
                    "power_limit_mw",
                    "temp_c",
                    "fan_pct",
                    "fan_rpm",
                    "temp_junction_c",
                    "temp_mem_c",
                    "voltage_mv",
                    "energy_mj",
                ] {
                    sample.note_absent(f, cause::INTEGRATED);
                }
            }
            for f in ["mem_used_bytes", "pcie_gen", "pcie_width"] {
                sample.note_absent(f, cause::INTEGRATED);
            }
        }
        Ok(sample)
    }

    fn refresh_processes(&mut self, dev: &DeviceId) -> Result<Vec<ProcessSample>, BackendError> {
        // A new refresh pass begins when a device repeats: prune the per-pid caches to
        // the pids the WHOLE finished pass listed (all devices), never per device.
        #[cfg(target_os = "linux")]
        self.pids.begin_device(dev);
        let (pci, dialect, integrated) = {
            let d = self.device(dev)?;
            (d.id.0.clone(), d.dialect, d.integrated)
        };
        // This tick's scan from `refresh_dynamic` when there is one (privileged runs),
        // else a fresh walk. Either way ONE wall timestamp covers the whole scan (one
        // timestamp per frame, per CLAUDE.md).
        let scan = match self.pending_scan.remove(dev) {
            Some(s) if now_ms().saturating_sub(s.ts_ms) <= SCAN_REUSE_MS => s,
            _ => scan_fdinfo(&self.root, &pci),
        };
        let ts = scan.ts_ms;
        // pid → max-merged fdinfo values across that pid's fds on this device.
        let by_pid = scan.by_pid;

        let mut out: Vec<ProcessSample> = Vec::with_capacity(by_pid.len());
        for (&pid, agg) in &by_pid {
            // Per-dialect watermark math; first sighting has no baseline → None. A
            // kernel below the dialect's gate never produces the keys, so util stays
            // None while the process itself is still listed.
            // The watermark is still advanced when the capacity is invalid, so a later
            // sane capacity has a baseline; only the reported rate is refused.
            let util_pct = match dialect {
                Dialect::I915 => agg.render_ns.and_then(|cur| {
                    let prev = self.last_render.insert((dev.clone(), pid), (cur, ts));
                    let cap = class_capacity(agg.render_capacity);
                    prev.zip(cap)
                        .and_then(|((p_ns, p_ts), cap)| engine_util_pct(p_ns, p_ts, cur, ts, cap))
                }),
                Dialect::Xe => match (agg.rcs_cycles, agg.rcs_total_cycles) {
                    (Some(c), Some(t)) => {
                        let prev = self.last_cycles.insert((dev.clone(), pid), (c, t));
                        let cap = class_capacity(agg.rcs_capacity);
                        prev.zip(cap)
                            .and_then(|((p_c, p_t), cap)| cycles_util_pct(p_c, p_t, c, t, cap))
                    }
                    _ => None,
                },
            };
            let mut p = ProcessSample {
                pid,
                name: comm_name(&self.root, pid),
                kind: agg.kind(),
                mem_bytes: agg.local_mem_bytes(),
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
                gpu_sysmem_bytes: agg.sysmem_bytes(),
                absence: None,
            };
            // An integrated GPU has no VRAM: its "—" says where the buffers are.
            if p.mem_bytes.is_none() && integrated {
                p.note_absent("mem_bytes", cause::INTEGRATED);
            }
            out.push(p);
        }
        // Drop watermarks for pids that vanished from this device (exited processes).
        self.last_render
            .retain(|(d, pid), _| d != dev || by_pid.contains_key(pid));
        self.last_cycles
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

    fn pct_ok(v: Option<f32>) {
        if let Some(v) = v {
            assert!(v.is_finite() && (0.0..=100.0).contains(&v), "util {v}");
        }
    }

    /// Two sightings of one client (`prev`, `cur`; both i915 and xe dialects), `dt_ms`
    /// apart: every utilization the rate math derives is `None` or a finite 0..=100.
    pub fn fdinfo(prev: &str, cur: &str, dt_ms: u64) {
        let (a, b) = (parse_fdinfo(prev), parse_fdinfo(cur));
        let _ = std::hint::black_box((a.local_mem_bytes(), b.local_mem_bytes(), b.kind()));
        for (p, c) in [
            (a.render_ns, b.render_ns),
            (a.video_ns, b.video_ns),
            (a.venh_ns, b.venh_ns),
            (a.compute_ns, b.compute_ns),
        ] {
            if let (Some(p), Some(c), Some(cap)) = (p, c, class_capacity(b.render_capacity)) {
                pct_ok(engine_util_pct(p, 1_000, c, 1_000 + dt_ms, cap));
            }
        }
        if let (Some(pc), Some(pt), Some(cc), Some(ct), Some(cap)) = (
            a.rcs_cycles,
            a.rcs_total_cycles,
            b.rcs_cycles,
            b.rcs_total_cycles,
            class_capacity(b.rcs_capacity),
        ) {
            pct_ok(cycles_util_pct(pc, pt, cc, ct, cap));
        }
        let mut merged = a;
        merged.merge_max(b);
        let _ = std::hint::black_box(merged.local_mem_bytes());
        if let Some(mw) = energy_delta_mw(0, 0, dt_ms.wrapping_mul(1_000_003), dt_ms) {
            std::hint::black_box(mw);
        }
    }
}

/// Break-it: fixed-seed randomized inputs over the i915/xe fdinfo dialects and the
/// rate math. Invariants: never panic; every utilization (per-process, per-engine,
/// device split) is `None` or a finite 0..=100; power never wraps.
#[cfg(test)]
mod fuzz;
