//! The real binary without a display: a clear error and exit 1, never a panic.
//! (X11/Wayland platforms only — macOS and Windows always have their window server.)

#![cfg(all(unix, not(target_os = "macos")))]

use std::process::Command;

fn gui(display: Option<&str>) -> std::process::Output {
    let scratch =
        std::env::temp_dir().join(format!("gpuviewer-gui-nodisplay-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_gpuviewer-gui"));
    c.args(["--mock", "--no-tray"])
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        // Hermetic: nothing may be read from or written to the user's dirs.
        .env("HOME", &scratch)
        .env("XDG_DATA_HOME", &scratch)
        .env("XDG_CONFIG_HOME", &scratch)
        .env("XDG_RUNTIME_DIR", &scratch)
        .env("GPUVIEWER_BIN", scratch.join("no-such-gpuviewer"))
        .env("GPUVIEWER_TRAY_BIN", scratch.join("no-such-tray"));
    if let Some(d) = display {
        c.env("DISPLAY", d);
    }
    c.output().expect("run gpuviewer-gui")
}

fn assert_clean_refusal(out: &std::process::Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "exit 1, not a panic (101): {err}"
    );
    assert!(err.contains("cannot open a window"), "{err}");
    assert!(
        err.contains("gpuviewer"),
        "names the terminal alternative: {err}"
    );
    assert!(!err.contains("panicked"), "no panic text: {err}");
}

/// No display variable at all.
#[test]
fn no_display_is_a_clear_error_not_a_panic() {
    assert_clean_refusal(&gui(None));
}

/// A display that is named but unreachable (no X server on :87): winit's error became
/// iced's `expect` panic; it is caught and reported the same way.
#[test]
fn an_unreachable_display_is_a_clear_error_not_a_panic() {
    assert_clean_refusal(&gui(Some(":87")));
}
