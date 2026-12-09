//! Is a gpuviewer-tray running, and how to ask it to quit.
//!
//! The tray holds a kernel lock on its single-instance file for its whole life
//! (`crates/tray/src/instance.rs`) and writes its pid beside it. Probing = trying that
//! lock for an instant: held means a tray runs. This mirrors the tray's path rule
//! (`instance::lock_path`) rather than linking the tray crate — the two programs share
//! nothing but files — and a test pins the two copies together.

use std::ffi::OsString;
use std::fs::{OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// The tray's exit status for "another gpuviewer-tray already holds the instance lock"
/// (`crates/tray/src/instance.rs` `ALREADY_RUNNING_EXIT`). Every other failure is a
/// different code and must be reported, never read as "already running".
pub const TRAY_ALREADY_RUNNING_EXIT: i32 = 3;

/// The tray's instance-lock path: `$XDG_RUNTIME_DIR` (Linux) else the temp dir, with
/// the user name on a shared temp dir. A copy of the tray's `instance::lock_path`.
pub fn lock_path(
    mock: bool,
    runtime_dir: Option<OsString>,
    temp_dir: &Path,
    user: Option<String>,
) -> PathBuf {
    let mode = if mock { "-mock" } else { "" };
    match runtime_dir.filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join(format!("gpuviewer-tray{mode}.lock")),
        None => {
            let user = user.filter(|u| !u.is_empty() && !u.contains(['/', '\\']));
            let suffix = user.map(|u| format!("-{u}")).unwrap_or_default();
            temp_dir.join(format!("gpuviewer-tray{mode}{suffix}.lock"))
        }
    }
}

pub fn default_lock_path(mock: bool) -> PathBuf {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .ok();
    #[cfg(target_os = "linux")]
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    #[cfg(not(target_os = "linux"))]
    let runtime = None;
    lock_path(mock, runtime, &std::env::temp_dir(), user)
}

/// Where the tray writes its pid: beside the lock (a separate file — on Windows the
/// held lock covers the lock file's whole range, so it cannot be read).
pub fn pid_path(lock: &Path) -> PathBuf {
    lock.with_extension("pid")
}

/// Where a tray this window launches writes its stderr: why it exited, if it did.
pub fn launch_log_path(lock: &Path) -> PathBuf {
    lock.with_extension("log")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayState {
    NotRunning,
    /// A tray holds the lock; `pid` from its note when readable.
    Running {
        pid: Option<u32>,
    },
    /// The lock could not be probed (permissions, I/O): unknown, never "not running".
    Unknown(String),
}

/// Probe the tray's instance lock without creating anything.
pub fn probe(lock: &Path) -> TrayState {
    let file = match OpenOptions::new().read(true).write(true).open(lock) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TrayState::NotRunning,
        Err(e) => return TrayState::Unknown(format!("{}: {e}", lock.display())),
    };
    match file.try_lock() {
        // Free: no tray. The lock drops with `file` at once.
        Ok(()) => TrayState::NotRunning,
        Err(TryLockError::WouldBlock) => TrayState::Running {
            pid: read_pid(&pid_path(lock)),
        },
        Err(TryLockError::Error(e)) => TrayState::Unknown(format!("{}: {e}", lock.display())),
    }
}

fn read_pid(p: &Path) -> Option<u32> {
    std::fs::read_to_string(p)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|&p| p > 1)
}

/// Ask the running tray to quit: SIGTERM, its clean-shutdown path (the recording's tail
/// and stop mark are written). Only while it still holds the lock, and on Linux only if
/// the pid really is a gpuviewer-tray — a recycled pid is never signalled.
#[cfg(unix)]
pub fn quit(lock: &Path) -> Result<(), String> {
    let TrayState::Running { pid } = probe(lock) else {
        return Err("gpuviewer-tray is not running".into());
    };
    let pid =
        pid.ok_or("gpuviewer-tray runs, but its pid note is missing — quit it from its tray icon")?;
    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if comm.trim() != "gpuviewer-tray" {
            return Err(format!(
                "pid {pid} is not gpuviewer-tray ({}) — quit the tray from its icon",
                comm.trim()
            ));
        }
    }
    let st = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("kill: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("could not signal gpuviewer-tray (pid {pid})"))
    }
}

/// Windows: the tray stops only from its own menu (it has no signal to ask it with).
#[cfg(not(unix))]
pub fn quit(_lock: &Path) -> Result<(), String> {
    Err("quit gpuviewer-tray from its tray icon menu".into())
}

/// Whether this OS can quit the tray from here (Settings shows a button, else the menu
/// instruction).
pub const CAN_QUIT: bool = cfg!(unix);

/// Held by tests to stand in for a running tray.
#[cfg(test)]
pub fn hold(lock: &Path, pid: u32) -> std::fs::File {
    let f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock)
        .unwrap();
    f.try_lock().unwrap();
    std::fs::write(pid_path(lock), format!("{pid}\n")).unwrap();
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The GUI's copy of the tray's lock-path rule and exit code must stay the tray's:
    /// a drift here makes the GUI probe a file no tray ever locks.
    #[test]
    fn mirrors_the_trays_instance_lock_and_exit_code() {
        let tray = include_str!("../../tray/src/instance.rs");
        let ours = include_str!("trayctl.rs");
        let body = |src: &str| {
            let a = src.find("pub fn lock_path(").expect("lock_path");
            let b = a + src[a..].find("\n}\n").expect("end of lock_path");
            src[a..b].to_string()
        };
        assert_eq!(body(tray), body(ours), "lock_path drifted from the tray's");
        assert!(
            tray.contains(&format!(
                "pub const ALREADY_RUNNING_EXIT: u8 = {TRAY_ALREADY_RUNNING_EXIT};"
            )),
            "the tray's already-running exit code drifted"
        );
        assert!(tray.contains("with_extension(\"pid\")"), "the pid note");
    }

    #[test]
    fn probe_tells_running_from_absent_and_reads_the_pid() {
        let dir =
            std::env::temp_dir().join(format!("gpuviewer-gui-trayctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("gpuviewer-tray.lock");
        assert_eq!(probe(&lock), TrayState::NotRunning, "no file: no tray");
        assert!(!lock.exists(), "probing never creates the lock file");
        let held = hold(&lock, 4242);
        assert_eq!(probe(&lock), TrayState::Running { pid: Some(4242) });
        drop(held);
        assert_eq!(
            probe(&lock),
            TrayState::NotRunning,
            "a released lock is free"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Quitting checks the lock is still held and (Linux) that the pid is a tray: a
    /// stale or recycled pid is never signalled.
    #[cfg(target_os = "linux")]
    #[test]
    fn quit_never_signals_a_pid_that_is_not_the_tray() {
        let dir =
            std::env::temp_dir().join(format!("gpuviewer-gui-trayquit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("gpuviewer-tray.lock");
        assert!(quit(&lock).unwrap_err().contains("not running"));
        // Our own pid (a test binary, not a tray) behind a held lock.
        let held = hold(&lock, std::process::id());
        let e = quit(&lock).unwrap_err();
        assert!(e.contains("is not gpuviewer-tray"), "{e}");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
