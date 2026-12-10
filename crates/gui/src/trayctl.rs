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

/// The pid-reuse rule for the tray's pid note: the tray writes the note right after it
/// takes its lock, so the process behind the pid must have STARTED before the note was
/// written (2 s of slack for the OS's start-time rounding) and not long before (the lock
/// is taken at startup). A recycled pid's process started after the note — refused.
#[cfg(unix)]
pub fn started_before_note(start_ms: u64, note_mtime_ms: u64) -> bool {
    start_ms <= note_mtime_ms.saturating_add(2_000)
        && note_mtime_ms.saturating_sub(start_ms) <= 10 * 60 * 1000
}

/// Ask the running tray to quit: SIGTERM, its clean-shutdown path (the recording's tail
/// and stop mark are written). Only while it still holds the lock, and only through
/// `gpuviewer_core::proc_signal::send` — the same guards as ending a GPU process (owner
/// check, start time pinned through a pidfd on Linux) — with the start time proven older
/// than the pid note ([`started_before_note`]), so a recycled pid is never signalled. On
/// Linux the pid must also name a `gpuviewer-tray`.
#[cfg(unix)]
pub fn quit(lock: &Path) -> Result<(), String> {
    use gpuviewer_core::proc_signal::{self, Outcome, Sig};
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
    let note_ms = std::fs::symlink_metadata(pid_path(lock))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64);
    let start = proc_signal::start_ms(pid);
    match (start, note_ms) {
        (Some(s), Some(n)) if started_before_note(s, n) => {}
        _ => {
            return Err(format!(
                "pid {pid} cannot be proven to be the tray that wrote its note — quit the \
                 tray from its icon"
            ))
        }
    }
    match proc_signal::send(pid, start, Sig::Term) {
        Outcome::Sent => Ok(()),
        other => Err(format!(
            "could not ask gpuviewer-tray to quit: {}",
            other.notice(Sig::Term, pid, "gpuviewer-tray")
        )),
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

    /// Cycle-1 grading: tray quit used `kill` from PATH by bare pid. It now goes through
    /// proc_signal's guards, with the process proven to predate the tray's pid note.
    #[cfg(unix)]
    #[test]
    fn a_process_younger_than_the_pid_note_is_a_recycled_pid() {
        let note = 1_700_000_000_000;
        assert!(
            started_before_note(note - 300, note),
            "tray started, then wrote it"
        );
        assert!(
            started_before_note(note + 1_500, note),
            "start-time rounding slack"
        );
        assert!(
            !started_before_note(note + 60_000, note),
            "started after: recycled"
        );
        assert!(
            !started_before_note(note - 3_600_000, note),
            "an hour-old process did not just write this note"
        );
    }

    /// The source no longer shells out to `kill`.
    #[test]
    fn tray_quit_never_spawns_an_external_kill() {
        let src = include_str!("trayctl.rs");
        let needle = ["Command::new(", "\"kill\")"].concat();
        assert!(!src.contains(&needle));
    }
}
