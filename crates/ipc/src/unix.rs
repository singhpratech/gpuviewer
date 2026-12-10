//! Unix identity and private-file primitives.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::Access;

/// This process's effective uid — the identity file ownership and socket peer checks
/// compare against.
pub fn euid() -> u32 {
    // SAFETY: geteuid takes no arguments, has no preconditions, and cannot fail.
    unsafe { libc::geteuid() }
}

/// The uid of the process at the other end of a connected Unix socket — taken from the
/// kernel (`SO_PEERCRED` on Linux, `getpeereid` elsewhere), never from anything the peer
/// sends.
pub fn peer_uid(s: &UnixStream) -> io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: `ucred` is a plain-old-data C struct of three integers; the all-zero
        // bit pattern is a valid value for it.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the fd is a live socket borrowed from `s` for the duration of the call;
        // `cred` is a valid, writable `ucred` and `len` tells the kernel its exact size,
        // so getsockopt writes at most `size_of::<ucred>()` bytes into it.
        let r = unsafe {
            libc::getsockopt(
                s.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: the fd is a live socket borrowed from `s`; both out-pointers point to
        // valid, writable locals for the duration of the call.
        if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

pub(crate) fn prepare_private_dir(dir: &Path) -> io::Result<()> {
    if let Some(up) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !up.exists() {
            std::fs::create_dir_all(up)?;
        }
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let md = std::fs::symlink_metadata(dir)?;
    if !md.is_dir() {
        return Err(io::Error::other(format!(
            "{} exists and is not a directory",
            dir.display()
        )));
    }
    if md.uid() != euid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {}, not us — refusing to use it",
                dir.display(),
                md.uid()
            ),
        ));
    }
    if md.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Something sits at `dir` that is not a directory owned by `uid` (a plain file, a
/// symlink, another user's directory) — or it cannot even be inspected. Absent is not
/// squatted: it will be created.
pub(crate) fn squatted(dir: &Path, uid: u32) -> bool {
    match std::fs::symlink_metadata(dir) {
        Ok(md) => !(md.is_dir() && md.uid() == uid),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

pub(crate) fn is_private_dir(dir: &Path, uid: u32) -> bool {
    std::fs::symlink_metadata(dir)
        .map(|d| d.is_dir() && d.uid() == uid && d.mode() & 0o077 == 0)
        .unwrap_or(false)
}

pub(crate) fn open_private_file(path: &Path, access: Access) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    match access {
        Access::Lock => o.read(true).write(true).create(true).truncate(false),
        // Truncation happens only after the ownership check below (set_len), so a file
        // we must refuse is never modified.
        Access::Replace => o.write(true).create(true).truncate(false),
        Access::Read => o.read(true),
    };
    // O_NONBLOCK: opening a FIFO planted at the path would otherwise block forever (a
    // read-only open waits for a writer) before the regular-file check below could
    // refuse it — a GUI polling for a raise request hung. On the regular files we
    // accept, O_NONBLOCK changes nothing (reads, writes and flock ignore it).
    o.mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let f = o.open(path)?;
    let md = f.metadata()?;
    if md.uid() != euid() || !md.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a file owned by this user — refusing to use it",
                path.display()
            ),
        ));
    }
    if access != Access::Read && md.mode() & 0o077 != 0 {
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    if access == Access::Replace {
        f.set_len(0)?;
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{is_private_dir, open_private_file, prepare_private_dir, Access};
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "gpv-ipc-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_state_dir_is_private_and_a_loose_one_is_tightened() {
        let root = scratch("dir");
        let dir = root.join("gpuviewer-1000");
        prepare_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_private_dir(&dir));
        prepare_private_dir(&dir).unwrap();
        assert!(is_private_dir(&dir));
        // A symlink planted where the directory should be is refused, never followed.
        let link = root.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(prepare_private_dir(&link).is_err());
        assert!(!is_private_dir(&link));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn private_files_are_0600_and_symlinks_are_refused() {
        let root = scratch("file");
        let dir = root.join("state");
        let lock = dir.join("tray.lock");
        let f = open_private_file(&lock, Access::Lock).unwrap();
        drop(f);
        let mode = std::fs::metadata(&lock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // A log someone planted as a symlink to a file of ours elsewhere: never followed
        // (the write would clobber the target).
        let victim = root.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let log = dir.join("tray.log");
        std::os::unix::fs::symlink(&victim, &log).unwrap();
        assert!(open_private_file(&log, Access::Replace).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        // An existing world-readable note of ours is tightened.
        let pid = dir.join("tray.pid");
        std::fs::write(&pid, "1").unwrap();
        std::fs::set_permissions(&pid, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(open_private_file(&pid, Access::Replace).unwrap());
        let mode = std::fs::metadata(&pid).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn peer_uid_of_our_own_socket_is_ours() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), euid());
    }
}
