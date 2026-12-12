//! The whole Intel backend in both dialects (i915 and xe) — hwmon power/energy/temp/fan,
//! gt frequencies, throttle_reason_*, fdinfo engines and memory — over a copy of a
//! committed fixture tree whose files the fuzzer rewrites (format:
//! `gpuviewer_fuzz::with_mutated_tree`). Two refreshes per input for the delta paths.
#![no_main]
use std::sync::OnceLock;

use gpuviewer_core::intel::IntelBackend;
use gpuviewer_core::GpuBackend;
use gpuviewer_fuzz::{check_procs, check_sample, trees, with_mutated_tree, Trees};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    static T: OnceLock<Trees> = OnceLock::new();
    let t = T.get_or_init(|| trees("intel-"));
    with_mutated_tree(t, data, |root| {
        let Ok(mut b) = IntelBackend::with_root(root) else {
            return;
        };
        for dev in b.devices() {
            let _ = b.static_info(&dev);
            for _ in 0..2 {
                if let Ok(s) = b.refresh_dynamic(&dev) {
                    check_sample(&s);
                }
                if let Ok(p) = b.refresh_processes(&dev) {
                    check_procs(&p);
                }
            }
        }
    });
});
