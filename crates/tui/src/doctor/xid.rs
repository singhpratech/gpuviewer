//! The `xid errors` line of `gpuviewer doctor`: whether NVIDIA Xid errors are recorded
//! here, keyed on what the NVIDIA DRIVER lists — not on a device NVML opened.

use gpuviewer_core::{StaticInfo, Vendor};

/// Whether this session opened a real NVIDIA device — through NVML, not the mock (whose
/// devices play an NVIDIA board, also as the no-real-GPU fallback without `--mock`).
pub(super) fn opened_nvidia(infos: &[StaticInfo]) -> bool {
    infos
        .iter()
        .any(|i| i.vendor == Vendor::Nvidia && i.backend == "nvidia")
}

/// The `xid errors` verdict as `(json status, sentence)`. "A real NVIDIA device is here"
/// means the DRIVER lists a board (`/proc/driver/nvidia/gpus`), opened or not: the old
/// line keyed on an opened device and said "not applicable — no real NVIDIA device" on a
/// machine whose RTX 4090 was in a driver fault (NVML handle error 999) — the one board
/// whose Xid errors matter most. The collector attributes an Xid only to a device in its
/// frames, so for an unopened board it is honestly OFF, and the kernel log is named.
pub(super) fn xid_verdict(
    mock: bool,
    opened: bool,
    driver_gpus: &[String],
    watch: impl FnOnce() -> Result<(), String>,
) -> (&'static str, String) {
    if mock {
        return (
            "not_applicable",
            "not applicable — simulated session (--mock)".into(),
        );
    }
    if opened {
        return match watch() {
            Ok(()) => (
                "enabled",
                "enabled — NVIDIA Xid errors are read from the kernel log".into(),
            ),
            Err(why) => ("off", format!("off — {why}")),
        };
    }
    if !driver_gpus.is_empty() {
        let gpus: Vec<_> = driver_gpus
            .iter()
            .map(|g| gpuviewer_core::printable(g))
            .collect();
        return (
            "off",
            format!(
                "off — the NVIDIA driver lists {} but no NVIDIA device could be opened (see \
                 backends), and an Xid is recorded only against a monitored device; read \
                 the kernel log directly (dmesg | grep -e NVRM -e Xid)",
                gpus.join(", ")
            ),
        );
    }
    // Only Linux has the driver's own list to consult; elsewhere what is known is that
    // no NVIDIA device opened.
    let why = if cfg!(target_os = "linux") {
        "no NVIDIA driver loaded (no /proc/driver/nvidia/gpus)"
    } else {
        "no NVIDIA device opened"
    };
    ("not_applicable", format!("not applicable — {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checklist 3.2: with the RTX 4090 in a driver fault (listed by the driver, NVML
    /// handle error 999) doctor said "xid errors  not applicable — no real NVIDIA device".
    /// The board is real; Xid recording is OFF for it, and the line says why.
    #[test]
    fn xid_line_keys_on_the_driver_not_on_an_opened_device() {
        let never = || -> Result<(), String> { panic!("no watch probe without a device") };
        let faulted = ["0000:01:00.0".to_string()];
        let (status, line) = xid_verdict(false, false, &faulted, never);
        assert_eq!(status, "off");
        assert!(line.contains("driver lists 0000:01:00.0"), "{line}");
        assert!(line.contains("no NVIDIA device could be opened"), "{line}");
        assert!(!line.contains("no real NVIDIA device"), "{line}");
        // An opened device: the kernel-log probe decides.
        assert_eq!(xid_verdict(false, true, &faulted, || Ok(())).0, "enabled");
        let (s, l) = xid_verdict(false, true, &faulted, || Err("restricted".into()));
        assert_eq!((s, l.as_str()), ("off", "off — restricted"));
        // No driver, or a simulation: not applicable, with the reason.
        assert_eq!(xid_verdict(false, false, &[], never).0, "not_applicable");
        assert!(xid_verdict(true, true, &faulted, never)
            .1
            .contains("--mock"));
    }

    /// The mock's devices play an NVIDIA board — also as the fallback without `--mock`;
    /// only a device NVML opened counts.
    #[test]
    fn only_an_nvml_device_counts_as_an_opened_nvidia_device() {
        let mut info: StaticInfo = serde_json::from_value(serde_json::json!({
            "id": "mock:0000:01:00.0", "vendor": "nvidia", "name": "sim", "backend": "mock",
        }))
        .unwrap();
        assert_eq!(info.vendor, Vendor::Nvidia);
        assert!(!opened_nvidia(std::slice::from_ref(&info)));
        info.backend = "nvidia".into();
        assert!(opened_nvidia(&[info]));
    }
}
