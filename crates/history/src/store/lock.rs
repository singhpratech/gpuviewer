//! The one-recorder-per-file lock, its holder note, SQLite URI helpers and the per-OS
//! default data dir (env-var-only by design; the Linux chain is frozen).

use super::*;

/// The instance-lock sidecar path: `<db>.lock` next to the database, following the
/// `-wal`/`-shm` sidecar convention so it is obviously associated with its file.
pub(super) fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut p = db_path.as_os_str().to_os_string();
    p.push(".lock");
    PathBuf::from(p)
}

/// `file:` URI for `path` with `immutable=1` (see [`SqliteStore::open_readonly`]). Every
/// byte outside the URI-safe set is percent-encoded, so spaces, `%`, `?` and `#` in a
/// file name stay part of the path instead of becoming query or fragment syntax.
pub(super) fn immutable_uri(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    #[cfg(windows)]
    let (prefix, s) = ("file:///", s.replace('\\', "/"));
    #[cfg(not(windows))]
    let prefix = "file:";
    let mut uri = String::from(prefix);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// The environment variable a supervising process sets on the recorder it starts, so
/// the lock holder note ([`lock_holder`]) names it. `gpuviewer-tray` sets it to
/// [`TRAY_RECORDER`] on its `gpuviewer --json` child.
pub const RECORDER_ENV: &str = "GPUVIEWER_RECORDER";
/// The holder label of a recorder supervised by gpuviewer-tray.
pub const TRAY_RECORDER: &str = "gpuviewer-tray";

/// The holder-note sidecar: `<db>.lock.holder`. A SEPARATE file from `<db>.lock`
/// because Windows' `LockFileEx` locks the whole byte range of the lock file, so a
/// second process could not even read a note written inside it.
pub(super) fn holder_path_for(db_path: &Path) -> PathBuf {
    let mut p = lock_path_for(db_path).into_os_string();
    p.push(".holder");
    PathBuf::from(p)
}

/// A holder label is a short program name: `[A-Za-z0-9._-]`, at most 40 chars.
pub(super) fn sane_label(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    .then_some(s)
}

/// Written right after the instance lock is won: who records into this file
/// (`$GPUVIEWER_RECORDER`, else "gpuviewer") and its pid. Best-effort — the note only
/// improves the lock loser's message; the kernel lock remains the whole mechanism.
pub(crate) fn write_lock_holder(db_path: &Path, label: Option<&str>) {
    use std::io::Write;
    let label = label.and_then(sane_label).unwrap_or("gpuviewer");
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    private::owner_only(&mut opts);
    if let Ok(mut f) = opts.open(holder_path_for(db_path)) {
        let _ = write!(f, "{label}\npid {}\n", std::process::id());
    }
}

/// Owner-only permissions for everything a recording writes (CLAUDE.md security rules).
///
/// The history db holds every process name, user, container id and (redacted) command
/// line seen on the GPU. It was created 0644 under a 0755 data dir, so any local user
/// could read another user's GPU history wherever home directories are traversable. On
/// Unix the data dir is now created 0700 and the db, its `-wal`/`-shm`, the lock and
/// holder sidecars, and `.gpvr` exports 0600; an existing gpuviewer data dir and existing
/// db files are tightened on the next write open. Windows needs nothing here: per-user
/// `%LOCALAPPDATA%` already carries an owner-only ACL.
pub(super) mod private {
    use std::fs::OpenOptions;
    use std::path::Path;

    /// `create_dir_all`, with the LAST component created owner-only. The gpuviewer data
    /// dir itself (the default history location) is also tightened when it already exists
    /// — a user-chosen `--db` directory is created private but never re-permissioned.
    pub(in crate::store) fn create_dir(dir: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            if !dir.exists() {
                if let Some(up) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(up)?;
                }
                match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            let is_default = super::default_data_dir().ok().as_deref() == Some(dir);
            if is_default {
                if let Ok(m) = std::fs::metadata(dir) {
                    let mode = m.permissions().mode();
                    if mode & 0o077 != 0 {
                        let _ = std::fs::set_permissions(
                            dir,
                            std::fs::Permissions::from_mode(mode & 0o700),
                        );
                    }
                }
            }
            if dir.is_dir() {
                Ok(())
            } else {
                std::fs::create_dir_all(dir)
            }
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(dir)
        }
    }

    /// New files opened through `opts` are created 0600.
    pub(in crate::store) fn owner_only(opts: &mut OpenOptions) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = opts;
    }

    /// Make the db file (pre-creating it empty — SQLite reads a zero-length file as an
    /// empty database) and any existing `-wal`/`-shm` owner-only. Best effort: a file we
    /// do not own cannot be re-permissioned, and the open then proceeds as before.
    pub(in crate::store) fn secure_db_file(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path.exists() {
                let mut o = OpenOptions::new();
                o.write(true).create_new(true);
                owner_only(&mut o);
                let _ = o.open(path);
            }
            let mut family = vec![path.to_path_buf()];
            for ext in ["-wal", "-shm"] {
                let mut p = path.as_os_str().to_os_string();
                p.push(ext);
                family.push(p.into());
            }
            for f in family {
                if let Ok(m) = std::fs::symlink_metadata(&f) {
                    let mode = m.permissions().mode();
                    if m.is_file() && mode & 0o077 != 0 {
                        let _ = std::fs::set_permissions(
                            &f,
                            std::fs::Permissions::from_mode(mode & 0o600),
                        );
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }
}

/// Who holds the recording lock on `db_path`, per the note its holder wrote when it won
/// the lock. Meaningful only right after a [`StoreError::Locked`] (the note of a holder
/// that has since exited is stale by construction); `None` when there is no readable,
/// well-formed note.
pub fn lock_holder(db_path: &Path) -> Option<String> {
    let note = std::fs::read_to_string(holder_path_for(db_path)).ok()?;
    sane_label(note.lines().next()?).map(str::to_string)
}

/// [`lock_holder`] plus when its note was written (the moment that holder WON the lock).
/// A viewer uses it to credit a recorder that just started and has not closed its first
/// 10 s bucket yet; an old note says nothing about now.
pub fn lock_holder_since(db_path: &Path) -> Option<(String, SystemTime)> {
    let holder = lock_holder(db_path)?;
    let at = std::fs::metadata(holder_path_for(db_path))
        .and_then(|m| m.modified())
        .ok()?;
    Some((holder, at))
}

/// Percent-encode a filesystem path for a `file:` SQLite URI: `%`, `?`, and `#` would
/// otherwise read as URI syntax. SQLite percent-decodes the path, so this is lossless.
pub(super) fn uri_path(p: &Path) -> String {
    p.to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
}

pub(super) fn now_ms_wall() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Default per-OS data dir, creating nothing here (the caller's `open` makes the dir):
/// Linux `$XDG_DATA_HOME/gpuviewer` (else `~/.local/share/gpuviewer`), Windows
/// `%LOCALAPPDATA%\gpuviewer`, macOS `~/Library/Application Support/gpuviewer`.
///
/// Resolved from ENVIRONMENT VARIABLES on every OS — deliberately not the Windows Known
/// Folder API: child processes must be able to redirect it via env, which the hermetic
/// test pattern (and `--db`-less CI runs) depends on. The trade-off (ignoring
/// registry-redirected/roaming AppData) is acceptable for a CLI tool and is the reason
/// the `dirs`/`directories` crates were rejected (SHGetKnownFolderPath cannot be
/// redirected per-process; their path shapes also differ from ours on Windows AND macOS).
/// Empty values count as unset throughout: an empty override would silently root the
/// history under the current directory.
pub fn default_data_dir() -> Result<PathBuf, StoreError> {
    #[cfg(target_os = "windows")]
    {
        // %LOCALAPPDATA% is set for every interactive logon (and on GitHub runners) but
        // can be absent under service accounts — hence the %USERPROFILE% fallback.
        if let Some(v) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v).join("gpuviewer"));
        }
        if let Some(v) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v)
                .join("AppData")
                .join("Local")
                .join("gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
    #[cfg(target_os = "macos")]
    {
        // XDG is deliberately NOT consulted on macOS: native tools put per-user data in
        // Application Support, and a half-XDG layout would scatter the history.
        if let Some(v) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v).join("Library/Application Support/gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        // BYTE-IDENTICAL to the shipped v1 chain — existing users' history.db must not move.
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg).join("gpuviewer"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(home).join(".local/share/gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
}
