//! Windows PDH counter-instance names (`pid_1234_luid_0x..._phys_0_eng_3_engtype_3D`):
//! the any-OS grammar half of the wddm backend.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    for line in text.lines() {
        let _ = gpuviewer_core::wddm::pdh::parse_instance(line);
    }
});
