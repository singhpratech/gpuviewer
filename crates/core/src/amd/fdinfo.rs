//! Per-process accounting from `/proc/<pid>/fdinfo` (`drm-engine-*` ns, `drm-memory-*`),
//! turned into engine utilization between two reads.

use super::*;

/// amdgpu's fdinfo engine names (amdgpu_fdinfo.c `amdgpu_ip_name`), in the index order the
/// per-pid engine arrays use. UVD and VCN decode both print "dec" (an ASIC has one or the
/// other); "enc_1" is the separate UVD-encode ring on UVD-era parts; "jpeg" is VCN's JPEG
/// engine; "vpe" (video processing) exists from GFX 11.5. The kernel omits an engine line
/// whose counter is still zero.
pub(super) const ENGINES: [&str; 8] = [
    "gfx", "compute", "dma", "dec", "enc", "enc_1", "jpeg", "vpe",
];
/// Index of "compute" in [`ENGINES`] — the one engine that decides `ProcessKind`.
pub(super) const ENGINE_COMPUTE: usize = 1;

/// Per-engine cumulative busy-ns, indexed like [`ENGINES`].
pub(super) type EngineNs = [Option<u64>; ENGINES.len()];

pub(super) fn max_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

/// The fdinfo keys this backend consumes. Anything missing (older kernel, non-DRM fd)
/// simply stays `None` — kernel gates: the fdinfo node exists from 5.14, but the
/// parseable `drm-*` dialect (and so `drm-pdev`) is 5.19+.
#[derive(Default)]
pub(super) struct FdinfoDrm {
    pub(super) pdev: Option<String>,
    /// The 5.14–5.18 dialect's bare `pdev:` key. Only used to RECOGNISE an attached client
    /// whose data this backend does not parse — never to attribute one.
    pub(super) pre_5_19_pdev: Option<String>,
    /// `drm-memory-vram` — amdgpu's legacy, documented-deprecated alias of
    /// `drm-resident-vram`, always in KiB.
    pub(super) vram_legacy_kib: Option<u64>,
    /// `drm-resident-vram` — the standardized key (`drm_print_memory_stats`), in bytes
    /// after unit scaling. Preferred over the legacy alias when both are present.
    pub(super) vram_resident_bytes: Option<u64>,
    pub(super) engine_ns: EngineNs,
}

impl FdinfoDrm {
    /// Max-merge across one pid's many fds on the same device: the fds describe the same
    /// client's buffers, so summing would double-count — max keeps the fullest view.
    pub(super) fn merge_max(&mut self, other: FdinfoDrm) {
        self.vram_legacy_kib = max_opt(self.vram_legacy_kib, other.vram_legacy_kib);
        self.vram_resident_bytes = max_opt(self.vram_resident_bytes, other.vram_resident_bytes);
        for (a, b) in self.engine_ns.iter_mut().zip(other.engine_ns) {
            *a = max_opt(*a, b);
        }
    }

    /// VRAM held by the client: the standardized `drm-resident-vram` when the kernel
    /// prints it, else the legacy KiB alias. Only the VRAM region is read — GTT/CPU
    /// regions, `drm-total-*`, and `amd-requested-*` are different claims and are never
    /// substituted or summed in.
    pub(super) fn vram_bytes(&self) -> Option<u64> {
        self.vram_resident_bytes
            .or_else(|| self.vram_legacy_kib.and_then(kib_to_bytes))
    }
}

/// Parse one fdinfo blob ("key:\tvalue" lines). Unit handling is per key and strict,
/// because guessing units is exactly the classic AMD-parsing bug this module's tests
/// exist to prevent: engine counters require "ns"; the legacy `drm-memory-vram` requires
/// "KiB"; the standardized `drm-resident-vram` follows [`parse_drm_size_bytes`].
pub(super) fn parse_fdinfo(contents: &str) -> FdinfoDrm {
    let mut out = FdinfoDrm::default();
    for line in contents.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let val = val.trim();
        match key.trim() {
            "drm-pdev" => out.pdev = Some(val.to_ascii_lowercase()),
            "pdev" => out.pre_5_19_pdev = Some(val.to_ascii_lowercase()),
            "drm-memory-vram" => out.vram_legacy_kib = parse_suffixed(val, "KiB"),
            "drm-resident-vram" => out.vram_resident_bytes = parse_drm_size_bytes(val),
            key => {
                let Some(i) = key
                    .strip_prefix("drm-engine-")
                    .and_then(|name| ENGINES.iter().position(|e| *e == name))
                else {
                    continue;
                };
                // A repeated key ("dec" from both UVD and VCN rings) keeps the max, the
                // same no-double-count rule as the cross-fd merge.
                out.engine_ns[i] = max_opt(out.engine_ns[i], parse_suffixed(val, "ns"));
            }
        }
    }
    out
}

pub(super) fn parse_suffixed(val: &str, unit: &str) -> Option<u64> {
    val.strip_suffix(unit)?.trim().parse().ok()
}

/// A standardized DRM memory-stat value (`drm_print_memory_stats` → `print_size` in
/// drm_file.c; drm-usage-stats.rst: "Default unit shall be bytes with optional unit
/// specifiers of 'KiB' or 'MiB'"). The kernel scales a value to KiB/MiB only when it is
/// exactly divisible, so all three spellings occur in the wild: "12345" (bytes),
/// "1536 KiB", "512 MiB". Any other suffix (GiB is not in the ABI) or a non-number is a
/// value we do not understand → `None`; overflow is `None`, never a wrapped number.
pub(super) fn parse_drm_size_bytes(val: &str) -> Option<u64> {
    let (num, mult) = if let Some(n) = val.strip_suffix("MiB") {
        (n, 1024 * 1024)
    } else if let Some(n) = val.strip_suffix("KiB") {
        (n, 1024)
    } else {
        (val, 1)
    };
    let n: u64 = num.trim().parse().ok()?;
    n.checked_mul(mult)
}

/// KiB → bytes, overflow-checked: a count that exceeds u64 bytes cannot be real memory.
/// Unchecked `* 1024` would panic a debug build (taking down the scan for EVERY device,
/// since blobs parse before the pdev filter) and silently wrap to a fabricated number in
/// release — exactly the confidently-wrong output this product must never emit.
pub(super) fn kib_to_bytes(kib: u64) -> Option<u64> {
    kib.checked_mul(1024)
}

/// fdinfo engine counters are cumulative busy-ns; utilization is the delta between two
/// sightings over wall time. No baseline (first sighting) or a counter that went
/// backwards (pid reuse re-created the client) → `None`, never a guess.
pub(super) fn engine_util_pct(
    prev_ns: u64,
    prev_ts_ms: u64,
    cur_ns: u64,
    cur_ts_ms: u64,
) -> Option<f32> {
    let wall_ms = cur_ts_ms.checked_sub(prev_ts_ms)?;
    if wall_ms == 0 {
        return None;
    }
    let busy_ns = cur_ns.checked_sub(prev_ns)?;
    let pct = busy_ns as f64 / (wall_ms as f64 * 1_000_000.0) * 100.0;
    Some(pct.min(100.0) as f32)
}

/// Per-process util = the BUSIEST engine's busy-time fraction over the window (max, never
/// a sum: each engine is an independent ring, and summing would double-count and exceed
/// 100). Media engines count, so a VAAPI/AMF-only client (dec/enc/jpeg/vpe) gets a real
/// number instead of `None`. Only engines with a baseline on both sides contribute — an
/// engine line that first appears this tick is a baseline, not a guess. Any counter that
/// went backwards means the client was re-created (pid reuse): no claim at all. No
/// engine with two sightings (first sighting, or a client with no engine lines) → `None`,
/// never a fabricated 0%.
pub(super) fn busiest_engine_util_pct(
    prev: &EngineNs,
    prev_ts_ms: u64,
    cur: &EngineNs,
    cur_ts_ms: u64,
) -> Option<f32> {
    let mut best: Option<f32> = None;
    for (p, c) in prev.iter().zip(cur) {
        let (Some(p), Some(c)) = (*p, *c) else {
            continue;
        };
        if c < p {
            return None;
        }
        let u = engine_util_pct(p, prev_ts_ms, c, cur_ts_ms)?;
        best = Some(best.map_or(u, |b| b.max(u)));
    }
    best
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
