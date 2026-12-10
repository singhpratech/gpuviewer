//! Process-wide collection options the frontends set once at startup, before the first
//! tick. A plain atomic rather than a parameter threaded through `all_backends`: the
//! registry signature stays the one every frontend and test already calls, and the
//! backends read the switch per tick (so a test can flip it without re-initializing).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static PCIE_THROUGHPUT: AtomicBool = AtomicBool::new(false);

/// Opt in to NVML PCIe throughput sampling (`DynamicSample::pcie_tx_kb_s` /
/// `pcie_rx_kb_s`). OFF by default because each direction's read BLOCKS for ~20 ms inside
/// the driver (it counts bytes over a 20 ms window), i.e. ~40 ms per NVIDIA GPU per tick —
/// a cost every user would pay for a number most never look at. Enabled by
/// `gpuviewer --pcie-throughput` or `pcie_throughput = true` in config.toml.
pub fn set_pcie_throughput(on: bool) {
    PCIE_THROUGHPUT.store(on, Ordering::Relaxed);
}

/// Whether PCIe throughput sampling was opted into (see [`set_pcie_throughput`]).
pub fn pcie_throughput_enabled() -> bool {
    PCIE_THROUGHPUT.load(Ordering::Relaxed)
}

/// What `--pcie-throughput` costs per NVIDIA GPU per tick, measured on the dev RTX 4090
/// Laptop (docs/performance.md "PCIe throughput"): the two NVML reads block ~20 ms each
/// inside the driver, ~45 ms together with the call overhead.
pub const PCIE_THROUGHPUT_COST_PER_GPU: Duration = Duration::from_millis(45);

/// The cadence to run with PCIe throughput on `nvidia_gpus` NVIDIA GPUs at the requested
/// `interval`, and what to tell the user. The reads are serial, so their cost grows with
/// the GPU count: past a QUARTER of the interval it is worth a warning; past HALF, the
/// tick would spend most of its budget blocked in the driver (16 GPUs ≈ 720 ms of a 1 s
/// tick) and an ordinary hiccup would overrun it, so the cadence is raised to twice the
/// cost (rounded up to 100 ms) — said out loud, never silently.
pub fn pcie_throughput_cadence(
    nvidia_gpus: usize,
    interval: Duration,
) -> (Duration, Option<String>) {
    let cost = PCIE_THROUGHPUT_COST_PER_GPU * u32::try_from(nvidia_gpus).unwrap_or(u32::MAX);
    if nvidia_gpus == 0 || cost * 4 <= interval {
        return (interval, None);
    }
    let ms = |d: Duration| d.as_millis();
    if cost * 2 <= interval {
        return (
            interval,
            Some(format!(
                "--pcie-throughput blocks ~{} ms of every {} ms tick on {nvidia_gpus} NVIDIA \
                 GPU(s) (~{} ms each)",
                ms(cost),
                ms(interval),
                ms(PCIE_THROUGHPUT_COST_PER_GPU)
            )),
        );
    }
    let raised_ms = u64::try_from(ms(cost * 2))
        .unwrap_or(u64::MAX)
        .div_ceil(100)
        .saturating_mul(100);
    (
        Duration::from_millis(raised_ms),
        Some(format!(
            "--pcie-throughput blocks ~{} ms per tick on {nvidia_gpus} NVIDIA GPU(s) — more \
             than half of the {} ms interval; cadence raised to {raised_ms} ms",
            ms(cost),
            ms(interval)
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cost scales with the GPU count: silent at one GPU on 1 s, a warning past a
    /// quarter of the tick, a raised cadence (2× the cost) past half — so 16 GPUs never
    /// try to fit ~720 ms of blocking reads into a 1 s tick.
    #[test]
    fn pcie_cost_warns_then_raises_the_cadence() {
        let s = Duration::from_secs(1);
        assert_eq!(pcie_throughput_cadence(0, s), (s, None));
        assert_eq!(pcie_throughput_cadence(1, s), (s, None));
        assert_eq!(pcie_throughput_cadence(5, s), (s, None), "225 ms ≤ 250 ms");
        let (i, w) = pcie_throughput_cadence(6, s);
        assert_eq!(i, s, "270 ms: warn only");
        assert!(w.unwrap().contains("~270 ms of every 1000 ms"));
        let (i, w) = pcie_throughput_cadence(16, s);
        assert_eq!(i, Duration::from_millis(1500), "720 ms → 1440 → 1500");
        assert!(w.unwrap().contains("cadence raised to 1500 ms"));
        // A fast interval trips it with one GPU.
        let (i, w) = pcie_throughput_cadence(1, Duration::from_millis(100));
        assert_eq!(i, Duration::from_millis(100), "45 ms ≤ 50 ms: warn only");
        assert!(w.is_some());
        let (i, _) = pcie_throughput_cadence(2, Duration::from_millis(100));
        assert_eq!(i, Duration::from_millis(200));
        // Whatever comes out, the blocking cost fits in half of it.
        for n in 1..64usize {
            for ms in [100, 250, 1000, 5000] {
                let (i, _) = pcie_throughput_cadence(n, Duration::from_millis(ms));
                assert!(
                    PCIE_THROUGHPUT_COST_PER_GPU * n as u32 * 2 <= i,
                    "{n} @ {ms}"
                );
            }
        }
    }
}
