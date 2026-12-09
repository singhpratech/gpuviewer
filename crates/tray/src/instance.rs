//! One tray per user (per data source): a kernel-held lock on a small file, released by
//! the OS when the process dies however it dies — a stale file never blocks a restart.
//!
//! This is the tray's OWN lock, separate from the history database's `<db>.lock` (which
//! the supervised child takes, exactly as any recording gpuviewer does). The lock file
//! lives in the per-user runtime directory, not the data directory: it is session state,
//! not data, and keeping it out of the history-db resolver means this crate needs no
//! path dependency on the history crate.

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// Where the lock file lives: `$XDG_RUNTIME_DIR` when set (Linux; per-user, tmpfs), else
/// the temp directory — per-user on macOS and Windows; on a shared `/tmp` the user name
/// keeps two users' trays apart.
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

/// The exit status for "another tray already holds the lock". Distinct from every
/// other failure (1 = could not run, 2 = bad arguments): gpuviewer-gui launches the tray
/// and must tell "one is already recording" apart from "it failed to start".
pub const ALREADY_RUNNING_EXIT: u8 = 3;

/// Held for the process lifetime; dropping it releases the lock.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// The pid note beside the lock (a separate file: on Windows the held lock covers the
/// lock file's whole range, so others could not read it there). gpuviewer-gui reads it
/// to offer quitting the tray; it trusts it only while the lock is held.
pub fn pid_path(lock: &Path) -> PathBuf {
    lock.with_extension("pid")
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
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| LockError::Io(path.to_path_buf(), e))?;
    match file.try_lock() {
        Ok(()) => {
            // Best effort: without the note the GUI just cannot offer "quit the tray".
            let _ = std::fs::write(pid_path(path), format!("{}\n", std::process::id()));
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
    fn lock_path_prefers_the_runtime_dir() {
        let tmp = Path::new("/tmp");
        assert_eq!(
            lock_path(false, Some("/run/user/1000".into()), tmp, Some("u".into())),
            PathBuf::from("/run/user/1000/gpuviewer-tray.lock")
        );
        assert_eq!(
            lock_path(true, Some("".into()), tmp, Some("u".into())),
            tmp.join("gpuviewer-tray-mock-u.lock"),
            "empty runtime dir counts as unset; mock gets its own lock"
        );
        assert_eq!(
            lock_path(false, None, tmp, Some("../evil".into())),
            tmp.join("gpuviewer-tray.lock"),
            "a user name with a path separator is not spliced into a path"
        );
    }

    /// The single-instance contract: a second acquire fails while the first is held, and
    /// succeeds once it is released.
    #[test]
    fn second_instance_is_refused_until_the_first_releases() {
        let path = std::env::temp_dir().join(format!(
            "gpuviewer-tray-test-{}-instance.lock",
            std::process::id()
        ));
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
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(pid_path(&path));
    }
}
