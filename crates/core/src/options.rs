//! Process-wide collection options the frontends set once at startup, before the first
//! tick. A plain atomic rather than a parameter threaded through `all_backends`: the
//! registry signature stays the one every frontend and test already calls, and the
//! backends read the switch per tick (so a test can flip it without re-initializing).

use std::sync::atomic::{AtomicBool, Ordering};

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
