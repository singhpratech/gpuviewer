//! The whole AMD backend — hwmon values, DPM tables, gpu_busy_percent, gpu_metrics,
//! fdinfo, uevent, amdgpu.ids — over a copy of a committed fixture tree whose files the
//! fuzzer rewrites (format: `gpuviewer_fuzz::with_mutated_tree`). Two dynamic and
//! process refreshes per input, so the delta paths run too.
#![no_main]
use std::sync::OnceLock;

use gpuviewer_core::amd::AmdBackend;
use gpuviewer_core::GpuBackend;
use gpuviewer_fuzz::{check_procs, check_sample, trees, with_mutated_tree, Trees};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    static T: OnceLock<Trees> = OnceLock::new();
    let t = T.get_or_init(|| trees("amd-"));
    with_mutated_tree(t, data, |root| {
        let Ok(mut b) = AmdBackend::with_root(root) else {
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
