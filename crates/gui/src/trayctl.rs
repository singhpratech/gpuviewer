//! Is a gpuviewer-tray running, and how to ask it to quit.
//!
//! The tray holds a kernel lock on its single-instance file for its whole life
//! (`crates/tray/src/instance.rs`) and writes its pid beside it. Probing = trying that
//! lock for an instant: held means a tray runs. The path rule, the pid note and the
//! exit code are the shared contract in `gpuviewer_ipc` — one copy for both programs.

use std::fs::TryLockError;
use std::path::Path;

pub use gpuviewer_ipc::{default_tray_lock_path as default_lock_path, launch_log_path, pid_path};

/// The tray's exit status for "another gpuviewer-tray already holds the instance lock".
/// Every other failure is a different code and must be reported, never read as "already
/// running".
pub const TRAY_ALREADY_RUNNING_EXIT: i32 = gpuviewer_ipc::ALREADY_RUNNING_EXIT as i32;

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
    // Read-only and never created; O_NOFOLLOW and owner-checked on Unix — a file another
    // user planted is "unknown", never "a tray of ours".
    let file = match gpuviewer_ipc::open_private_file(lock, gpuviewer_ipc::Access::Read) {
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
    use std::io::Read;
    let mut s = String::new();
    gpuviewer_ipc::open_private_file(p, gpuviewer_ipc::Access::Read)
        .ok()?
        .take(64)
        .read_to_string(&mut s)
        .ok()?;
    s.trim().parse().ok().filter(|&p| p > 1)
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
    let f = gpuviewer_ipc::open_private_file(lock, gpuviewer_ipc::Access::Lock).unwrap();
    f.try_lock().unwrap();
    std::fs::write(pid_path(lock), format!("{pid}\n")).unwrap();
    f
}

#[cfg(test)]
mod tests {
    use super::*;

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
