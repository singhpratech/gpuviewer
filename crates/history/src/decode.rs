//! Checked decoding of rows read back from a history db or a `.gpvr`.
//!
//! WHY this exists: a `.gpvr` is made to be shared, so the read path must treat every
//! file as hostile. SQLite is dynamically typed — a column declared INTEGER can hold a
//! negative number, a 9.2e18 value, a REAL `inf`, or TEXT — and the old decoders cast with
//! `as`, which turned a negative `bucket_ms` into a timestamp near `u64::MAX` (a panic in
//! the replay clamp) and a negative `mem_max` into "17179869184.0 GiB". Both are
//! fabricated numbers, which the honesty contract forbids.
//!
//! The rule here is the same as for live data: a value we cannot vouch for is UNKNOWN.
//! - An optional metric that is the wrong type, non-finite, negative where that is
//!   impossible, or beyond a physical bound reads as `None` (renders as "—"/"n/a").
//! - A row whose KEY (timestamp, device id, pid) is unusable is skipped whole: there is no
//!   honest place to draw it.
//!
//! The bounds are deliberately generous — they reject only what no real GPU can report,
//! never an unusual but genuine reading.

use rusqlite::types::ValueRef;
use rusqlite::Row;

/// Newest timestamp accepted: 9999-12-31T23:59:59.999Z. Anything later is not a clock
/// reading, it is a corrupt or hostile value.
pub(crate) const MAX_TS_MS: u64 = 253_402_300_799_999;
/// Largest memory figure accepted: 1 PiB. No single GPU or host comes within orders of
/// magnitude; a wrapped or hostile value does.
pub(crate) const MAX_MEM_BYTES: u64 = 1 << 50;
/// Largest error/page/row counter accepted: the counters are u32/u64 in the drivers, but
/// no real board reports anywhere near 2^40 events; a wrapped or hostile value does.
pub(crate) const MAX_COUNTER: u64 = 1 << 40;
/// Largest power figure accepted, milliwatts: 100 kW.
pub(crate) const MAX_POWER_MW: u64 = 100_000_000;
/// Largest clock accepted, MHz.
pub(crate) const MAX_CLOCK_MHZ: u64 = 100_000;
/// Utilization percentages: a duty cycle is 0..=100. A rollup average can land a hair
/// over 100 through float rounding, so a 1-point tolerance; beyond it is not a reading.
pub(crate) const MAX_UTIL_PCT: f64 = 101.0;
/// Fan percent: NVML legitimately reports above 100 on some boards; 255 is the
/// one-byte ceiling of every fan interface we read.
pub(crate) const MAX_FAN_PCT: f64 = 255.0;
/// Temperature bounds, °C.
pub(crate) const MIN_TEMP_C: f64 = -100.0;
pub(crate) const MAX_TEMP_C: f64 = 250.0;
/// Process CPU %, where 100 = one core: 4096 cores' worth.
pub(crate) const MAX_CPU_PCT: f64 = 409_600.0;

/// The column as an integer, `None` for NULL, the wrong storage class, or a REAL that is
/// not an exact integer. A missing column index (a hostile file with a reshaped table) is
/// also `None` rather than an error.
pub(crate) fn int(row: &Row, i: usize) -> Option<i64> {
    match row.get_ref(i).ok()? {
        ValueRef::Integer(v) => Some(v),
        ValueRef::Real(f) if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 => {
            Some(f as i64)
        }
        _ => None,
    }
}

/// The column as a finite float, `None` otherwise (NULL, TEXT, BLOB, NaN, ±inf).
pub(crate) fn real(row: &Row, i: usize) -> Option<f64> {
    let v = match row.get_ref(i).ok()? {
        ValueRef::Real(f) => f,
        ValueRef::Integer(v) => v as f64,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

/// The column as UTF-8 text (lossy), `None` for NULL or a non-text storage class.
pub(crate) fn text(row: &Row, i: usize) -> Option<String> {
    match row.get_ref(i).ok()? {
        ValueRef::Text(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

/// A non-negative integer no larger than `max`.
pub(crate) fn bounded_u64(row: &Row, i: usize, max: u64) -> Option<u64> {
    u64::try_from(int(row, i)?).ok().filter(|v| *v <= max)
}

/// A non-negative integer that fits `u32` and is no larger than `max`.
pub(crate) fn bounded_u32(row: &Row, i: usize, max: u64) -> Option<u32> {
    bounded_u64(row, i, max).and_then(|v| u32::try_from(v).ok())
}

/// A finite float inside `[lo, hi]`, narrowed to `f32`.
pub(crate) fn bounded_f32(row: &Row, i: usize, lo: f64, hi: f64) -> Option<f32> {
    real(row, i)
        .filter(|v| (lo..=hi).contains(v))
        .map(|v| v as f32)
}

/// A timestamp (unix ms) in `[0, MAX_TS_MS]`.
pub(crate) fn ts_ms(row: &Row, i: usize) -> Option<u64> {
    bounded_u64(row, i, MAX_TS_MS)
}

/// A frame tally (`n`, throttle counts) — any `u32`.
pub(crate) fn count(row: &Row, i: usize) -> Option<u32> {
    bounded_u32(row, i, u64::from(u32::MAX))
}

/// A `MIN`/`MAX` aggregate read back as a timestamp, with the same bounds as a row's.
pub(crate) fn ts_from_i64(v: Option<i64>) -> Option<u64> {
    v.and_then(|v| u64::try_from(v).ok())
        .filter(|v| *v <= MAX_TS_MS)
}
