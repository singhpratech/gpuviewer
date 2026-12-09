//! Host (whole-machine) CPU and RAM sampling — the CPU side a GPU stall is read against.
//!
//! Deliberately trait-free: there is exactly one host, so there is no registry, no vendor
//! split and no dedupe. The collector owns one [`HostSampler`] and samples it once per
//! tick, stamping the frame's timestamp.
//!
//! Stub for now: every metric is `None` ("could not read it here"), which every consumer
//! already renders as unavailable — never as zero.

use crate::model::{now_ms, HostSample};

/// Stateful host sampler. Whole-host CPU% needs two cumulative readings to difference,
/// so the sampler keeps the previous one between calls.
#[derive(Debug, Default)]
pub struct HostSampler {
    _private: (),
}

impl HostSampler {
    pub fn new() -> Self {
        Self::default()
    }

    /// One host reading. Metrics the platform cannot report (or that need a previous
    /// reading that does not exist yet) are `None`.
    pub fn sample(&mut self) -> HostSample {
        HostSample {
            ts_ms: now_ms(),
            cpu_pct: None,
            mem_used_bytes: None,
            mem_total_bytes: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_sampler_reports_nothing_rather_than_zero() {
        let mut h = HostSampler::new();
        let s = h.sample();
        assert!(s.ts_ms > 0, "the sample is timestamped");
        assert_eq!(s.cpu_pct, None);
        assert_eq!(s.mem_used_bytes, None);
        assert_eq!(s.mem_total_bytes, None);
    }
}
