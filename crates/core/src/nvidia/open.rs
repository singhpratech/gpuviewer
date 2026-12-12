//! Devices NVML COUNTS but cannot open. Split out of `nvidia.rs`; pure, tested on every OS.
//!
//! Real case (the dev RTX 4090 Laptop, 2026-12-10, after an `NVRM: _issueRpcAndWait:
//! rpcSendMessage failed` in the kernel log): `nvmlDeviceGetCount_v2` answered 1 and
//! `nvmlDeviceGetHandleByIndex_v2(0)` answered 999 "Unknown Error". The handle loop used
//! to `continue` past the failure and then report `NoDevices("NVML loaded but no
//! devices")` — the silent-at-launch class — so the board vanished from every surface
//! and `doctor` stated a cause that was not the observed one. Now the observed error is
//! kept: every handle failing is a real FAILURE ([`BackendError::Unavailable`], printed at
//! launch and listed by `doctor`), and a board that fails beside working ones is an
//! "unserved" note ([`crate::GpuBackend::unserved`]).

use nvml_wrapper::error::NvmlError;

use crate::backend::BackendError;

/// An NVML init failure, classified: a missing library (no NVIDIA driver installed — the
/// usual case on an AMD/Intel-only machine) means this machine has no NVIDIA device to
/// serve and is [`BackendError::NoDevices`]; anything else (a driver/library mismatch,
/// a driver that failed to load, no permission) is a real failure worth a warning.
pub(super) fn nvml_init_error(e: NvmlError) -> BackendError {
    match e {
        NvmlError::LibloadingError(_) | NvmlError::LibraryNotFound => {
            BackendError::NoDevices(format!("no NVIDIA driver library (NVML): {e}"))
        }
        e => BackendError::Unavailable(format!("NVML unavailable: {e}")),
    }
}

/// What the user can do next, stated without guessing the cause: NVML reports only its
/// own error code, and the driver's reason (if any) is in its own tools' output.
const WHERE_TO_LOOK: &str =
    "nvidia-smi and the kernel log (dmesg, NVRM lines) show the driver's side";

/// One board NVML counted but would not open: its NVML index and the error NVML gave.
pub(super) type HandleFailure = (u32, String);

/// A handle error as the user can match it against other tools. nvml-wrapper words
/// NVML_ERROR_UNKNOWN as "an internal driver error occurred" — a gloss; NVML's own
/// string (what `nvidia-smi` prints for the same 999) is "Unknown Error", so that and
/// the code are what is shown.
pub(super) fn handle_error(e: &NvmlError) -> String {
    match e {
        NvmlError::Unknown => "Unknown Error (NVML_ERROR_UNKNOWN = 999)".into(),
        e => e.to_string(),
    }
}

/// The init verdict when NVML counted `count` devices and opened none of them. `count`
/// 0 is the genuine "no device" case (silent at launch); anything else is a failure
/// that names the observed NVML error per board.
pub(super) fn none_opened(count: u32, failures: &[HandleFailure]) -> BackendError {
    if count == 0 || failures.is_empty() {
        return BackendError::NoDevices("NVML loaded but reports no devices".into());
    }
    let what = if count == 1 {
        "1 NVIDIA GPU but could not open it".to_string()
    } else {
        format!("{count} NVIDIA GPUs but could not open any of them")
    };
    BackendError::Unavailable(format!(
        "NVML counts {what} ({}) — {WHERE_TO_LOOK}",
        list(failures)
    ))
}

/// The per-board notes for boards that failed while others opened: each is shown by
/// `doctor` and printed at launch, so a board never disappears without a word.
pub(super) fn unserved_notes(count: u32, failures: &[HandleFailure]) -> Vec<String> {
    failures
        .iter()
        .map(|(i, e)| {
            format!(
                "NVIDIA GPU index {i} (of {count} NVML counts) could not be opened: {e} — \
                 not shown; {WHERE_TO_LOOK}"
            )
        })
        .collect()
}

fn list(failures: &[HandleFailure]) -> String {
    failures
        .iter()
        .map(|(i, e)| format!("index {i}: {e}"))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real fault: count 1, handle error 999. A failure that names the observed
    /// error — never the silent "no devices" class.
    #[test]
    fn a_counted_board_that_will_not_open_is_a_failure_naming_the_error() {
        let e = none_opened(1, &[(0, "Unknown Error".into())]);
        let BackendError::Unavailable(why) = &e else {
            panic!("must be a launch-visible failure, got {e:?}")
        };
        assert!(
            why.contains("NVML counts 1 NVIDIA GPU but could not open it"),
            "{why}"
        );
        assert!(why.contains("index 0: Unknown Error"), "{why}");
        assert!(why.contains("dmesg"), "{why}");
        assert!(!why.contains("no devices"), "{why}");
        // The launch filter prints it.
        let lines = crate::backend::launch_warnings(&[("nvidia", e)]);
        assert_eq!(lines.len(), 1, "{lines:?}");
    }

    #[test]
    fn several_boards_list_every_observed_error() {
        let e = none_opened(
            2,
            &[
                (0, "Unknown Error".into()),
                (1, "Insufficient Permissions".into()),
            ],
        );
        let why = e.to_string();
        assert!(
            why.contains("2 NVIDIA GPUs but could not open any"),
            "{why}"
        );
        assert!(why.contains("index 0: Unknown Error; index 1: Insufficient Permissions"));
    }

    #[test]
    fn the_unknown_error_reads_as_nvml_words_it_with_its_code() {
        assert_eq!(
            handle_error(&NvmlError::Unknown),
            "Unknown Error (NVML_ERROR_UNKNOWN = 999)"
        );
        assert_eq!(
            handle_error(&NvmlError::NoPermission),
            NvmlError::NoPermission.to_string()
        );
    }

    /// Zero counted devices stays the quiet "this vendor is not here" outcome.
    #[test]
    fn zero_counted_devices_stays_silent() {
        assert!(matches!(none_opened(0, &[]), BackendError::NoDevices(_)));
        assert!(crate::backend::launch_warnings(&[("nvidia", none_opened(0, &[]))]).is_empty());
    }

    #[test]
    fn a_partly_failed_set_notes_each_unopened_board() {
        let n = unserved_notes(2, &[(1, "Unknown Error".into())]);
        assert_eq!(n.len(), 1);
        assert!(n[0].contains("index 1 (of 2 NVML counts) could not be opened: Unknown Error"));
        assert!(unserved_notes(2, &[]).is_empty());
    }
}
