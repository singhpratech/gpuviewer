//! Row decoding (through `decode.rs`'s checked reads — a `.gpvr` is untrusted input) and
//! the enum ⇄ text mappings stored in the db.

use super::*;

/// Decode one `samples_*` row through the checked decoders (`decode.rs`). `Ok(None)` skips
/// a row whose key (device id, bucket, frame count) is unusable; an implausible metric reads
/// as `None`. Never an `Err` for a bad VALUE — one hostile row must not blank the window.
pub(super) fn sample_rollup_from_row(
    row: &rusqlite::Row,
) -> rusqlite::Result<Option<SampleRollup>> {
    use crate::decode::*;
    let (Some(device), Some(bucket_ms), Some(n)) = (text(row, 0), ts_ms(row, 1), count(row, 2))
    else {
        return Ok(None);
    };
    let util = |i| bounded_f32(row, i, 0.0, MAX_UTIL_PCT);
    let mem = |i| bounded_u64(row, i, MAX_MEM_BYTES);
    let power = |i| bounded_u32(row, i, MAX_POWER_MW);
    let temp = |i| bounded_f32(row, i, MIN_TEMP_C, MAX_TEMP_C);
    let clock = |i| bounded_u32(row, i, MAX_CLOCK_MHZ);
    // The throttle tallies are one unit: if ANY is unreadable none can be trusted, and
    // all-zero with `throttle_observed_n == 0` is exactly how the schema spells "unknown".
    let throttle = match (
        count(row, 16),
        count(row, 17),
        count(row, 18),
        count(row, 19),
        count(row, 20),
    ) {
        (Some(a), Some(b), Some(c), Some(d), Some(e)) => (a, b, c, d, e),
        _ => (0, 0, 0, 0, 0),
    };
    Ok(Some(SampleRollup {
        device_id: DeviceId(device),
        bucket_ms,
        n,
        util_min: util(3),
        util_avg: util(4),
        util_max: util(5),
        mem_avg: mem(6),
        mem_max: mem(7),
        power_avg_mw: power(8),
        power_max_mw: power(9),
        temp_avg_c: temp(10),
        temp_max_c: temp(11),
        fan_max_pct: bounded_f32(row, 12, 0.0, MAX_FAN_PCT),
        sm_clock_min: clock(13),
        sm_clock_avg: clock(14),
        sm_clock_max: clock(15),
        throttle_n: throttle.0,
        throttle_thermal_n: throttle.1,
        throttle_power_n: throttle.2,
        throttle_hw_n: throttle.3,
        throttle_observed_n: throttle.4,
        extra: SampleExtras {
            ecc_uncorr_max: bounded_u64(row, 21, MAX_COUNTER),
            ecc_corr_max: bounded_u64(row, 22, MAX_COUNTER),
            retired_pages_max: bounded_u64(row, 23, MAX_COUNTER),
            remapped_rows_max: bounded_u64(row, 24, MAX_COUNTER),
            bar1_used_max: bounded_u64(row, 25, MAX_MEM_BYTES),
            gtt_used_max: bounded_u64(row, 26, MAX_MEM_BYTES),
        },
    }))
}

/// A u64 reading as SQLite's i64, clamped rather than wrapped (`as` turned `u64::MAX`
/// negative — see [`sql_ms`]).
pub(super) fn sql_u64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Decode one `processes_10s` row; same contract as [`sample_rollup_from_row`].
pub(super) fn process_rollup_from_row(
    row: &rusqlite::Row,
) -> rusqlite::Result<Option<ProcessRollup>> {
    use crate::decode::*;
    let (Some(device), Some(bucket_ms), Some(pid)) = (
        text(row, 0),
        ts_ms(row, 1),
        bounded_u32(row, 2, u64::from(u32::MAX)),
    ) else {
        return Ok(None);
    };
    Ok(Some(ProcessRollup {
        device_id: DeviceId(device),
        bucket_ms,
        pid,
        name: text(row, 3).unwrap_or_default(),
        kind: kind_from_proc_str(&text(row, 4).unwrap_or_default()),
        mem_max: bounded_u64(row, 5, MAX_MEM_BYTES),
        util_avg: bounded_f32(row, 6, 0.0, MAX_UTIL_PCT),
        cpu_avg: bounded_f32(row, 7, 0.0, MAX_CPU_PCT),
        container: text(row, 8),
        cmdline: text(row, 9),
    }))
}

/// Run a row-decoding query, dropping the rows the decoder refused.
pub(super) fn collect_valid<T>(
    rows: impl Iterator<Item = rusqlite::Result<Option<T>>>,
) -> Result<Vec<T>, StoreError> {
    let mut out = Vec::new();
    for r in rows {
        if let Some(v) = r? {
            out.push(v);
        }
    }
    Ok(out)
}

// ---- enum <-> string helpers ----
//
// Events round-trip through serde (the NDJSON contract is the source of truth for those
// spellings, so the stored strings match the wire format). Vendor/ProcessKind use the same
// serde spellings for consistency.

pub(super) fn serde_str<T: serde::Serialize>(v: &T) -> String {
    // These enums serialize to a bare JSON string (`"lowercase"`); strip the quotes so the
    // column holds the plain token. Infallible for these `#[serde(rename_all)]` C-like enums.
    serde_json::to_string(v)
        .ok()
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_default()
}

pub(super) fn serde_parse<T: for<'de> serde::Deserialize<'de>>(s: &str) -> Option<T> {
    serde_json::from_str(&format!("\"{s}\"")).ok()
}

pub(super) fn kind_to_str(k: EventKind) -> String {
    serde_str(&k)
}
pub(super) fn kind_from_str(s: &str) -> Option<EventKind> {
    serde_parse(s)
}
pub(super) fn severity_to_str(s: Severity) -> String {
    serde_str(&s)
}
pub(super) fn severity_from_str(s: &str) -> Option<Severity> {
    serde_parse(s)
}
pub(super) fn confidence_to_str(c: Confidence) -> String {
    serde_str(&c)
}
pub(super) fn confidence_from_str(s: &str) -> Option<Confidence> {
    serde_parse(s)
}
pub(super) fn vendor_str(v: Vendor) -> String {
    serde_str(&v)
}
pub(super) fn vendor_from_str(s: &str) -> Vendor {
    serde_parse(s).unwrap_or(Vendor::Unknown)
}
pub(super) fn kind_str(k: ProcessKind) -> String {
    serde_str(&k)
}
pub(super) fn kind_from_proc_str(s: &str) -> ProcessKind {
    serde_parse(s).unwrap_or(ProcessKind::Unknown)
}

/// Count active throttle reasons across an aggregate — exposed for the `Recorder` so the
/// per-reason bucket counters live in one place.
pub fn throttle_flags(t: &ThrottleReasons) -> (bool, bool, bool, bool) {
    (t.any(), t.thermal, t.power_cap, t.hw_slowdown)
}
