//! The real binary without a display: a clear error and exit 1, never a panic.
//! (X11/Wayland platforms only — macOS and Windows always have their window server.)

#![cfg(all(unix, not(target_os = "macos")))]

use std::process::Command;

fn gui(display: Option<&str>) -> std::process::Output {
    // One scratch per case: both run at once, and a shared runtime dir would let one
    // see the other's single-window lock (and "raise" it instead of failing).
    let scratch = std::env::temp_dir().join(format!(
        "gpuviewer-gui-nodisplay-{}-{}",
        std::process::id(),
        display.unwrap_or("none").replace(':', "")
    ));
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

/// A second launch while a window is open (another menu click, the tray's "Open
/// gpuviewer") never opens a second window: it leaves a raise request for the open one
/// and exits 0 — even with no display of its own.
#[test]
fn a_second_launch_raises_the_open_window_and_exits_0() {
    use gpuviewer_ipc::gui_instance::{claim, lock_path, raise_path, Claim};
    let scratch = std::env::temp_dir().join(format!("gpuviewer-gui-second-{}", std::process::id()));
    let state = scratch.join("gpuviewer");
    gpuviewer_ipc::prepare_private_dir(&state).unwrap();
    let lock = lock_path(&state, true);
    let Claim::First(_held) = claim(&lock).unwrap() else {
        panic!("the test holds the window lock");
    };
    let out = Command::new(env!("CARGO_BIN_EXE_gpuviewer-gui"))
        .args(["--mock", "--no-tray"])
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("HOME", &scratch)
        .env("XDG_DATA_HOME", &scratch)
        .env("XDG_CONFIG_HOME", &scratch)
        .env("XDG_RUNTIME_DIR", &scratch)
        .env("GPUVIEWER_BIN", scratch.join("no-such-gpuviewer"))
        .env("GPUVIEWER_TRAY_BIN", scratch.join("no-such-tray"))
        .output()
        .expect("run gpuviewer-gui");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("already open"), "{text}");
    assert!(
        raise_path(&lock).exists(),
        "the request is left for the window"
    );
    let _ = std::fs::remove_dir_all(scratch);
}

/// The "already open" line into a reader that went away (`gpuviewer-gui | true` from a
/// launcher script): the raise request is still left and the launch exits 0 — the
/// `println!` there panicked (exit 101) on a closed stdout.
#[test]
fn a_second_launch_into_a_closed_stdout_still_raises_and_exits_0() {
    use gpuviewer_ipc::gui_instance::{claim, lock_path, raise_path, Claim};
    let scratch = std::env::temp_dir().join(format!(
        "gpuviewer-gui-second-closed-{}",
        std::process::id()
    ));
    let state = scratch.join("gpuviewer");
    gpuviewer_ipc::prepare_private_dir(&state).unwrap();
    let lock = lock_path(&state, true);
    let Claim::First(_held) = claim(&lock).unwrap() else {
        panic!("the test holds the window lock");
    };
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    let out = Command::new(env!("CARGO_BIN_EXE_gpuviewer-gui"))
        .args(["--mock", "--no-tray"])
        .stdout(writer)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("HOME", &scratch)
        .env("XDG_DATA_HOME", &scratch)
        .env("XDG_CONFIG_HOME", &scratch)
        .env("XDG_RUNTIME_DIR", &scratch)
        .env("GPUVIEWER_BIN", scratch.join("no-such-gpuviewer"))
        .env("GPUVIEWER_TRAY_BIN", scratch.join("no-such-tray"))
        .output()
        .expect("run gpuviewer-gui");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(
        raise_path(&lock).exists(),
        "the request is left for the window"
    );
    let _ = std::fs::remove_dir_all(scratch);
}
