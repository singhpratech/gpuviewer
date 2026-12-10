//! One desktop window per user, data flavor and database. The first `gpuviewer-gui` holds an
//! exclusive lock in the private state directory; a second launch (another menu click,
//! the tray's "Open gpuviewer") leaves a raise request beside it and exits 0, and the
//! running window — which polls for the request — brings itself to the front.
//!
//! Every file lives in the 0700 state directory and is opened through
//! [`open_private_file`] (no symlink followed, 0600, owner checked), so another local
//! user can neither hold our lock nor plant a request.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::{open_private_file, state_dir, Access};

/// The window's instance lock inside a state directory (real and mock windows are
/// separate: each may run once).
pub fn lock_path(state_dir: &Path, mock: bool) -> PathBuf {
    state_dir.join(if mock { "gui-mock.lock" } else { "gui.lock" })
}

/// [`lock_path`] in this user's [`state_dir`].
pub fn default_lock_path(mock: bool) -> PathBuf {
    lock_path(&state_dir(), mock)
}

/// The instance lock of a window on a database OTHER than its flavor's default (`db`
/// = `None` is the default database: [`lock_path`]). A window on the demo database and
/// one on the mock database are different windows: a raise must never answer a launch
/// for one database with a window showing another.
pub fn lock_path_for_db(state_dir: &Path, mock: bool, db: Option<&Path>) -> PathBuf {
    let Some(db) = db else {
        return lock_path(state_dir, mock);
    };
    // FNV-1a over the path's bytes: a stable, short name (not a security boundary —
    // the directory is private).
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in db.as_os_str().as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    let base = if mock { "gui-mock" } else { "gui" };
    state_dir.join(format!("{base}-{h:016x}.lock"))
}

/// The raise request beside a lock.
pub fn raise_path(lock: &Path) -> PathBuf {
    lock.with_extension("raise")
}

/// The outcome of [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// This process is the window: keep the file open for as long as it runs (the
    /// kernel releases the lock when the process exits, however it exits).
    First(File),
    /// Another window holds the lock.
    Running,
}

/// Try to become the one window for `lock`.
pub fn claim(lock: &Path) -> io::Result<Claim> {
    let f = open_private_file(lock, Access::Lock)?;
    match f.try_lock() {
        Ok(()) => {
            // A request left over from before this window existed is not for it.
            let _ = std::fs::remove_file(raise_path(lock));
            Ok(Claim::First(f))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(Claim::Running),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Ask the window holding `lock` to come to the front — and, with `about`, to open its
/// About box (the tray's "About gpuviewer" item runs `gpuviewer-gui --about`; with a
/// window already open, that launch only gets as far as this request).
pub fn request_raise(lock: &Path, about: bool) -> io::Result<()> {
    let mut f = open_private_file(&raise_path(lock), Access::Replace)?;
    let what = if about { " about" } else { "" };
    writeln!(f, "{}{what}", std::process::id())
}

/// A raise request, as the window reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Raise {
    /// The launch asked for the About box (`--about`).
    pub about: bool,
}

/// Consume a pending raise request for `lock`: `Some` once per request. A request that
/// is not a regular file we own (planted, or a symlink) is never honored.
pub fn take_raise(lock: &Path) -> Option<Raise> {
    use std::io::Read as _;
    let p = raise_path(lock);
    let mut f = open_private_file(&p, Access::Read).ok()?;
    let mut text = String::new();
    // Bounded: a request is one short line.
    let _ = (&mut f).take(256).read_to_string(&mut text);
    std::fs::remove_file(&p).ok()?;
    Some(Raise {
        about: text.split_whitespace().nth(1) == Some("about"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "gpv-ipc-gui-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        crate::prepare_private_dir(&d).unwrap();
        d
    }

    /// The first claim wins; a second is told a window runs; the request reaches the
    /// holder exactly once; the lock frees when the holder goes.
    #[test]
    fn one_window_and_a_raise_request() {
        let dir = scratch("one");
        let lock = lock_path(&dir, true);
        assert_ne!(lock, lock_path(&dir, false), "real and mock are separate");
        let held = match claim(&lock).unwrap() {
            Claim::First(f) => f,
            Claim::Running => panic!("nobody holds it yet"),
        };
        assert!(matches!(claim(&lock).unwrap(), Claim::Running));
        assert_eq!(take_raise(&lock), None, "no request yet");
        request_raise(&lock, false).unwrap();
        assert_eq!(take_raise(&lock), Some(Raise { about: false }));
        assert_eq!(take_raise(&lock), None, "consumed once");
        // Merge of the About-from-tray and single-window lanes: a second `--about`
        // launch must reach the open window as an About request, not a bare raise.
        request_raise(&lock, true).unwrap();
        assert_eq!(take_raise(&lock), Some(Raise { about: true }));
        drop(held);
        assert!(matches!(claim(&lock).unwrap(), Claim::First(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// One window per database: the default database keeps the flavor's lock, any other
    /// gets its own (stable per path), so a launch on the mock database is never answered
    /// by a window showing the demo database.
    #[test]
    fn each_database_has_its_own_window() {
        let dir = scratch("perdb");
        let demo = Path::new("/data/gpuviewer/history-demo.db");
        assert_eq!(lock_path_for_db(&dir, true, None), lock_path(&dir, true));
        let a = lock_path_for_db(&dir, true, Some(demo));
        assert_ne!(a, lock_path(&dir, true));
        assert_eq!(a, lock_path_for_db(&dir, true, Some(demo)), "stable");
        assert_ne!(a, lock_path_for_db(&dir, false, Some(demo)), "flavor too");
        assert_ne!(
            a,
            lock_path_for_db(&dir, true, Some(Path::new("/data/other.db")))
        );
        let _held = match claim(&a).unwrap() {
            Claim::First(f) => f,
            Claim::Running => panic!("free"),
        };
        assert!(
            matches!(claim(&lock_path(&dir, true)).unwrap(), Claim::First(_)),
            "the default database's window is not the demo one"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A stale request from before the window started is dropped by the claim.
    #[test]
    fn a_stale_request_is_not_for_a_new_window() {
        let dir = scratch("stale");
        let lock = lock_path(&dir, false);
        request_raise(&lock, false).unwrap();
        let _held = claim(&lock).unwrap();
        assert_eq!(take_raise(&lock), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A planted symlink in place of the request is never followed or honored.
    #[cfg(unix)]
    #[test]
    fn a_planted_symlink_request_is_refused() {
        let dir = scratch("planted");
        let lock = lock_path(&dir, false);
        let _held = claim(&lock).unwrap();
        let target = dir.join("elsewhere");
        std::fs::write(&target, b"x").unwrap();
        std::os::unix::fs::symlink(&target, raise_path(&lock)).unwrap();
        assert_eq!(take_raise(&lock), None, "a symlink is not a request");
        assert!(target.exists(), "and its target is untouched");
        let _ = std::fs::remove_dir_all(dir);
    }
}
