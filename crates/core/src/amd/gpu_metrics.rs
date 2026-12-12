//! The versioned packed `gpu_metrics` binary (v1.0–v3.0): per-revision throttler-bit
//! layouts mapped to the cross-vendor reasons, the media-engine clocks, and residency
//! counters turned into per-interval throttle fractions. Per-version offsets AND units.

use super::*;

/// The common header every `gpu_metrics_v*` opens with (kgd_pp_interface.h
/// `struct metrics_table_header`): `u16 structure_size; u8 format_revision;
/// u8 content_revision;` — 4 bytes, no trailing padding.
pub(super) const HEADER_LEN: usize = 4;

/// Read a little-endian `u32` at `off`, or `None` if it would run past the buffer.
pub(super) fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let bytes = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Read a little-endian `u64` at `off`, or `None` if it would run past the buffer.
pub(super) fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let bytes = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

// ASIC-INDEPENDENT throttler bits (`indep_throttle_status`), from amdgpu_smu.h
// `SMU_THROTTLER_*_BIT`. These are normalised by the driver across ASICs, so unlike the
// legacy `throttle_status` they are safe to map to specific causes.
//
// Power group (PPT = package power tracking, SPL/FPPT/SPPT = APU power limits):
pub(super) const SMU_THROTTLER_PPT0_BIT: u32 = 0;
pub(super) const SMU_THROTTLER_PPT1_BIT: u32 = 1;
pub(super) const SMU_THROTTLER_PPT2_BIT: u32 = 2;
pub(super) const SMU_THROTTLER_PPT3_BIT: u32 = 3;
pub(super) const SMU_THROTTLER_SPL_BIT: u32 = 4;
pub(super) const SMU_THROTTLER_FPPT_BIT: u32 = 5;
pub(super) const SMU_THROTTLER_SPPT_BIT: u32 = 6;
pub(super) const SMU_THROTTLER_SPPT_APU_BIT: u32 = 7;
// Current group (TDC = thermal design current, EDC = electrical design current, APCC):
pub(super) const SMU_THROTTLER_TDC_GFX_BIT: u32 = 16;
pub(super) const SMU_THROTTLER_TDC_SOC_BIT: u32 = 17;
pub(super) const SMU_THROTTLER_TDC_MEM_BIT: u32 = 18;
pub(super) const SMU_THROTTLER_TDC_VDD_BIT: u32 = 19;
pub(super) const SMU_THROTTLER_TDC_CVIP_BIT: u32 = 20;
pub(super) const SMU_THROTTLER_EDC_CPU_BIT: u32 = 21;
pub(super) const SMU_THROTTLER_EDC_GFX_BIT: u32 = 22;
pub(super) const SMU_THROTTLER_APCC_BIT: u32 = 23;
// Temperature group:
pub(super) const SMU_THROTTLER_TEMP_GPU_BIT: u32 = 32;
pub(super) const SMU_THROTTLER_TEMP_CORE_BIT: u32 = 33;
pub(super) const SMU_THROTTLER_TEMP_MEM_BIT: u32 = 34;
pub(super) const SMU_THROTTLER_TEMP_EDGE_BIT: u32 = 35;
pub(super) const SMU_THROTTLER_TEMP_HOTSPOT_BIT: u32 = 36;
pub(super) const SMU_THROTTLER_TEMP_SOC_BIT: u32 = 37;
pub(super) const SMU_THROTTLER_TEMP_VR_GFX_BIT: u32 = 38;
pub(super) const SMU_THROTTLER_TEMP_VR_SOC_BIT: u32 = 39;
pub(super) const SMU_THROTTLER_TEMP_VR_MEM0_BIT: u32 = 40;
pub(super) const SMU_THROTTLER_TEMP_VR_MEM1_BIT: u32 = 41;
pub(super) const SMU_THROTTLER_TEMP_LIQUID0_BIT: u32 = 42;
pub(super) const SMU_THROTTLER_TEMP_LIQUID1_BIT: u32 = 43;
pub(super) const SMU_THROTTLER_VRHOT0_BIT: u32 = 44;
pub(super) const SMU_THROTTLER_VRHOT1_BIT: u32 = 45;
// PROCHOT (external "processor hot" assertion → hardware-forced slowdown):
pub(super) const SMU_THROTTLER_PROCHOT_CPU_BIT: u32 = 46;
pub(super) const SMU_THROTTLER_PROCHOT_GFX_BIT: u32 = 47;
// Other:
pub(super) const SMU_THROTTLER_PPM_BIT: u32 = 56;
pub(super) const SMU_THROTTLER_FIT_BIT: u32 = 57;

/// Thermal-group `indep_throttle_status` bits: any of these is a temperature limit. VRHOT
/// (voltage-regulator over-temp) and the liquid-cooling sensors belong here too.
pub(super) const INDEP_THERMAL_MASK: u64 = (1 << SMU_THROTTLER_TEMP_GPU_BIT)
    | (1 << SMU_THROTTLER_TEMP_CORE_BIT)
    | (1 << SMU_THROTTLER_TEMP_MEM_BIT)
    | (1 << SMU_THROTTLER_TEMP_EDGE_BIT)
    | (1 << SMU_THROTTLER_TEMP_HOTSPOT_BIT)
    | (1 << SMU_THROTTLER_TEMP_SOC_BIT)
    | (1 << SMU_THROTTLER_TEMP_VR_GFX_BIT)
    | (1 << SMU_THROTTLER_TEMP_VR_SOC_BIT)
    | (1 << SMU_THROTTLER_TEMP_VR_MEM0_BIT)
    | (1 << SMU_THROTTLER_TEMP_VR_MEM1_BIT)
    | (1 << SMU_THROTTLER_TEMP_LIQUID0_BIT)
    | (1 << SMU_THROTTLER_TEMP_LIQUID1_BIT)
    | (1 << SMU_THROTTLER_VRHOT0_BIT)
    | (1 << SMU_THROTTLER_VRHOT1_BIT);

/// Power/current-group bits: PPT* (power-cap) and the TDC/EDC current limits all mean "you
/// are being pulled back to stay inside an electrical/power envelope".
pub(super) const INDEP_POWER_MASK: u64 = (1 << SMU_THROTTLER_PPT0_BIT)
    | (1 << SMU_THROTTLER_PPT1_BIT)
    | (1 << SMU_THROTTLER_PPT2_BIT)
    | (1 << SMU_THROTTLER_PPT3_BIT)
    | (1 << SMU_THROTTLER_SPL_BIT)
    | (1 << SMU_THROTTLER_FPPT_BIT)
    | (1 << SMU_THROTTLER_SPPT_BIT)
    | (1 << SMU_THROTTLER_SPPT_APU_BIT)
    | (1 << SMU_THROTTLER_TDC_GFX_BIT)
    | (1 << SMU_THROTTLER_TDC_SOC_BIT)
    | (1 << SMU_THROTTLER_TDC_MEM_BIT)
    | (1 << SMU_THROTTLER_TDC_VDD_BIT)
    | (1 << SMU_THROTTLER_TDC_CVIP_BIT)
    | (1 << SMU_THROTTLER_EDC_CPU_BIT)
    | (1 << SMU_THROTTLER_EDC_GFX_BIT);

/// PROCHOT is an external slowdown forced on the GPU by the platform — the AMD analogue of
/// NVML's HW_SLOWDOWN.
pub(super) const INDEP_HW_SLOWDOWN_MASK: u64 =
    (1 << SMU_THROTTLER_PROCHOT_CPU_BIT) | (1 << SMU_THROTTLER_PROCHOT_GFX_BIT);

/// Recognised-but-uncategorised bits (APCC interconnect throttle, PPM, FIT failure-in-time).
/// Kept explicit so the "unknown future bit" branch in [`map_indep_throttle`] only fires for
/// genuinely new bits, not for ones we know about but do not split into a column.
pub(super) const INDEP_OTHER_MASK: u64 =
    (1 << SMU_THROTTLER_APCC_BIT) | (1 << SMU_THROTTLER_PPM_BIT) | (1 << SMU_THROTTLER_FIT_BIT);

/// Map an `indep_throttle_status` word to [`ThrottleReasons`]. Tolerant like the NVIDIA
/// decoder: any bit outside the masks we recognise lands in `other` rather than being
/// dropped, so a firmware/header that adds a throttler still surfaces "something is
/// throttling" honestly.
pub(super) fn map_indep_throttle(bits: u64) -> ThrottleReasons {
    let known = INDEP_THERMAL_MASK | INDEP_POWER_MASK | INDEP_HW_SLOWDOWN_MASK | INDEP_OTHER_MASK;
    ThrottleReasons {
        thermal: bits & INDEP_THERMAL_MASK != 0,
        power_cap: bits & INDEP_POWER_MASK != 0,
        hw_slowdown: bits & INDEP_HW_SLOWDOWN_MASK != 0,
        // AMD has no cross-GPU sync-boost concept in this status word.
        sync_boost: false,
        other: (bits & INDEP_OTHER_MASK != 0) || (bits & !known != 0),
    }
}

/// Where the throttle words live in each supported `(format_revision, content_revision)`,
/// plus the struct's own byte length (for the `structure_size` sanity gate).
pub(super) struct ThrottleLayout {
    /// Offset of `indep_throttle_status` (ASIC-independent u64), when the version carries it.
    pub(super) indep: Option<usize>,
    /// Offset of the legacy ASIC-specific `throttle_status` (u32). Decoded only as a coarse
    /// "something is throttling" when no `indep` word exists — or when the `indep` word
    /// reads as the firmware's 0xFF "never written" sentinel.
    pub(super) legacy: Option<usize>,
    /// `sizeof` the struct (natural-aligned). The blob must be at least this big and its
    /// self-declared `structure_size` must match, or it is treated as absence.
    pub(super) size: usize,
}

/// Resolve the throttle layout for a `(format, content)` revision, or `None` for revisions
/// that carry no throttle data we trust. Offsets are walked from the kernel structs in
/// kgd_pp_interface.h under natural C alignment (see the module note above).
pub(super) fn throttle_layout(format: u8, content: u8) -> Option<ThrottleLayout> {
    match (format, content) {
        // gpu_metrics_v1_0 (Vega12, Vega20 = Radeon VII / MI50 / MI60) has its OWN prefix
        // (system_clock_counter first, u32 energy):
        //   header(4) → 4 pad bytes (the next member is a u64) → system_clock_counter u64
        //   @8 → @16, 6×u16 temps (edge/hotspot/mem/vrgfx/vrsoc/vrmem) @16 → @28,
        //   3×u16 activity (gfx/umc/mm) @28 → @34, average_socket_power u16 @34 → @36,
        //   energy_accumulator u32 @36 → @40, 7×u16 average clocks @40 → @54,
        //   7×u16 current clocks @54 → @68 → throttle_status u32 @68.
        // The walk lands on exactly the audit's compiled offsetof (07 §2.2: legacy@68).
        (1, 0) => Some(ThrottleLayout {
            indep: None,
            legacy: Some(68),
            // … current_fan_speed u16 @72, pcie_link_width u8 @74, pcie_link_speed u8 @75
            // → 76 data bytes; the u64 member aligns the struct to 8 → sizeof 80 (the
            // audit's compiled sizeof).
            size: 80,
        }),
        // gpu_metrics_v1_1..v1_3 (dGPU). Shared prefix, naturally aligned with no padding:
        //   header(4) + 10×u16 temps/activity/power(20)=24 → energy_accumulator u64 @24,
        //   system_clock_counter u64 @32, then 14×u16 avg+current clocks(28) @40 →
        //   throttle_status u32 @68.
        (1, 1) => Some(ThrottleLayout {
            indep: None,
            legacy: Some(68),
            // … fan_speed/pcie(3×u16)+padding(u16)@72, gfx/mem_activity_acc(2×u32)@80,
            // temperature_hbm[4] u16 @88 → 96.
            size: 96,
        }),
        (1, 2) => Some(ThrottleLayout {
            indep: None,
            legacy: Some(68),
            // … as v1.1 up to @96, then firmware_timestamp u64 @96 → 104.
            size: 104,
        }),
        (1, 3) => Some(ThrottleLayout {
            // … v1.2 up to firmware_timestamp@96(→104), voltage_soc/gfx/mem+padding1
            // (4×u16)@104 → indep_throttle_status u64 @112 → 120.
            indep: Some(112),
            legacy: Some(68),
            size: 120,
        }),
        // gpu_metrics_v1_4 and v1_6 are header-defined but no tagged kernel has been
        // observed emitting them (07 §2.2) — deliberately NOT mapped: an unexercised table
        // is an unverified table. They fall through to `None` (unobservable).
        //
        // gpu_metrics_v1_5 (MI300 series, kernels 6.7–6.12). A different prefix again —
        // no clocks before the throttle word, but the VCN/JPEG activity arrays are:
        //   header(4), 6×u16 (temperature_hotspot/mem/vrsoc, curr_socket_power,
        //   average_gfx/umc_activity) @4 → @16, vcn_activity[NUM_VCN=4] u16 @16 → @24,
        //   jpeg_activity[NUM_JPEG_ENG=32] u16 @24 → @88, energy_accumulator u64 @88 → @96,
        //   system_clock_counter u64 @96 → @104 → throttle_status u32 @104.
        // No indep word in this revision. MI300's throttle_status bits are ASIC-specific
        // (smu_v13_0_6), so like every legacy word it decodes only as a coarse `other`.
        (1, 5) => Some(ThrottleLayout {
            indep: None,
            legacy: Some(104),
            // … gfxclk_lock_status u32 @108, pcie_link_width/speed u16 @112,
            // xgmi_link_width/speed u16 @116, gfx/mem_activity_acc u32 @120 → @128,
            // 5×u64 pcie_bandwidth_acc/inst + l0_to_recov/replay/replay_rover counts
            // @128 → @168, pcie_nak_sent/rcvd u32 @168 → @176,
            // xgmi_read/write_data_acc[NUM_XGMI_LINKS=8] u64 @176 → @304,
            // firmware_timestamp u64 @304 → @312, current_gfxclk[MAX_GFX_CLKS=8] +
            // current_socclk/vclk0/dclk0[MAX_CLKS=4] + current_uclk + padding (22×u16)
            // @312 → @356; u64 alignment → sizeof 360. Both of the audit's compiled
            // numbers (07 §2.2: legacy@104, size 360) fall out of this walk independently
            // — the size check exercises every tail member, not just the prefix.
            size: 360,
        }),
        // gpu_metrics_v1_7 / v1_8 (MI300/MI325/MI350, 6.13+) carry no status word, only
        // residency ACCUMULATORS — recognised outside this table, see
        // `residency_snapshot`. gpu_metrics_v1_9 (attribute-vector format, 6.17-dev) is a
        // WATCH ITEM: its sysfs serialization is unknown (07 §2.2 [HW-VERIFY]), so it is
        // deliberately unmapped and decodes to `None`.
        //
        // gpu_metrics_v2_x (APU). v2.0's prefix differs (system_clock_counter first), so it
        // needs its own offsets; v2.1+ share a prefix where throttle_status lands at @108.
        (2, 0) => Some(ThrottleLayout {
            indep: None,
            // header(4) → pad(4) → system_clock_counter u64 @8; then temps/core/l3
            // (1+1+8+2 u16)@16=24 → @40, activity/power(6 u16)@40 → @52,
            // average_core_power[8](16)@52 → @68, 6 avg + 6 current clocks(12 u16)@68 → @92,
            // current_coreclk[8](16)@92 → @108, current_l3clk[2](4)@108 → @112 →
            // throttle_status u32 @112.
            legacy: Some(112),
            // fan_pwm u16 @116, padding u16 @118 → 120.
            size: 120,
        }),
        (2, 1) => Some(ThrottleLayout {
            indep: None,
            // header(4) → temps/core/l3(1+1+8+2 u16)@4=24 → @28, gfx/mm activity(2 u16) →
            // @32, system_clock_counter u64 @32 → @40, 4 power u16 @40 → @48,
            // average_core_power[8](16)@48 → @64, 6 avg+6 current clocks(12 u16)@64 → @88,
            // current_coreclk[8](16)@88 → @104, current_l3clk[2](4)@104 → @108 →
            // throttle_status u32 @108.
            legacy: Some(108),
            // fan_pwm u16 @112, padding[3] u16 @114 → 120.
            size: 120,
        }),
        (2, 2) => Some(ThrottleLayout {
            // v2.1 prefix → throttle_status@108, fan_pwm@112, padding[3]@114 → @120 →
            // indep_throttle_status u64 @120 → 128. (The kernel struct carries indep from
            // v2.2 onward, one content-rev earlier than some docs claim — header wins.)
            indep: Some(120),
            legacy: Some(108),
            size: 128,
        }),
        (2, 3) => Some(ThrottleLayout {
            // v2.2 up to indep@120(→128), then average_temperature_gfx/soc/core[8]/l3[2]
            // (12 u16)@128 → 152.
            indep: Some(120),
            legacy: Some(108),
            size: 152,
        }),
        (2, 4) => Some(ThrottleLayout {
            // v2.3 up to @152, then average cpu/soc/gfx voltage+current (6 u16)@152 → 164
            // DATA bytes — but `sizeof` is 168, not 164: the struct's u64 members align the
            // whole struct to 8, adding 4 tail-pad bytes, and the kernel sets
            // structure_size = sizeof (smu_cmn.h). Real Van Gogh blobs (Steam Deck,
            // kernel 6.6+ program-6 firmware) declare 168; gating on 164 rejected them all.
            indep: Some(120),
            legacy: Some(108),
            size: 168,
        }),
        // gpu_metrics_v3_0 (newer APU) carries no instantaneous throttle word at all —
        // see the explicit (3, 0) branch in `decode_gpu_metrics_throttle` for why its
        // residency ACCUMULATORS cannot honestly decode from a single sample.
        _ => None,
    }
}

/// Decode AMD throttle status from a raw `gpu_metrics` sysfs blob.
///
/// Offsets are derived from the in-tree kernel headers
/// (`drivers/gpu/drm/amd/include/kgd_pp_interface.h` for the struct layouts and
/// `drivers/gpu/drm/amd/pm/swsmu/inc/amdgpu_smu.h` for the `SMU_THROTTLER_*_BIT` values).
/// The structs are naturally aligned, little-endian.
///
/// The contract is *honest absence on any doubt*: a buffer too short for the header, a
/// `structure_size` that disagrees with the version's known length (or is shorter than the
/// fields we read), an unknown `(format, content)` revision, or an out-of-bounds field all
/// yield `None`. `Some` is returned only off a successfully decoded struct, because under
/// §5.4 an all-false `ThrottleReasons` is an *observation* of quiet — emitting it from a
/// blob we could not decode would fabricate a fact-grade "not throttling" forever on any
/// kernel shipping a revision newer than this table. Garbage content is a broken interface,
/// which is unobservable too — refusing beats guessing. We never wrap, never panic, and
/// never narrate a byte we are not certain of.
///
/// Mapping precedence: prefer `indep_throttle_status` (ASIC-independent bits) and split it
/// into thermal / power_cap / hw_slowdown / other. For older revisions that expose only the
/// legacy ASIC-specific `throttle_status`, the per-bit meaning varies by ASIC and is not
/// safe to map; a nonzero value reliably means "some throttler is active", so it surfaces
/// as `other` alone rather than as a fabricated specific cause.
///
/// 0xFF sentinel: the SMU memsets the whole metrics table to 0xFF before writing the
/// fields this ASIC's firmware supports (smu_cmn.h), so an all-ones word — `u64::MAX`
/// indep / `u32::MAX` legacy — is the firmware's "never wrote this" marker, NOT 64
/// simultaneous throttlers. A sentinel word is unobservable: decoding falls through
/// indep → legacy → `None` as each word in turn proves unwritten. Cyan Skillfish (BC-250
/// class) is the known shipper: it emits v2_2 without ever writing `indep_throttle_status`,
/// and without this guard every sample would narrate thermal+power+hw_slowdown+other,
/// permanently.
///
/// v3_0 is recognised but its per-sample throttle decode is deliberately `None` — see the
/// `(3, 0)` branch below.
pub fn decode_gpu_metrics_throttle(buf: &[u8]) -> Option<ThrottleReasons> {
    // Common header: structure_size u16 @0, format_revision u8 @2, content_revision u8 @3.
    if buf.len() < HEADER_LEN {
        return None;
    }
    let structure_size = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let format = buf[2];
    let content = buf[3];

    // The blob must hold at least as many bytes as it claims, and the claim must be a real
    // header (a zeroed/garbage node reads structure_size 0). Both guards reject truncation.
    if structure_size < HEADER_LEN || buf.len() < structure_size {
        return None;
    }

    if let Some(layout) = throttle_layout(format, content) {
        // structure_size must match the version's known size exactly — a mismatch means we
        // are not looking at the struct we think we are, so we decode nothing.
        if structure_size != layout.size {
            return None;
        }
        if let Some(off) = layout.indep {
            // An OOB read after the size gate would mean a wrong layout table, not a quiet
            // GPU — propagate the doubt as None rather than asserting all-false.
            let bits = read_u64_le(buf, off)?;
            // All-ones is the SMU's 0xFF-memset "field never written" sentinel (see the
            // doc comment): this word is unobservable — fall through to the legacy word
            // rather than asserting every throttler active.
            if bits != u64::MAX {
                return Some(map_indep_throttle(bits));
            }
        }
        if let Some(off) = layout.legacy {
            // Legacy throttle_status is ASIC-specific: nonzero = throttling, cause
            // unmappable. Honest coarse signal beats both silence and a guessed column;
            // a decoded zero is a genuine observation of quiet.
            let v = read_u32_le(buf, off)?;
            // All-ones is the same memset sentinel: "unsupported", not "throttling hard".
            if v != u32::MAX {
                return Some(ThrottleReasons {
                    other: v != 0,
                    ..Default::default()
                });
            }
        }
        // Every throttle word this version carries was either absent or the 0xFF
        // sentinel: this firmware exposes no throttle observation at all.
        return None;
    }

    // gpu_metrics_v3_0 (Strix Point / Strix Halo / Krackan class APUs, kernel 6.7+) is
    // recognised but deliberately NOT decoded into a per-sample throttle state. It drops
    // the status bitfields entirely; what it carries instead are `throttle_residency_*`
    // u32 fields (compiled offsets 228..252, behind a 2-byte pad after
    // `current_gfx_maxfreq` u16 @224) that are firmware ACCUMULATOR counters —
    // "incremented on every metrics table update while X was engaged"
    // (smu14_driver_if_v14_0_0.h). A nonzero accumulator records that the throttler fired
    // at SOME point in the firmware's window, not that it is active now: decoding
    // raw-nonzero as "throttling" would turn one historic PROCHOT into a permanent
    // hw_slowdown claim on every subsequent sample. Deriving a live state needs a
    // watermark DELTA between two reads (the fdinfo engine-ns pattern), which this
    // single-blob pure decoder cannot hold state for — so per the honesty contract the
    // per-sample decode is None (unobservable), never a stale-nonzero false positive.
    // (Any future stateful delta decoder must also treat u32::MAX counters as the 0xFF
    // memset sentinel — unsupported, not saturated.)
    if (format, content) == (3, 0) {
        return None;
    }

    // gpu_metrics_v1_7 / v1_8 (MI300 class, kernel 6.13+) are in the same position: the
    // status word is gone, replaced by residency accumulators plus an
    // `accumulation_counter`. A single blob cannot say what is happening NOW, so the
    // pure single-sample decode is None. Unlike v3_0 these revisions carry the
    // accumulation counter that makes a two-read delta well-defined — see
    // [`decode_gpu_metrics_throttle_delta`], which the backend applies across ticks.
    if matches!((format, content), (1, 7) | (1, 8)) {
        return None;
    }

    // Unknown future revision (including the v1_9 watch item and the never-emitted
    // v1_4/v1_6): we cannot observe throttling through a struct we cannot decode, so this
    // is absence — not an asserted "no throttle".
    None
}

/// Multimedia (UVD/VCN) busy %, encode and decode COMBINED, from a `gpu_metrics` blob —
/// the `media_pct` reading. VCN has no separate encode/decode activity in this struct, so
/// the number is never split into `encoder_pct`/`decoder_pct`.
///
/// Decoded only where the field's unit is known to be plain percent:
/// - v1_1..v1_3 (dGPU): `average_mm_activity` u16 @20 (header 4 + six u16 temperatures
///   → gfx@16, umc@18, mm@20 — the same walk as the throttle table above);
/// - v1_5 (MI300): `vcn_activity[4]` u16 @16..@24 — the BUSIEST instance, the same
///   headline convention as WDDM/Intel engines.
///
/// Refused (`None`): v1_0 (Vega20's firmware does not reliably fill the field), every
/// APU revision v2_x/v3_0 (their SMU activity words are centi-percent on some ASICs and
/// percent on others — a wrong guess is a 100× lie), the 0xFFFF "never written"
/// sentinel, and any value over 100. Same size gate as the throttle decoder.
pub fn decode_gpu_metrics_media(buf: &[u8]) -> Option<f32> {
    if buf.len() < HEADER_LEN {
        return None;
    }
    let structure_size = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let (format, content) = (buf[2], buf[3]);
    if buf.len() < structure_size {
        return None;
    }
    if throttle_layout(format, content)?.size != structure_size {
        return None;
    }
    let u16_at = |off: usize| -> Option<u16> {
        let b = buf.get(off..off + 2)?;
        Some(u16::from_le_bytes([b[0], b[1]]))
    };
    let pct = |v: u16| (v != u16::MAX && v <= 100).then_some(f32::from(v));
    match (format, content) {
        (1, 1..=3) => pct(u16_at(20)?),
        (1, 5) => {
            // 0xFFFF marks an instance the part does not have (never written) and is
            // skipped; an out-of-range value on a real instance poisons the whole
            // reading — a max over the rest could understate a busy, garbled instance.
            let mut best: Option<u16> = None;
            for i in 0..4 {
                let v = u16_at(16 + 2 * i)?;
                if v == u16::MAX {
                    continue;
                }
                pct(v)?;
                best = Some(best.map_or(v, |b| b.max(v)));
            }
            best.map(f32::from)
        }
        _ => None,
    }
}

/// What a `gpu_metrics` blob says about its cumulative `energy_accumulator`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnergyAccumulator {
    /// The revision carries the field and the firmware wrote it. It is NOT converted to
    /// millijoules: its unit is not documented in the kernel header and differs by ASIC
    /// (a raw SMU counter on some, Q10-rounded on others), so any conversion would be a
    /// guess — `energy_mj` stays `None` with this as the observed cause.
    Unconverted,
    /// The revision carries the field but the firmware left it unset (the 0xFF memset
    /// sentinel, or 0 — a real counter is never 0 on a running GPU).
    Unset,
    /// The revision has no such field (every APU v2_x struct).
    NoField,
}

/// Classify the energy accumulator of a `gpu_metrics` blob, per revision (offsets from
/// the same natural-alignment walk as [`throttle_layout`], same size gate):
/// - v1_0 (Vega20): `energy_accumulator` u32 @36;
/// - v1_1..v1_3 (dGPU): u64 @24;
/// - v1_5 (MI300): u64 @88;
/// - v2_0..v2_4 (APU): no field.
///
/// `None` for a blob that fails the gate or a revision this table does not describe
/// (v3_0, v1_7+, future ones) — unknown, never claimed either way.
pub fn decode_gpu_metrics_energy(buf: &[u8]) -> Option<EnergyAccumulator> {
    if buf.len() < HEADER_LEN {
        return None;
    }
    let structure_size = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let (format, content) = (buf[2], buf[3]);
    if buf.len() < structure_size || throttle_layout(format, content)?.size != structure_size {
        return None;
    }
    let value = match (format, content) {
        (1, 0) => read_u32_le(buf, 36).map(|v| (u64::from(v), v == u32::MAX))?,
        (1, 1..=3) => read_u64_le(buf, 24).map(|v| (v, v == u64::MAX))?,
        (1, 5) => read_u64_le(buf, 88).map(|v| (v, v == u64::MAX))?,
        (2, _) => return Some(EnergyAccumulator::NoField),
        _ => return None,
    };
    Some(match value {
        (0, _) | (_, true) => EnergyAccumulator::Unset,
        _ => EnergyAccumulator::Unconverted,
    })
}

/// End of the v1_7/v1_8 residency block: `hbm_thm_residency_acc` u32 @60 → 64.
pub(super) const RESIDENCY_PREFIX_LEN: usize = 64;

/// The throttle-residency block of `gpu_metrics_v1_7` / `v1_8`, at offsets walked from
/// kgd_pp_interface.h under natural alignment:
///   header(4), 6×u16 (temperature_hotspot/mem/vrsoc, curr_socket_power,
///   average_gfx/umc_activity) @4 → @16, mem_max_bandwidth u64 @16, energy_accumulator
///   u64 @24, system_clock_counter u64 @32 → accumulation_counter u32 @40, then the
///   accumulated residencies prochot @44, ppt @48, socket_thm @52, vr_thm @56,
///   hbm_thm @60 (u32 each) → 64.
/// This matches the audit's compiled offsets (07 §2.2: accumulation_counter@40,
/// residency-acc @44–60). The two revisions share this prefix and differ only in their
/// version-elastic tail (per-XCP stats arrays), whose `sizeof` the in-repo docs do NOT
/// pin — so these revisions are PREFIX-gated (structure_size must cover the block),
/// never size-matched against a number we cannot verify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResidencyAcc {
    /// Incremented by firmware on every metrics-table update — the window denominator.
    pub(super) accumulation_counter: u32,
    pub(super) prochot: u32,
    pub(super) ppt: u32,
    pub(super) socket_thm: u32,
    pub(super) vr_thm: u32,
    pub(super) hbm_thm: u32,
}

/// Parse the residency block of a v1_7/v1_8 blob, or `None` for any other revision, a
/// short/lying blob, or a block holding the 0xFF memset sentinel in ANY word. All five
/// counters must be observable: a missing one would turn its category's `false` into a
/// fabricated "not throttling for this reason".
pub(super) fn residency_snapshot(buf: &[u8]) -> Option<ResidencyAcc> {
    if buf.len() < HEADER_LEN || !matches!((buf[2], buf[3]), (1, 7) | (1, 8)) {
        return None;
    }
    let structure_size = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    if structure_size < RESIDENCY_PREFIX_LEN || buf.len() < structure_size {
        return None;
    }
    let snap = ResidencyAcc {
        accumulation_counter: read_u32_le(buf, 40)?,
        prochot: read_u32_le(buf, 44)?,
        ppt: read_u32_le(buf, 48)?,
        socket_thm: read_u32_le(buf, 52)?,
        vr_thm: read_u32_le(buf, 56)?,
        hbm_thm: read_u32_le(buf, 60)?,
    };
    let words = [
        snap.accumulation_counter,
        snap.prochot,
        snap.ppt,
        snap.socket_thm,
        snap.vr_thm,
        snap.hbm_thm,
    ];
    (!words.contains(&u32::MAX)).then_some(snap)
}

/// Throttle state over the window between two residency snapshots: a throttler whose
/// residency counter advanced was engaged during the window (the watermark-delta pattern
/// of the fdinfo engine-ns logic; amd-smi derives its violation status the same way).
/// Mapping: prochot → hw_slowdown, ppt → power_cap, socket/VR/HBM thermal → thermal.
///
/// `None` (no claim) when the firmware did not advance `accumulation_counter` (no new
/// window), when any counter went backwards (driver reload / reset / wrap — re-baseline
/// rather than guess), or when a residency advanced by MORE than the accumulation counter
/// (impossible for an honest counter pair: garbage, not an observation).
pub(super) fn residency_delta(prev: &ResidencyAcc, cur: &ResidencyAcc) -> Option<ThrottleReasons> {
    let window = cur
        .accumulation_counter
        .checked_sub(prev.accumulation_counter)?;
    if window == 0 {
        return None;
    }
    let d = |p: u32, c: u32| c.checked_sub(p).filter(|&x| x <= window);
    let prochot = d(prev.prochot, cur.prochot)?;
    let ppt = d(prev.ppt, cur.ppt)?;
    let socket_thm = d(prev.socket_thm, cur.socket_thm)?;
    let vr_thm = d(prev.vr_thm, cur.vr_thm)?;
    let hbm_thm = d(prev.hbm_thm, cur.hbm_thm)?;
    Some(ThrottleReasons {
        thermal: socket_thm > 0 || vr_thm > 0 || hbm_thm > 0,
        power_cap: ppt > 0,
        hw_slowdown: prochot > 0,
        sync_boost: false,
        // Every residency counter maps to a named column; none is uncategorised.
        other: false,
    })
}

/// Decode AMD throttle state from TWO successive `gpu_metrics` v1_7/v1_8 blobs (MI300
/// class, kernel 6.13+), whose throttle data is residency accumulators rather than a
/// status word. `Some` reports which throttlers were engaged between the two reads (an
/// all-false `Some` is an observed quiet window); `None` whenever either blob is not a
/// decodable v1_7/v1_8 residency block or the pair does not form an honest window — see
/// `residency_delta`. Every other revision returns `None` here: use
/// [`decode_gpu_metrics_throttle`] for those.
pub fn decode_gpu_metrics_throttle_delta(prev: &[u8], cur: &[u8]) -> Option<ThrottleReasons> {
    residency_delta(&residency_snapshot(prev)?, &residency_snapshot(cur)?)
}

/// What a device's `gpu_metrics` node is, in one line for `gpuviewer doctor`: the
/// `(format, content)` revision its header declares and what this build does with it —
/// the first thing an AMD hardware report has to establish, because every decoder above
/// is per revision. `None` = the node is absent or unreadable.
///
/// Never guesses: a header too short to read says so; a known revision whose declared
/// size differs from the struct this build knows is reported as such (and decodes
/// nothing — the size gate above); an unknown revision is "unsupported vX.Y".
pub fn gpu_metrics_revision(blob: Option<&[u8]>) -> String {
    let Some(buf) = blob else {
        return "absent — this kernel/ASIC exposes no gpu_metrics node (throttle \
                unobservable)"
            .into();
    };
    if buf.len() < HEADER_LEN {
        return format!(
            "unreadable — {} byte(s), shorter than the 4-byte header",
            buf.len()
        );
    }
    let size = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let (format, content) = (buf[2], buf[3]);
    let rev = format!("v{format}.{content}");
    if size < HEADER_LEN || buf.len() < size {
        return format!(
            "{rev} with an implausible header (declares {size} bytes, node holds {}) — \
             not decoded",
            buf.len()
        );
    }
    if matches!((format, content), (1, 7) | (1, 8)) {
        return if residency_snapshot(buf).is_some() {
            format!("{rev}, {size} bytes — throttle from residency deltas between reads")
        } else {
            format!("{rev}, {size} bytes — residency block unreadable, throttle not decoded")
        };
    }
    if (format, content) == (3, 0) {
        return format!(
            "{rev}, {size} bytes — recognised; accumulator-only revision, throttle not \
             decoded per sample"
        );
    }
    match throttle_layout(format, content) {
        Some(l) if l.size == size => {
            let media = if decode_gpu_metrics_media(buf).is_some() {
                ", media busy"
            } else {
                ""
            };
            format!("{rev}, {size} bytes — decoded (throttle{media})")
        }
        Some(l) => format!(
            "{rev} declares {size} bytes, this build knows {} — not decoded (please attach \
             `gpuviewer doctor --capture`)",
            l.size
        ),
        None => format!(
            "unsupported {rev} ({size} bytes) — throttle unobservable here (please attach \
             `gpuviewer doctor --capture`)"
        ),
    }
}
