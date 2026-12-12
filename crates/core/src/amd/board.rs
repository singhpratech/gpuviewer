//! RAS error counters and the PCIe link of the board's SLOT (walking past AMD's on-board
//! bridges, which report their own internal link).

use super::*;

/// amdgpu RAS memory (UMC) error counts from `ras/umc_err_count` ("ue: N\nce: M"):
/// `(uncorrectable, correctable)`. Only the UMC block — the memory controller — is
/// read: it is the analogue of NVML's memory ECC counters; the gfx/sdma/mmhub blocks'
/// counts are different hardware and are not summed in. Each count is `None` unless its
/// line parses.
pub fn parse_ras_err_count(text: &str) -> (Option<u64>, Option<u64>) {
    let mut ue = None;
    let mut ce = None;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            match k.trim() {
                "ue" => ue = v.trim().parse().ok(),
                "ce" => ce = v.trim().parse().ok(),
                _ => {}
            }
        }
    }
    (ue, ce)
}

/// The PCIe link between the card and its SLOT (the platform's port), resolved through
/// the card's own bridge topology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotLink {
    /// The highest AMD PCI function on the path — the card's upstream switch port (or
    /// the GPU itself when it sits directly on the platform port). Its
    /// `current_link_*` files describe the slot link.
    pub port: PathBuf,
    /// Highest generation BOTH ends support (min of this port's and its partner's max).
    pub max_gen: Option<u32>,
    pub max_width: Option<u32>,
}

/// `current_link_speed`/`max_link_speed` text ("16.0 GT/s PCIe", "8 GT/s") → PCIe
/// generation. Unknown rates are `None`, never rounded to a neighbour.
pub fn pcie_gen_of(speed: &str) -> Option<u32> {
    let gts: f32 = speed.split_whitespace().next()?.parse().ok()?;
    [
        (2.5, 1),
        (5.0, 2),
        (8.0, 3),
        (16.0, 4),
        (32.0, 5),
        (64.0, 6),
    ]
    .into_iter()
    .find(|(r, _)| (gts - r).abs() < 0.01)
    .map(|(_, g)| g)
}

pub(super) fn link_gen(dir: &Path, file: &str) -> Option<u32> {
    pcie_gen_of(&read_trim(&dir.join(file))?)
}

pub(super) fn link_width(dir: &Path, file: &str) -> Option<u32> {
    read_parse::<u32>(&dir.join(file)).filter(|&w| (1..=32).contains(&w))
}

/// A PCI function directory (sysfs `…/0000:bb:dd.f`): has `vendor` and `class` files.
pub(super) fn is_pci_function(dir: &Path) -> bool {
    dir.join("vendor").is_file() && dir.join("class").is_file()
}

/// An AMD PCI-to-PCI bridge (class 0x0604xx, vendor 0x1002) — the internal switch every
/// Navi/MI dGPU sits behind.
pub(super) fn is_amd_bridge(dir: &Path) -> bool {
    read_trim(&dir.join("vendor")).as_deref() == Some("0x1002")
        && read_trim(&dir.join("class")).is_some_and(|c| c.starts_with("0x0604"))
}

/// Resolve the SLOT link of the GPU whose canonical sysfs PCI dir is `gpu`.
///
/// The card's own `current_link_*` files describe the link to its internal switch (a
/// Navi 31 reports 16 GT/s x16 there whatever slot it is in). The slot link is the
/// upstream side of the topmost AMD bridge above the GPU: walk up while the parent is
/// an AMD PCI bridge; the function reached is `port`, and its parent is the platform's
/// port at the other end of the slot link. The maximum is the lower of the two ends
/// (a Gen4 card in a Gen3 slot runs Gen3 at best).
///
/// `None` — rather than a misread — when the topology is not a plain PCI chain (a
/// non-PCI parent: an APU on the SoC fabric, a fixture tree, an unexpected layout), or
/// when the device is not a discrete card (`pp_dpm_pcie` absent: APUs have no PCIe DPM
/// and their "link" files describe an on-die bus).
pub fn slot_link(gpu: &Path) -> Option<SlotLink> {
    if !gpu.join("pp_dpm_pcie").is_file() || !is_pci_function(gpu) {
        return None;
    }
    let mut port = gpu.to_path_buf();
    let mut up = gpu.parent()?.to_path_buf();
    while is_pci_function(&up) && is_amd_bridge(&up) {
        port = up.clone();
        up = up.parent()?.to_path_buf();
    }
    // The partner must itself be a PCI function (a root or platform switch port);
    // reaching the root-complex dir means there is no slot link to describe.
    if !is_pci_function(&up) {
        return None;
    }
    let min = |a: Option<u32>, b: Option<u32>| match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        _ => None,
    };
    Some(SlotLink {
        max_gen: min(
            link_gen(&port, "max_link_speed"),
            link_gen(&up, "max_link_speed"),
        ),
        max_width: min(
            link_width(&port, "max_link_width"),
            link_width(&up, "max_link_width"),
        ),
        port,
    })
}
