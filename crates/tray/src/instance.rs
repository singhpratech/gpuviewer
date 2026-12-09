//! One tray per user (per data source): a kernel-held lock on a small file, released by
//! the OS when the process dies however it dies — a stale file never blocks a restart.
//!
//! This is the tray's OWN lock, separate from the history database's `<db>.lock` (which
//! the supervised child takes, exactly as any recording gpuviewer does). The lock file
//! lives in the per-user runtime directory, not the data directory: it is session state,
//! not data, and keeping it out of the history-db resolver means this crate needs no
//! path dependency on the history crate.

use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use gpuviewer_ipc::Access;

/// Where the lock file lives: `tray[-mock].lock` in the per-user private state directory
/// (`gpuviewer_ipc::state_dir` — `$XDG_RUNTIME_DIR/gpuviewer`, else
/// `<temp>/gpuviewer-<uid>`, created 0700 and refused when another user owns it). Before
/// 0.3.0 it sat directly in a shared `/tmp`, keyed by `$USER`, where another local user
/// could pre-create it (a denial of service) and read the launch log.
pub fn default_lock_path(mock: bool) -> PathBuf {
    gpuviewer_ipc::default_tray_lock_path(mock)
}

pub use gpuviewer_ipc::pid_path;

/// The exit status for "another tray already holds the lock" (the shared contract
/// constant — gpuviewer-gui reads the same one).
pub use gpuviewer_ipc::ALREADY_RUNNING_EXIT;

/// Held for the process lifetime; dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl LockError {
    /// The process exit status for this refusal.
    pub fn exit_code(&self) -> u8 {
        match self {
            LockError::Held(_) => ALREADY_RUNNING_EXIT,
            LockError::Io(..) => 1,
        }
    }
}

#[derive(Debug)]
pub enum LockError {
    /// Another tray holds it.
    Held(PathBuf),
    Io(PathBuf, std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held(p) => write!(
                f,
                "another gpuviewer-tray is already running (lock {} is held) — use its tray \
                 icon, or quit it first",
                p.display()
            ),
            LockError::Io(p, e) => write!(f, "cannot take the tray lock {}: {e}", p.display()),
        }
    }
}

pub fn acquire(path: &Path) -> Result<InstanceLock, LockError> {
    // O_NOFOLLOW, 0600, refused if another user owns it (`gpuviewer_ipc`).
    let file = gpuviewer_ipc::open_private_file(path, Access::Lock)
        .map_err(|e| LockError::Io(path.to_path_buf(), e))?;
    match file.try_lock() {
        Ok(()) => {
            // Best effort: without the note the GUI just cannot offer "quit the tray".
            if let Ok(mut f) = gpuviewer_ipc::open_private_file(&pid_path(path), Access::Replace) {
                let _ = writeln!(f, "{}", std::process::id());
            }
            Ok(InstanceLock { _file: file })
        }
        Err(TryLockError::WouldBlock) => Err(LockError::Held(path.to_path_buf())),
        Err(TryLockError::Error(e)) => Err(LockError::Io(path.to_path_buf(), e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_lives_in_the_private_state_dir() {
        let lock = default_lock_path(false);
        assert_eq!(lock.parent().unwrap(), gpuviewer_ipc::state_dir());
        assert_ne!(lock, default_lock_path(true), "mock gets its own lock");
    }

    /// Another user's squatted lock file (or a symlink planted in its place) is refused,
    /// never followed or truncated.
    #[cfg(unix)]
    #[test]
    fn a_planted_symlink_lock_is_refused() {
        let dir = std::env::temp_dir().join(format!("gpv-tray-squat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let lock = dir.join("state").join("tray.lock");
        gpuviewer_ipc::prepare_private_dir(lock.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&victim, &lock).unwrap();
        assert!(matches!(acquire(&lock), Err(LockError::Io(..))));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The single-instance contract: a second acquire fails while the first is held, and
    /// succeeds once it is released.
    #[test]
    fn second_instance_is_refused_until_the_first_releases() {
        let dir = std::env::temp_dir().join(format!("gpv-tray-inst-{}", std::process::id()));
        let path = dir.join("tray.lock");
        let first = acquire(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(pid_path(&path)).unwrap().trim(),
            std::process::id().to_string(),
            "the holder notes its pid"
        );
        match acquire(&path) {
            Err(e @ LockError::Held(_)) => {
                assert!(matches!(&e, LockError::Held(p) if *p == path));
                // "Already running" has its own exit status: the GUI must not read
                // every failure (exit 1) as "a tray is already recording".
                assert_eq!(e.exit_code(), ALREADY_RUNNING_EXIT);
                assert_ne!(ALREADY_RUNNING_EXIT, 1);
            }
            other => panic!("expected Held, got {other:?}"),
        }
        let io = LockError::Io(path.clone(), std::io::Error::other("x"));
        assert_eq!(io.exit_code(), 1);
        assert!(acquire(&path)
            .unwrap_err()
            .to_string()
            .contains("already running"));
        drop(first);
        let again = acquire(&path).unwrap();
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
