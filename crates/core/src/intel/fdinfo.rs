//! Per-process accounting from `/proc/<pid>/fdinfo` in BOTH dialects — i915
//! `drm-engine-*` ns and xe `drm-cycles-*`/`drm-total-cycles-*` — and the per-engine split,
//! which is None unless every client was readable and none came or went.

use super::*;

/// The engine classes the per-engine split reports, in display order:
/// `(display name, i915 fdinfo class, xe fdinfo class)`. One vendor, two drivers naming
/// the same hardware engines differently (`drm-engine-video` vs `drm-cycles-vcs`); the
/// split uses the i915/intel_gpu_top names for both so an Arc on either driver reads the
/// same. Other vendors' engines are never mapped onto these names.
pub(super) const ENGINE_CLASSES: [(&str, &str, &str); 5] = [
    ("render", "render", "rcs"),
    ("copy", "copy", "bcs"),
    ("video", "video", "vcs"),
    ("video-enhance", "video-enhance", "vecs"),
    ("compute", "compute", "ccs"),
];

/// One engine class's raw counters from one fdinfo blob. i915: `busy` = cumulative
/// busy-ns, `total` unused. xe: `busy` = busy-cycles, `total` = the class's own
/// `drm-total-cycles-*` base. `capacity` is the raw `drm-engine-capacity-*` (see
/// [`class_capacity`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ClassCounter {
    pub(super) busy: Option<u64>,
    pub(super) total: Option<u64>,
    pub(super) capacity: Option<u64>,
}

/// Route one fdinfo key into the per-class counters, for both dialects. Returns nothing:
/// keys that are not engine counters are simply not ours.
pub(super) fn parse_engine_key(classes: &mut [ClassCounter; 5], key: &str, val: &str) {
    for (i, (_, i915, xe)) in ENGINE_CLASSES.iter().enumerate() {
        let c = &mut classes[i];
        if key.strip_prefix("drm-engine-capacity-") == Some(i915)
            || key.strip_prefix("drm-engine-capacity-") == Some(xe)
        {
            c.capacity = Some(val.parse().unwrap_or(0));
        } else if key.strip_prefix("drm-engine-") == Some(i915) {
            c.busy = parse_suffixed(val, "ns");
        } else if key.strip_prefix("drm-cycles-") == Some(xe) {
            c.busy = val.parse().ok();
        } else if key.strip_prefix("drm-total-cycles-") == Some(xe) {
            c.total = val.parse().ok();
        }
    }
}

/// The fdinfo keys this backend consumes, across BOTH dialects (the key sets are
/// disjoint, so one parser serves both). Anything missing — older kernel (i915 engine
/// busy-ns 5.19+, per-process memory 6.8+, xe cycles 6.11+), non-DRM fd — simply stays
/// `None`: the process is still listed, its absent columns are honest.
#[derive(Default)]
pub(super) struct FdinfoDrm {
    pub(super) pdev: Option<String>,
    // i915 dialect: cumulative per-engine-class busy-ns.
    pub(super) render_ns: Option<u64>,
    pub(super) video_ns: Option<u64>,
    pub(super) venh_ns: Option<u64>,
    pub(super) compute_ns: Option<u64>,
    // `drm-engine-capacity-<class>` for the class utilization is computed from (i915
    // `render`, xe `rcs`). Raw: absent stays `None` (the spec's "assume 1"); a present
    // but zero/unparsable value is stored as `Some(0)` — see [`class_capacity`].
    pub(super) render_capacity: Option<u64>,
    pub(super) rcs_capacity: Option<u64>,
    // xe dialect: cumulative busy-cycles and the matching elapsed-cycles base, in
    // GT-clock ticks (NOT time units — see `cycles_util_pct`).
    pub(super) rcs_cycles: Option<u64>,
    pub(super) rcs_total_cycles: Option<u64>,
    pub(super) vcs_cycles: Option<u64>,
    pub(super) vecs_cycles: Option<u64>,
    pub(super) ccs_cycles: Option<u64>,
    // Device-local memory, instance 0 only: i915 names the region "local0", xe names
    // it "vram0". System-RAM regions are NEVER folded in here — an iGPU's buffers in
    // system memory must not masquerade as VRAM.
    pub(super) total_local_bytes: Option<u64>,
    pub(super) resident_local_bytes: Option<u64>,
    // GPU buffers in SYSTEM RAM, kept apart (`ProcessSample::gpu_sysmem_bytes`): i915's
    // "system0" region (kernel 6.8+), xe's "system" and "gtt" TTM placements (a buffer
    // sits in exactly one placement, so the two add). "stolen" is firmware-reserved
    // memory, not the process's system RAM — never read.
    pub(super) total_sys_bytes: Option<u64>,
    pub(super) resident_sys_bytes: Option<u64>,
    pub(super) total_gtt_bytes: Option<u64>,
    pub(super) resident_gtt_bytes: Option<u64>,
    /// `drm-client-id`: one DRM client (open file description). Two fds dup'd from one
    /// open share it and print identical counters, so the device engine split counts
    /// each client id once.
    pub(super) client_id: Option<u64>,
    /// Every engine class's counters, both dialects (feeds the device engine split).
    pub(super) classes: [ClassCounter; 5],
}

impl FdinfoDrm {
    /// Max-merge across one pid's many fds on the same device: the fds describe the same
    /// client's buffers, so summing would double-count — max keeps the fullest view.
    pub(super) fn merge_max(&mut self, other: FdinfoDrm) {
        fn mx(a: &mut Option<u64>, b: Option<u64>) {
            *a = match (*a, b) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (x, y) => x.or(y),
            };
        }
        mx(&mut self.render_ns, other.render_ns);
        mx(&mut self.video_ns, other.video_ns);
        mx(&mut self.venh_ns, other.venh_ns);
        mx(&mut self.compute_ns, other.compute_ns);
        mx(&mut self.render_capacity, other.render_capacity);
        mx(&mut self.rcs_capacity, other.rcs_capacity);
        mx(&mut self.rcs_cycles, other.rcs_cycles);
        mx(&mut self.rcs_total_cycles, other.rcs_total_cycles);
        mx(&mut self.vcs_cycles, other.vcs_cycles);
        mx(&mut self.vecs_cycles, other.vecs_cycles);
        mx(&mut self.ccs_cycles, other.ccs_cycles);
        mx(&mut self.total_local_bytes, other.total_local_bytes);
        mx(&mut self.resident_local_bytes, other.resident_local_bytes);
        mx(&mut self.total_sys_bytes, other.total_sys_bytes);
        mx(&mut self.resident_sys_bytes, other.resident_sys_bytes);
        mx(&mut self.total_gtt_bytes, other.total_gtt_bytes);
        mx(&mut self.resident_gtt_bytes, other.resident_gtt_bytes);
    }

    /// GPU buffers in system RAM: per region `drm-total-*` preferred, `drm-resident-*`
    /// the fallback (like [`Self::local_mem_bytes`]); xe's "system" and "gtt" placements
    /// add (checked — a garbage sum is no reading). `None` when neither region is
    /// reported (i915 before 6.8).
    pub(super) fn sysmem_bytes(&self) -> Option<u64> {
        let sys = self.total_sys_bytes.or(self.resident_sys_bytes);
        let gtt = self.total_gtt_bytes.or(self.resident_gtt_bytes);
        match (sys, gtt) {
            (Some(a), Some(b)) => a.checked_add(b),
            (a, b) => a.or(b),
        }
    }

    /// `drm-total-<region>` (all buffers) preferred; `drm-resident-<region>` is the
    /// fallback when a kernel exposes only the resident split.
    pub(super) fn local_mem_bytes(&self) -> Option<u64> {
        self.total_local_bytes.or(self.resident_local_bytes)
    }

    /// Honest kind attribution: a busy video/video-enhance engine is decisively media
    /// (rendered to the table as Graphics); a busy compute engine (i915 CCS class /
    /// xe ccs) is decisively Compute. Render-only activity stays Unknown — the render
    /// engine runs BOTH 3D and pre-CCS GPGPU, so calling it either would be a guess.
    pub(super) fn kind(&self) -> ProcessKind {
        // Per-field "is any busy" checks, never a sum: these are unvalidated u64s from
        // fdinfo, and summing values near u64::MAX panics debug builds / wraps in
        // release. (Blobs parse before the pdev filter, so one corrupt blob anywhere
        // in /proc would take the whole scan down.)
        let any_busy = |fields: &[Option<u64>]| fields.iter().any(|f| f.is_some_and(|v| v > 0));
        if any_busy(&[
            self.video_ns,
            self.venh_ns,
            self.vcs_cycles,
            self.vecs_cycles,
        ]) {
            ProcessKind::Graphics
        } else if any_busy(&[self.compute_ns, self.ccs_cycles]) {
            ProcessKind::Compute
        } else {
            ProcessKind::Unknown
        }
    }
}

/// Parse one fdinfo blob ("key:\tvalue" lines). i915 engine values carry a mandatory
/// "ns" suffix; xe cycle counters are bare uints (no unit is the unit, per
/// drm-usage-stats); memory values follow `drm_print_memory_stats` scaling — bytes by
/// default, "KiB"/"MiB" when the kernel scaled them. Guessing units is the classic
/// fdinfo parsing bug, so each key gets exactly its documented unit handling.
pub(super) fn parse_fdinfo(contents: &str) -> FdinfoDrm {
    let mut out = FdinfoDrm::default();
    for line in contents.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let val = val.trim();
        parse_engine_key(&mut out.classes, key.trim(), val);
        match key.trim() {
            "drm-pdev" => out.pdev = Some(val.to_ascii_lowercase()),
            "drm-client-id" => out.client_id = val.parse().ok(),
            "drm-engine-render" => out.render_ns = parse_suffixed(val, "ns"),
            "drm-engine-video" => out.video_ns = parse_suffixed(val, "ns"),
            "drm-engine-video-enhance" => out.venh_ns = parse_suffixed(val, "ns"),
            "drm-engine-compute" => out.compute_ns = parse_suffixed(val, "ns"),
            // A present capacity key that is zero or garbage is kept as Some(0) (invalid),
            // NOT folded into absence: absence legitimately means 1, garbage does not.
            "drm-engine-capacity-render" => out.render_capacity = Some(val.parse().unwrap_or(0)),
            "drm-engine-capacity-rcs" => out.rcs_capacity = Some(val.parse().unwrap_or(0)),
            "drm-cycles-rcs" => out.rcs_cycles = val.parse().ok(),
            "drm-total-cycles-rcs" => out.rcs_total_cycles = val.parse().ok(),
            "drm-cycles-vcs" => out.vcs_cycles = val.parse().ok(),
            "drm-cycles-vecs" => out.vecs_cycles = val.parse().ok(),
            "drm-cycles-ccs" => out.ccs_cycles = val.parse().ok(),
            "drm-total-local0" | "drm-total-vram0" => {
                out.total_local_bytes = parse_mem_bytes(val);
            }
            "drm-resident-local0" | "drm-resident-vram0" => {
                out.resident_local_bytes = parse_mem_bytes(val);
            }
            "drm-total-system0" | "drm-total-system" => out.total_sys_bytes = parse_mem_bytes(val),
            "drm-resident-system0" | "drm-resident-system" => {
                out.resident_sys_bytes = parse_mem_bytes(val);
            }
            "drm-total-gtt" => out.total_gtt_bytes = parse_mem_bytes(val),
            "drm-resident-gtt" => out.resident_gtt_bytes = parse_mem_bytes(val),
            _ => {}
        }
    }
    out
}

pub(super) fn parse_suffixed(val: &str, unit: &str) -> Option<u64> {
    val.strip_suffix(unit)?.trim().parse().ok()
}

/// drm-usage-stats memory value: bytes by default, the kernel's print helper scales to
/// "KiB"/"MiB" when evenly divisible. Scaling is overflow-checked: a count that exceeds
/// u64 bytes cannot be real memory, and unchecked `*` would panic a debug build or wrap
/// to a fabricated number in release.
pub(super) fn parse_mem_bytes(val: &str) -> Option<u64> {
    if let Some(kib) = val.strip_suffix("KiB") {
        return kib.trim().parse::<u64>().ok()?.checked_mul(1024);
    }
    if let Some(mib) = val.strip_suffix("MiB") {
        return mib.trim().parse::<u64>().ok()?.checked_mul(1024 * 1024);
    }
    val.parse().ok()
}

/// Resolve a raw `drm-engine-capacity-<class>` value (drm-usage-stats): the number of
/// identical hardware engines the class's counters are summed across. Absent → 1 (the
/// spec's stated default). Zero is disallowed by the spec and garbage is not a number,
/// so both → `None`: the class's utilization is refused rather than divided by a
/// capacity we made up.
pub(super) fn class_capacity(raw: Option<u64>) -> Option<u64> {
    match raw {
        None => Some(1),
        Some(0) => None,
        Some(c) => Some(c),
    }
}

/// i915 utilization: engine counters are cumulative busy-NANOSECONDS, so utilization is
/// the busy delta over capacity × WALL time between two sightings — a class of N
/// identical engines can accrue N × wall busy-ns. No baseline (first sighting) or a
/// counter that went backwards (pid reuse re-created the client) → `None`, never a
/// guess. The clamp is a last-resort guard against inconsistent counters, not the math.
pub(super) fn engine_util_pct(
    prev_ns: u64,
    prev_ts_ms: u64,
    cur_ns: u64,
    cur_ts_ms: u64,
    capacity: u64,
) -> Option<f32> {
    let wall_ms = cur_ts_ms.checked_sub(prev_ts_ms)?;
    if wall_ms == 0 || capacity == 0 {
        return None;
    }
    let busy_ns = cur_ns.checked_sub(prev_ns)?;
    let pct = busy_ns as f64 / (wall_ms as f64 * 1_000_000.0 * capacity as f64) * 100.0;
    Some(pct.min(100.0) as f32)
}

/// xe utilization: `drm-cycles-*` are GT-clock ticks, paired with a `drm-total-cycles-*`
/// elapsed base in the SAME ticks. Utilization is Δbusy-cycles / Δtotal-cycles — NOT
/// divided by wall time. Dividing cycle counts by wall nanoseconds is the classic
/// i915→xe porting bug: GT-clock frequency changes with DVFS, so cycles have no fixed
/// time value and only the kernel-provided base is a valid denominator. A multi-engine
/// class (`drm-engine-capacity` > 1) sums busy-cycles across its instances, so the
/// denominator is capacity × Δtotal (research 07 §3.2) — dividing by Δtotal alone and
/// clamping would report a half-busy 2-engine class as 100%. The clamp that remains is
/// a last-resort guard against inconsistent counters, not the math.
pub(super) fn cycles_util_pct(
    prev_c: u64,
    prev_t: u64,
    cur_c: u64,
    cur_t: u64,
    capacity: u64,
) -> Option<f32> {
    let total = cur_t.checked_sub(prev_t)?;
    if total == 0 || capacity == 0 {
        return None;
    }
    let busy = cur_c.checked_sub(prev_c)?;
    let pct = busy as f64 / (total as f64 * capacity as f64) * 100.0;
    Some(pct.min(100.0) as f32)
}

/// One fdinfo scan of `/proc` for one device: the per-pid merged view the process table
/// reads, plus each DRM client's engine counters for the device split.
pub(super) struct FdinfoScan {
    /// Wall ms of the scan — the single timestamp every rate from it is taken against.
    pub(super) ts_ms: u64,
    pub(super) by_pid: HashMap<u32, FdinfoDrm>,
    /// `drm-client-id` → that client's per-class counters (first fd wins; dup'd fds of one
    /// client print identical counters).
    pub(super) clients: HashMap<u64, [ClassCounter; 5]>,
    /// A client of this device printed no `drm-client-id`: it cannot be deduped against
    /// its dup'd fds, so this scan cannot produce a device engine split.
    pub(super) anonymous_client: bool,
}

/// Walk `{root}/proc/*/fdinfo/*` once, keeping the DRM clients of device `pci`. Other
/// users' fdinfo is unreadable without root/CAP_SYS_PTRACE and is skipped silently — the
/// static-info hint already explains that incompleteness.
pub(super) fn scan_fdinfo(root: &Path, pci: &str) -> FdinfoScan {
    let mut scan = FdinfoScan {
        ts_ms: now_ms(),
        by_pid: HashMap::new(),
        clients: HashMap::new(),
        anonymous_client: false,
    };
    let Ok(entries) = fs::read_dir(root.join("proc")) else {
        return scan;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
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
            if info.pdev.as_deref() != Some(pci) {
                continue;
            }
            match info.client_id {
                Some(id) => {
                    scan.clients.entry(id).or_insert(info.classes);
                }
                None => scan.anonymous_client = true,
            }
            scan.by_pid.entry(pid).or_default().merge_max(info);
        }
    }
    scan
}

/// How old a scan stashed by `refresh_dynamic` may be and still serve the same tick's
/// `refresh_processes` (the collector calls them back to back; anything older is a
/// different moment and is rescanned).
pub(super) const SCAN_REUSE_MS: u64 = 1_000;

/// The previous scan's client counters, the baseline the next split differences against.
pub(super) struct EngineWatermark {
    pub(super) ts_ms: u64,
    pub(super) clients: HashMap<u64, [ClassCounter; 5]>,
}

/// Device per-engine busy %, summed over every DRM client of the device between two scans.
///
/// Only ever called on a COMPLETE view (the caller gates on full fdinfo visibility —
/// root/CAP_SYS_PTRACE): a sum over just your own clients would understate the device
/// and read as a measurement. Within that, the split is refused (`None`) whenever this
/// interval is not fully accounted for: the client set changed (a new client has no
/// baseline; a vanished one took its last busy slice with it), or any counter of a class
/// is missing on one side, went backwards, or has an invalid capacity — that class is
/// dropped rather than reported low. `seen` lists the classes this device has ever
/// exposed; with an unchanged, complete client set, a class no client used is a measured
/// 0%. Per-class math is the dialect's own: i915 busy-ns over capacity × wall time, xe
/// busy-cycles over capacity × the class's total-cycles base.
pub(super) fn engine_split(
    dialect: Dialect,
    prev: &EngineWatermark,
    cur_ts_ms: u64,
    cur: &HashMap<u64, [ClassCounter; 5]>,
    seen: &[bool; 5],
) -> Option<Vec<EngineUtil>> {
    if prev.clients.len() != cur.len() || cur.keys().any(|k| !prev.clients.contains_key(k)) {
        return None;
    }
    let mut out = Vec::new();
    'class: for (i, (name, _, _)) in ENGINE_CLASSES.iter().enumerate() {
        if !seen[i] {
            continue;
        }
        let mut pct = 0.0f64;
        for (id, now) in cur {
            let (p, c) = (prev.clients[id][i], now[i]);
            let share = match (p.busy, c.busy) {
                // This client exposes no counter for the class (none on either side).
                (None, None) => continue,
                (Some(pb), Some(cb)) => {
                    let Some(cap) = class_capacity(c.capacity) else {
                        continue 'class;
                    };
                    match dialect {
                        Dialect::I915 => engine_util_pct(pb, prev.ts_ms, cb, cur_ts_ms, cap),
                        Dialect::Xe => p
                            .total
                            .zip(c.total)
                            .and_then(|(pt, ct)| cycles_util_pct(pb, pt, cb, ct, cap)),
                    }
                }
                _ => None,
            };
            match share {
                Some(v) => pct += f64::from(v),
                None => continue 'class,
            }
        }
        out.push(EngineUtil {
            name: (*name).to_string(),
            pct: pct.min(100.0) as f32,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// The busiest engine as the device headline (`util_pct` + `util_engine`), the same
/// Task-Manager-comparable convention the WDDM backend uses. Ties go to the earlier class
/// in display order (render first).
pub(super) fn busiest_engine(engines: &[EngineUtil]) -> Option<&EngineUtil> {
    engines
        .iter()
        .fold(None, |best: Option<&EngineUtil>, e| match best {
            Some(b) if b.pct >= e.pct => Some(b),
            _ => Some(e),
        })
}

/// `/proc/self/status` says whether the fdinfo scan can see every user's processes:
/// euid 0, or CAP_SYS_PTRACE (bit 19) in the effective capability mask.
pub(super) fn status_grants_full_proc_scan(status: &str) -> bool {
    const CAP_SYS_PTRACE: u32 = 19;
    for line in status.lines() {
        if let Some(uids) = line.strip_prefix("Uid:") {
            // Fields: real, effective, saved, fs — effective is what access checks use.
            if uids.split_whitespace().nth(1) == Some("0") {
                return true;
            }
        }
        if let Some(mask) = line.strip_prefix("CapEff:") {
            if let Ok(bits) = u64::from_str_radix(mask.trim(), 16) {
                if bits & (1 << CAP_SYS_PTRACE) != 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// `StaticInfo::process_hint` for unprivileged runs: other users' fdinfo is unreadable
/// without root/CAP_SYS_PTRACE, so the process table is honestly incomplete — say so up
/// front instead of pretending it covers the machine. An unreadable status file reads as
/// unprivileged: overstating incompleteness is safe, understating it would be a lie.
pub(super) fn fdinfo_process_hint(root: &Path) -> Option<String> {
    let full = fs::read_to_string(root.join("proc/self/status"))
        .is_ok_and(|s| status_grants_full_proc_scan(&s));
    (!full)
        .then(|| "showing your processes only — others need root or CAP_SYS_PTRACE (fdinfo)".into())
}
