//! AMD `gpu_metrics` (a versioned packed binary struct, v1.0–v3.0): the single-blob
//! decoder and the delta decoder over two blobs. The first input byte picks where the
//! rest is split in two.
#![no_main]
use gpuviewer_core::amd::{decode_gpu_metrics_throttle, decode_gpu_metrics_throttle_delta};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = decode_gpu_metrics_throttle(data);
    if let Some((&cut, rest)) = data.split_first() {
        let at = (cut as usize * rest.len()) / 255;
        let (a, b) = rest.split_at(at.min(rest.len()));
        let _ = decode_gpu_metrics_throttle(a);
        let _ = decode_gpu_metrics_throttle_delta(a, b);
        let _ = decode_gpu_metrics_throttle_delta(b, a);
    }
});
