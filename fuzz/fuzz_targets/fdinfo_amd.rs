//! amdgpu fdinfo (`drm-*` 5.19+ and the bare-`pdev` 5.14 dialect), several fds of one
//! client max-merged as the scan does, plus the sysfs value helpers (DPM tables, DRM
//! sizes, percent/fan/power conversions). Input: fdinfo blobs separated by a NUL byte.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let blobs: Vec<&str> = text.split('\0').collect();
    gpuviewer_core::amd::fuzzing::fdinfo(&blobs);
    gpuviewer_core::amd::fuzzing::values(&text);
});
