//! The soak-only retention knob: every window divided by `GPV_TEST_RETENTION_DIVISOR`.

/// TEST KNOB for soak measurements, never for real use: `GPV_TEST_RETENTION_DIVISOR=N`
/// divides every retention window (and the ~hourly prune cadence) by `N`, so a soak of an
/// hour or two crosses a retention boundary that really DELETES rows (`tools/soak.sh
/// --retention-divisor`, `docs/performance.md`). Unset, empty, unparseable or `0` = 1
/// (the shipped windows). It only ever SHORTENS retention, which deletes history, so the
/// recorder announces it on stderr whenever it is active.
pub const RETENTION_DIVISOR_ENV: &str = "GPV_TEST_RETENTION_DIVISOR";

/// The largest divisor the knob accepts: 48 h / 10,000 ≈ 17 s of 10s detail — shorter
/// than that and a prune would race the bucket being written.
pub const MAX_RETENTION_DIVISOR: u64 = 10_000;

/// Parse the [`RETENTION_DIVISOR_ENV`] value: `None`, junk and `0` are 1; larger values
/// clamp to [`MAX_RETENTION_DIVISOR`].
pub fn retention_divisor_from(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&d| d > 0)
        .map_or(1, |d| d.min(MAX_RETENTION_DIVISOR))
}
