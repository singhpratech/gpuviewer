//! `--since`/`--until` time specs (`crates/tui/src/timespec.rs`, compiled in by path —
//! chrono is its only dependency): `30s`/`45m`/`12h`/`7d` or `HH:MM`. Never a panic, and a
//! resolved spec is never later than `now`, in any zone offset (the in-tree twin with a
//! DST-shaped zone is `timespec::tests::fuzz_resolved_spec_is_never_in_the_future`).
#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/tui/src/timespec.rs"]
mod timespec;

fuzz_target!(|data: &[u8]| {
    // 8 bytes of `now`, 3 of zone offset, the rest is the spec.
    if data.len() < 11 {
        return;
    }
    let now = u64::from_le_bytes(data[..8].try_into().unwrap());
    let raw = i32::from_le_bytes([data[8], data[9], data[10], 0]);
    let off = raw.rem_euclid(2 * 86_399 + 1) - 86_399;
    let spec = String::from_utf8_lossy(&data[11..]);
    let fixed = chrono::FixedOffset::east_opt(off).expect("offset in range");
    for got in [
        timespec::parse_spec_in(&fixed, &spec, now),
        timespec::parse_spec_in(&chrono::Utc, &spec, now),
        timespec::parse_spec(&spec, now),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            got <= now,
            "{spec:?} at {now} (offset {off}) resolved to {got}, in the future"
        );
    }
});
