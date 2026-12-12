//! i915 (`drm-engine-*` ns) and xe (`drm-cycles-*`) fdinfo, two sightings of one client:
//! the rate math must yield `None` or a finite 0..=100.
//! Input: `[dt lo][dt hi] prev \0 cur` (dt in ms).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 {
        return;
    }
    let dt = u16::from_le_bytes([data[0], data[1]]) as u64;
    let text = String::from_utf8_lossy(&data[2..]);
    let (prev, cur) = text.split_once('\0').unwrap_or((&text, &text));
    gpuviewer_core::intel::fuzzing::fdinfo(prev, cur, dt);
});
